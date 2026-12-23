//! MCP Streamable HTTP adapter (`POST`, `GET` SSE + `Last-Event-ID`, `DELETE`),
//! shared [`McpInvocationDriver`] for composable `match.mcp` mocks, and
//! [`expand_inline_mcp`] for `serve: { protocol: mcp, mcp: { ... } }`.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use lean_string::LeanString;
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::ai::cadence::{render_json_templates, render_template_str, sleep_if_nonzero};
use crate::ai::{build_json_response, header_get_ci};
use crate::config::ai::DurationSpec;
use crate::config::mcp::{
    McpElicitationConfig, McpResponseConfig, McpSamplingConfig, McpServeOptions,
};
use crate::config::serve::Behaviour;
use crate::engine::ResponseGeneratorExt;
use crate::mcp::auth::{build_oauth_mock_definition, check_bearer_auth};
use crate::mcp::dispatcher::{McpDispatcher, render_mcp_rpc_response};
use crate::mcp::modern::{
    self, Eras, META_SUBSCRIPTION_ID, StatelessCall, WaitingCall, new_state, target_of,
};
#[cfg(not(feature = "spec"))]
use crate::mcp::protocol::validate_against_input_schema;
use crate::mcp::protocol::{
    ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE, ERR_SERVER,
    ERR_SESSION_NOT_FOUND, JsonRpcEnvelope, McpPromptDef, McpResourceDef, McpResourceTemplateDef,
    McpToolDef, id_to_key, json_rpc_error, json_rpc_result,
};
use crate::mcp::session::{
    McpCatalogContribution, McpCatalogContributor, McpEndpointGuard, McpEndpointKey,
    McpEndpointPolicy, McpSession, McpSessionStore,
};
use crate::mcp::{MODERN_PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS};
use crate::template::{ScopedTemplateRuntime, TemplateRuntime};
use crate::types::{
    DynamicResponse, DynamicStreamFn, DynamicStreamOutcome, McpMatcher, McpPattern, MockDefinition,
    RequestContext, RequestMatcher, ResponseGenerator, SseMessage, SseSinkMsg, StreamingResponse,
    UrlPattern,
};

/// Internal marker header emitted by lowered `when:`/`states:`/`fire:` templates
/// when a state's response specifies `mcp: { ... }`.
pub const MCP_RESPONSE_MARKER_HEADER: &str = "x-ferrimock-mcp-response";

const DEFAULT_SERVER_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Shared HTTP protocol validation helpers
// ---------------------------------------------------------------------------

/// Refuse a browser origin the server does not know, with 403 as MCP requires.
///
/// `Origin` equal to `Host` proves nothing: a page that rebinds its own domain
/// to this machine sends both. What it cannot do is reach an endpoint mounted
/// for a fixed host, or claim a loopback origin.
fn validate_origin(
    sessions: &McpSessionStore,
    policy: &McpEndpointPolicy,
    mcp_path: &str,
    ctx: &RequestContext,
) -> Option<DynamicStreamOutcome> {
    let origin = header_get_ci(&ctx.headers, "origin")?.trim();
    let host = header_get_ci(&ctx.headers, "host");
    let allowed = is_loopback_origin(origin)
        || policy
            .allowed_origins
            .iter()
            .any(|known| known == "*" || known.trim_end_matches('/').eq_ignore_ascii_case(origin))
        || sessions.is_mounted_for_host(host, mcp_path);
    if allowed {
        return None;
    }
    let body = json!({
        "jsonrpc": "2.0",
        "error": {
            "code": ERR_INVALID_REQUEST,
            "message": format!("Origin not allowed: {origin}. Add it to `serve.mcp.allowed_origins`."),
        }
    });
    Some(build_json_response(
        StatusCode::FORBIDDEN,
        FxHashMap::default(),
        &body,
    ))
}

fn is_loopback_origin(origin: &str) -> bool {
    let Some((_, authority)) = origin.split_once("://") else {
        return false;
    };
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    };
    let host = host.to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

pub(crate) fn validate_protocol_version(ctx: &RequestContext) -> Option<DynamicStreamOutcome> {
    let version = header_get_ci(&ctx.headers, "mcp-protocol-version")?;
    let trimmed = version.trim();
    if SUPPORTED_PROTOCOL_VERSIONS.contains(&trimmed) {
        return None;
    }
    let body = json!({
        "jsonrpc": "2.0",
        "error": {
            "code": ERR_INVALID_REQUEST,
            "message": format!("Unsupported MCP-Protocol-Version: {trimmed}"),
            "data": { "supported": SUPPORTED_PROTOCOL_VERSIONS },
        }
    });
    Some(build_json_response(
        StatusCode::BAD_REQUEST,
        FxHashMap::default(),
        &body,
    ))
}

fn accept_allows(accept: Option<&str>, media_type: &str) -> bool {
    let Some(header) = accept else {
        return true;
    };
    let lower = header.to_ascii_lowercase();
    lower.contains(media_type) || lower.contains("*/*")
}

fn accept_explicitly_includes(accept: Option<&str>, media_type: &str) -> bool {
    let Some(header) = accept else {
        return false;
    };
    header.to_ascii_lowercase().contains(media_type)
}

pub(crate) fn resolve_session(
    sessions: &McpSessionStore,
    policy: &McpEndpointPolicy,
    host: Option<&str>,
    mcp_path: &str,
    ctx: &RequestContext,
) -> Result<Option<Arc<McpSession>>, DynamicStreamOutcome> {
    if !policy.sessions.enabled {
        return Ok(None);
    }
    let header_sid = header_get_ci(&ctx.headers, "mcp-session-id")
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match header_sid {
        None => {
            if policy.sessions.required {
                let body = json!({
                    "jsonrpc": "2.0",
                    "error": {
                        "code": ERR_INVALID_REQUEST,
                        "message": "Missing required Mcp-Session-Id header",
                    }
                });
                Err(build_json_response(
                    StatusCode::BAD_REQUEST,
                    FxHashMap::default(),
                    &body,
                ))
            } else {
                Ok(None)
            }
        }
        Some(sid) => {
            if let Some(session) = sessions.get_session(host, mcp_path, sid) {
                Ok(Some(session))
            } else {
                let body = json!({
                    "jsonrpc": "2.0",
                    "error": {
                        "code": ERR_SESSION_NOT_FOUND,
                        "message": format!("Unknown or terminated MCP session: {sid}"),
                    }
                });
                Err(build_json_response(
                    StatusCode::NOT_FOUND,
                    FxHashMap::default(),
                    &body,
                ))
            }
        }
    }
}

fn session_headers(session: Option<&Arc<McpSession>>) -> FxHashMap<String, String> {
    let mut headers = FxHashMap::default();
    if let Some(sess) = session {
        headers.insert("mcp-session-id".to_string(), sess.id.clone());
        headers.insert(
            "mcp-protocol-version".to_string(),
            sess.protocol_version.read().clone(),
        );
    }
    headers
}

/// Extract canonical `(McpEndpointKey, path_string)` from a [`RequestMatcher`].
#[must_use]
pub fn extract_mcp_endpoint_key(request: &RequestMatcher) -> (McpEndpointKey, String) {
    let path = request
        .url_patterns
        .first()
        .and_then(|p| match p {
            UrlPattern::Exact(s) | UrlPattern::Prefix(s) => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_else(|| "/mcp".to_string());
    let host = request
        .host
        .as_ref()
        .and_then(crate::types::HostMatcher::exact_host);
    (McpEndpointKey::new(host, path.as_str()), path)
}

// ---------------------------------------------------------------------------
// 1. Lifecycle handler (`<id>#lifecycle`: POST / GET / DELETE)
// ---------------------------------------------------------------------------

/// Build the Streamable HTTP lifecycle [`DynamicStreamFn`] for an MCP endpoint.
///
/// Handles `POST` (`initialize`, `ping`, notifications, client RPC replies,
/// `*/list`, `resources/subscribe`, `tasks/*`, unknown-capability fallbacks),
/// `GET` SSE streams with `Last-Event-ID` replay, and `DELETE` session teardown.
#[must_use]
pub fn build_lifecycle_handler(
    dispatcher: McpDispatcher,
    policy_guard: Arc<McpEndpointGuard>,
) -> DynamicStreamFn {
    let dispatcher = Arc::new(dispatcher);
    Arc::new(move |ctx: RequestContext| {
        let disp = Arc::clone(&dispatcher);
        let guard = Arc::clone(&policy_guard);
        Box::pin(async move {
            let _keep_policy_alive = guard;
            Ok(handle_lifecycle_request(&disp, &ctx))
        })
    })
}

fn handle_lifecycle_request(
    dispatcher: &McpDispatcher,
    ctx: &RequestContext,
) -> DynamicStreamOutcome {
    let host = header_get_ci(&ctx.headers, "host");
    let mcp_path = dispatcher.mcp_path();
    let policy = dispatcher.sessions().policy_for(host, mcp_path);

    if let Some(refused) = validate_origin(dispatcher.sessions(), &policy, mcp_path, ctx) {
        return refused;
    }

    if let Some(unauth) = check_bearer_auth(policy.auth.as_ref(), mcp_path, ctx) {
        return unauth;
    }

    let tool_schema = |name: &str| {
        dispatcher
            .sessions()
            .tool_input_schema(host, mcp_path, name)
    };
    match modern::admit(&policy, ctx, tool_schema) {
        Ok(None) => {}
        Ok(Some(call)) => return handle_stateless(dispatcher, &policy, host, ctx, &call),
        Err(refused) => return refused,
    }
    if ctx.method != "POST" && Eras::of(&policy) == Eras::Stateless {
        let mut headers = FxHashMap::default();
        headers.insert("allow".to_string(), "POST".to_string());
        let body = json!({ "error": "MCP 2026-07-28 has no sessions; use POST" });
        return build_json_response(StatusCode::METHOD_NOT_ALLOWED, headers, &body);
    }

    if let Some(bad_ver) = validate_protocol_version(ctx) {
        return bad_ver;
    }

    match ctx.method.as_str() {
        "POST" => handle_lifecycle_post(dispatcher, &policy, host, ctx),
        "GET" => handle_lifecycle_get(dispatcher, &policy, host, ctx),
        "DELETE" => handle_lifecycle_delete(dispatcher, host, ctx),
        other => {
            let mut headers = FxHashMap::default();
            headers.insert("allow".to_string(), "GET, POST, DELETE".to_string());
            let body = json!({
                "error": format!("Method {other} not allowed on MCP endpoint"),
            });
            build_json_response(StatusCode::METHOD_NOT_ALLOWED, headers, &body)
        }
    }
}

/// Everything of a `2026-07-28` endpoint that is not a mock of its own.
fn handle_stateless(
    dispatcher: &McpDispatcher,
    policy: &McpEndpointPolicy,
    host: Option<&str>,
    ctx: &RequestContext,
    call: &StatelessCall,
) -> DynamicStreamOutcome {
    let payload = ctx.body_json.as_ref().unwrap_or(&Value::Null);
    let (id, method, params) = match JsonRpcEnvelope::parse(payload) {
        Ok(JsonRpcEnvelope::Request { id, method, params }) => (id, method, params),
        Ok(JsonRpcEnvelope::Notification { .. }) => return accepted(),
        Ok(JsonRpcEnvelope::Response { id, .. }) => {
            let err = json_rpc_error(
                &id,
                ERR_INVALID_REQUEST,
                "This revision takes no JSON-RPC responses from a client; answer in `inputResponses`",
                None,
            );
            return build_json_response(StatusCode::BAD_REQUEST, FxHashMap::default(), &err);
        }
        Err((id, code, message)) => {
            let err = json_rpc_error(&id, code, message, None);
            return build_json_response(StatusCode::BAD_REQUEST, FxHashMap::default(), &err);
        }
    };

    if let Some(state) = &call.state {
        let accept = header_get_ci(&ctx.headers, "accept");
        return resume(
            dispatcher.sessions(),
            call.clone(),
            state,
            id,
            &method,
            &params,
            accept_explicitly_includes(accept, "text/event-stream"),
        );
    }

    let rpc = match method.as_str() {
        "server/discover" => call.discover(policy, &id),
        "subscriptions/listen" => return listen(dispatcher, host, &id, &params),
        // What earlier revisions had, and this one took out.
        "initialize"
        | "ping"
        | "logging/setLevel"
        | "resources/subscribe"
        | "resources/unsubscribe"
        | "tasks/list"
        | "tasks/result"
        | "tasks/get"
        | "tasks/cancel" => json_rpc_error(
            &id,
            ERR_METHOD_NOT_FOUND,
            format!("Method not found: {method}"),
            None,
        ),
        _ => dispatcher.handle_method(host, None, &id, &method, &params),
    };
    stateless_reply(call, &method, rpc, FxHashMap::default())
}

fn accepted() -> DynamicStreamOutcome {
    DynamicStreamOutcome::Buffered(DynamicResponse {
        status: Some(StatusCode::ACCEPTED),
        headers: None,
        body: Bytes::new(),
        ..DynamicResponse::default()
    })
}

fn stateless_reply(
    call: &StatelessCall,
    method: &str,
    rpc: Value,
    headers: FxHashMap<String, String>,
) -> DynamicStreamOutcome {
    let (status, rpc) = call.finish(method, rpc);
    build_json_response(status, headers, &rpc)
}

/// `subscriptions/listen`: a stream that stays open and says when a catalogue
/// changed, as it does when a mock file is saved.
fn listen(
    dispatcher: &McpDispatcher,
    host: Option<&str>,
    id: &Value,
    params: &Value,
) -> DynamicStreamOutcome {
    const KINDS: [(&str, &str); 3] = [
        ("toolsListChanged", "notifications/tools/list_changed"),
        (
            "resourcesListChanged",
            "notifications/resources/list_changed",
        ),
        ("promptsListChanged", "notifications/prompts/list_changed"),
    ];
    // An editor writes a file in more than one step.
    const SETTLE: Duration = Duration::from_millis(50);

    let wanted: Vec<_> = KINDS
        .into_iter()
        .filter(|(field, _)| {
            params
                .get("notifications")
                .and_then(|n| n.get(field))
                .and_then(Value::as_bool)
                == Some(true)
        })
        .collect();
    let agreed: serde_json::Map<String, Value> = wanted
        .iter()
        .map(|(field, _)| ((*field).to_string(), json!(true)))
        .collect();
    let meta = json!({ META_SUBSCRIPTION_ID: id });
    let message = |payload: &Value| {
        SseSinkMsg::Message(SseMessage {
            id: None,
            event: Some("message".to_string()),
            data: payload.to_string(),
            retry: None,
        })
    };

    let (tx, rx) = mpsc::unbounded_channel();
    let _ = tx.send(message(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/subscriptions/acknowledged",
        "params": { "_meta": meta, "notifications": agreed },
    })));

    let host = host.map(str::to_string);
    let path = dispatcher.mcp_path().to_string();
    let mut changes = dispatcher.sessions().catalog_changes();
    let sessions = Arc::downgrade(dispatcher.sessions());
    let ended = json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": { "resultType": "complete", "_meta": meta },
    });
    let catalog = move |sessions: &McpSessionStore, field: &str| {
        let host = host.as_deref();
        match field {
            "toolsListChanged" => json!(sessions.merged_tools(host, &path)),
            "promptsListChanged" => json!(sessions.merged_prompts(host, &path)),
            _ => json!([
                sessions.merged_resources(host, &path),
                sessions.merged_resource_templates(host, &path)
            ]),
        }
    };
    let mut known: Vec<Value> = wanted
        .iter()
        .map(|(field, _)| catalog(dispatcher.sessions(), field))
        .collect();

    crate::task::spawn(async move {
        loop {
            tokio::select! {
                () = tx.closed() => return,
                changed = changes.changed() => if changed.is_err() { break },
            }
            crate::task::sleep(SETTLE).await;
            changes.mark_unchanged();
            let Some(sessions) = sessions.upgrade() else {
                break;
            };
            for ((field, method), before) in wanted.iter().zip(&mut known) {
                let now = catalog(&sessions, field);
                if now != *before {
                    *before = now;
                    let _ = tx.send(message(&json!({
                        "jsonrpc": "2.0",
                        "method": method,
                        "params": { "_meta": meta },
                    })));
                }
            }
        }
        let _ = tx.send(message(&ended));
        let _ = tx.send(SseSinkMsg::Close);
    });

    DynamicStreamOutcome::Sse {
        status: StatusCode::OK,
        headers: unbuffered(FxHashMap::default()),
        rx,
    }
}

/// Keeps a reverse proxy from holding events back.
fn unbuffered(mut headers: FxHashMap<String, String>) -> FxHashMap<String, String> {
    headers.insert("x-accel-buffering".to_string(), "no".to_string());
    headers
}

/// Take up a call where it asked its client for input.
fn resume(
    sessions: &Arc<McpSessionStore>,
    call: StatelessCall,
    state: &str,
    id: Value,
    method: &str,
    params: &Value,
    wants_sse: bool,
) -> DynamicStreamOutcome {
    let waiting = sessions
        .take_waiting(state)
        .filter(|w| w.method == method && w.target == target_of(params));
    let Some(mut waiting) = waiting else {
        let err = json_rpc_error(
            &id,
            ERR_INVALID_PARAMS,
            "`requestState` is unknown, was used before, or belongs to another request",
            None,
        );
        return stateless_reply(&call, method, err, FxHashMap::default());
    };
    let vars = waiting.ctx.vars.get_or_insert_with(serde_json::Map::new);
    for asked in ["elicitation", "sampling"] {
        if let Some(answer) = call.answers.get(asked) {
            vars.insert(asked.to_string(), answer.clone());
        }
    }
    inject_mcp_vars(&mut waiting.ctx, &id, method, params, None, Some(&call));
    answer_call(
        sessions,
        waiting,
        id,
        params.clone(),
        None,
        Some(call),
        FxHashMap::default(),
        wants_sse,
    )
}

/// The next thing a mock wants to know from the client, as an `input_required`
/// result, or `None` when it has all its answers.
fn ask_client(
    sessions: &McpSessionStore,
    stateless: &StatelessCall,
    call: &WaitingCall,
    id: &Value,
) -> Option<Value> {
    let answered = |key: &str| call.ctx.vars.as_ref().is_some_and(|v| v.contains_key(key));
    let runtime = call.runtime.as_ref();
    let (key, method, params) = if let Some(elicit) = &call.response.elicitation
        && !answered("elicitation")
    {
        let mut params = elicitation_params(elicit, &call.ctx, runtime);
        if let Some(object) = params.as_object_mut() {
            object.insert("mode".to_string(), json!("form"));
        }
        ("elicitation", "elicitation/create", params)
    } else if let Some(sampling) = &call.response.sampling
        && !answered("sampling")
    {
        (
            "sampling",
            "sampling/createMessage",
            sampling_params(sampling, &call.ctx, runtime),
        )
    } else {
        return None;
    };
    if let Some(err) = stateless.lacks(id, key) {
        return Some(err);
    }
    let host = header_get_ci(&call.ctx.headers, "host");
    let state = new_state(sessions.is_mounted(host, &call.ctx.path));
    sessions.wait_for_input(state.clone(), call.clone());
    Some(json_rpc_result(
        id,
        &json!({
            "resultType": "input_required",
            "inputRequests": { key: { "method": method, "params": params } },
            "requestState": state,
        }),
    ))
}

fn elicitation_params(
    elicit: &McpElicitationConfig,
    ctx: &RequestContext,
    runtime: Option<&TemplateRuntime>,
) -> Value {
    with_optional_runtime(runtime, || {
        json!({
            "message": render_template_str(&elicit.message, ctx),
            "requestedSchema": render_json_templates(&elicit.requested_schema, ctx),
        })
    })
}

fn sampling_params(
    sampling: &McpSamplingConfig,
    ctx: &RequestContext,
    runtime: Option<&TemplateRuntime>,
) -> Value {
    with_optional_runtime(runtime, || {
        let messages: Vec<Value> = sampling
            .messages
            .iter()
            .map(|m| render_json_templates(m, ctx))
            .collect();
        let mut params = serde_json::Map::new();
        params.insert("messages".to_string(), Value::Array(messages));
        params.insert("maxTokens".to_string(), json!(sampling.max_tokens));
        if let Some(system) = &sampling.system_prompt {
            params.insert(
                "systemPrompt".to_string(),
                json!(render_template_str(system, ctx)),
            );
        }
        Value::Object(params)
    })
}

/// Answer a call whose response is settled: at once, or as a stream when there
/// is something to say on the way.
#[allow(clippy::too_many_arguments)]
fn answer_call(
    sessions: &McpSessionStore,
    call: WaitingCall,
    req_id: Value,
    params: Value,
    session: Option<Arc<McpSession>>,
    stateless: Option<StatelessCall>,
    headers: FxHashMap<String, String>,
    wants_sse: bool,
) -> DynamicStreamOutcome {
    if let Some(stateless) = &stateless
        && let Some(rpc) = ask_client(sessions, stateless, &call, &req_id)
    {
        return stateless_reply(stateless, &call.method, rpc, headers);
    }
    let WaitingCall {
        method,
        mut response,
        ctx,
        runtime,
        ..
    } = call;
    if let Some(stateless) = &stateless {
        response.logs.retain(|log| stateless.wants_log(&log.level));
        response.elicitation = None;
        response.sampling = None;
    }

    let progress_token = params
        .get("_meta")
        .and_then(|m| m.get("progressToken"))
        .cloned();
    if !wants_sse || !response.has_streaming_work(progress_token.is_some()) {
        let rpc = with_optional_runtime(runtime.as_ref(), || {
            render_mcp_rpc_response(&req_id, &method, &params, &response, &ctx)
        });
        if let Some(stateless) = &stateless {
            return stateless_reply(stateless, &method, rpc, headers);
        }
        if let Some(ref sess) = session {
            let _ = sess.record_and_broadcast(SseMessage {
                id: None,
                event: Some("message".to_string()),
                data: rpc.to_string(),
                retry: None,
            });
        }
        return build_json_response(StatusCode::OK, headers, &rpc);
    }

    let headers = if stateless.is_some() {
        unbuffered(headers)
    } else {
        headers
    };
    let (tx, rx) = mpsc::unbounded_channel();
    crate::task::spawn(async move {
        stream_mcp_invocation(
            tx,
            session,
            stateless,
            response,
            ctx,
            req_id,
            method,
            params,
            progress_token,
            runtime,
        )
        .await;
    });
    DynamicStreamOutcome::Sse {
        status: StatusCode::OK,
        headers,
        rx,
    }
}

fn handle_lifecycle_delete(
    dispatcher: &McpDispatcher,
    host: Option<&str>,
    ctx: &RequestContext,
) -> DynamicStreamOutcome {
    let sid = header_get_ci(&ctx.headers, "mcp-session-id")
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let Some(sid) = sid else {
        let body = json!({ "error": "Missing Mcp-Session-Id header" });
        return build_json_response(StatusCode::BAD_REQUEST, FxHashMap::default(), &body);
    };

    if let Some(session) = dispatcher
        .sessions()
        .remove_session(host, dispatcher.mcp_path(), sid)
    {
        session.close();
        return DynamicStreamOutcome::Buffered(DynamicResponse {
            status: Some(StatusCode::OK),
            headers: None,
            body: Bytes::new(),
            ..DynamicResponse::default()
        });
    }

    let body = json!({ "error": format!("Session '{sid}' not found") });
    build_json_response(StatusCode::NOT_FOUND, FxHashMap::default(), &body)
}

fn handle_lifecycle_get(
    dispatcher: &McpDispatcher,
    policy: &McpEndpointPolicy,
    host: Option<&str>,
    ctx: &RequestContext,
) -> DynamicStreamOutcome {
    let accept = header_get_ci(&ctx.headers, "accept");
    if !accept_allows(accept, "text/event-stream") {
        let body = json!({
            "error": "Not Acceptable: GET MCP stream requires Accept: text/event-stream",
        });
        return build_json_response(StatusCode::NOT_ACCEPTABLE, FxHashMap::default(), &body);
    }

    let session = match resolve_session(
        dispatcher.sessions(),
        policy,
        host,
        dispatcher.mcp_path(),
        ctx,
    ) {
        Ok(Some(s)) => s,
        Ok(None) => {
            let body = json!({ "error": "GET SSE stream requires an active MCP session" });
            return build_json_response(StatusCode::BAD_REQUEST, FxHashMap::default(), &body);
        }
        Err(err_outcome) => return err_outcome,
    };

    // Subscribe BEFORE reading ring buffer so no event is missed.
    let mut bcast_rx = session.broadcast_tx.subscribe();
    let replay = header_get_ci(&ctx.headers, "last-event-id").map_or_else(Vec::new, |last_id| {
        let ring = session.event_ring.lock();
        ring.events_after(last_id)
    });

    let headers = session_headers(Some(&session));

    let (tx, rx) = mpsc::unbounded_channel();
    crate::task::spawn(async move {
        let mut last_sent_seq = 0u64;
        for (seq, msg) in replay {
            if tx.send(SseSinkMsg::Message(msg)).is_err() {
                return;
            }
            last_sent_seq = last_sent_seq.max(seq);
        }

        loop {
            if session.closed.load(Ordering::SeqCst) {
                let _ = tx.send(SseSinkMsg::Close);
                return;
            }
            tokio::select! {
                () = session.close_notify.notified() => {
                    let _ = tx.send(SseSinkMsg::Close);
                    return;
                }
                () = tx.closed() => {
                    return;
                }
                recv = bcast_rx.recv() => {
                    match recv {
                        Ok((seq, msg)) => {
                            if seq <= last_sent_seq {
                                continue;
                            }
                            last_sent_seq = seq;
                            if tx.send(SseSinkMsg::Message(msg)).is_err() {
                                return;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            let missed = session.events_since(last_sent_seq);
                            for (seq, msg) in missed {
                                if seq <= last_sent_seq {
                                    continue;
                                }
                                last_sent_seq = seq;
                                if tx.send(SseSinkMsg::Message(msg)).is_err() {
                                    return;
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            let _ = tx.send(SseSinkMsg::Close);
                            return;
                        }
                    }
                }
            }
        }
    });

    DynamicStreamOutcome::Sse {
        status: StatusCode::OK,
        headers,
        rx,
    }
}

fn handle_lifecycle_post(
    dispatcher: &McpDispatcher,
    policy: &McpEndpointPolicy,
    host: Option<&str>,
    ctx: &RequestContext,
) -> DynamicStreamOutcome {
    let accept = header_get_ci(&ctx.headers, "accept");
    let allows_json = accept_allows(accept, "application/json");
    let allows_sse = accept_allows(accept, "text/event-stream");
    if !allows_json && !allows_sse {
        let body = json!({
            "error": "Not Acceptable: client must accept application/json or text/event-stream",
        });
        return build_json_response(StatusCode::NOT_ACCEPTABLE, FxHashMap::default(), &body);
    }

    let Some(payload) = ctx.body_json.as_ref() else {
        let err = json_rpc_error(
            &Value::Null,
            ERR_PARSE,
            "Parse error: invalid JSON body",
            None,
        );
        return build_json_response(StatusCode::BAD_REQUEST, FxHashMap::default(), &err);
    };

    let envelope = match JsonRpcEnvelope::parse(payload) {
        Ok(env) => env,
        Err((id, code, msg)) => {
            let err = json_rpc_error(&id, code, msg, None);
            return build_json_response(StatusCode::BAD_REQUEST, FxHashMap::default(), &err);
        }
    };

    match envelope {
        JsonRpcEnvelope::Response { id, .. } => {
            let session = match resolve_session(
                dispatcher.sessions(),
                policy,
                host,
                dispatcher.mcp_path(),
                ctx,
            ) {
                Ok(s) => s,
                Err(err_outcome) => return err_outcome,
            };
            if let Some(sess) = session {
                let key = id_to_key(&id);
                if let Some((_, waiter)) = sess.pending_requests.remove(&key) {
                    let _ = waiter.send(payload.clone());
                }
            }
            DynamicStreamOutcome::Buffered(DynamicResponse {
                status: Some(StatusCode::ACCEPTED),
                headers: None,
                body: Bytes::new(),
                ..DynamicResponse::default()
            })
        }
        JsonRpcEnvelope::Notification { method, .. } => {
            let session = match resolve_session(
                dispatcher.sessions(),
                policy,
                host,
                dispatcher.mcp_path(),
                ctx,
            ) {
                Ok(s) => s,
                Err(err_outcome) => return err_outcome,
            };
            if method == "notifications/initialized"
                && let Some(ref sess) = session
            {
                sess.mark_initialized();
            }
            DynamicStreamOutcome::Buffered(DynamicResponse {
                status: Some(StatusCode::ACCEPTED),
                headers: None,
                body: Bytes::new(),
                ..DynamicResponse::default()
            })
        }
        JsonRpcEnvelope::Request { id, method, params } => {
            if method == "initialize" {
                let reply = dispatcher.handle_initialize(host, &id, &params);
                return build_json_response(StatusCode::OK, reply.headers, &reply.rpc_payload);
            }

            let session = match resolve_session(
                dispatcher.sessions(),
                policy,
                host,
                dispatcher.mcp_path(),
                ctx,
            ) {
                Ok(s) => s,
                Err(err_outcome) => return err_outcome,
            };

            let headers = session_headers(session.as_ref());
            let rpc = dispatcher.handle_method(host, session.as_ref(), &id, &method, &params);
            build_json_response(StatusCode::OK, headers, &rpc)
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Shared McpInvocationDriver (wraps EVERY `match.mcp` mock)
// ---------------------------------------------------------------------------

/// Execution mode for [`McpInvocationDriver`].
#[derive(Clone)]
pub enum McpDriverMode {
    /// Declarative `response.mcp` configuration.
    Declarative(Arc<McpResponseConfig>),
    /// Plain `ResponseGenerator` (e.g. `response.json`, `response.template`, or
    /// lowered `when:`/`states:`/`fire:` state machine).
    InnerGenerator(Arc<ResponseGenerator>),
}

/// Shared execution driver wrapping every `match.mcp` mock.
///
/// Ensures higher-priority overrides participate in the exact same session store,
/// OAuth 2.1 enforcement, protocol version validation, `inputSchema` validation,
/// SSE progress/logs/elicitation/sampling streaming, and `Last-Event-ID` replay
/// as `serve: mcp`.
pub struct McpInvocationDriver {
    sessions: Arc<McpSessionStore>,
    mcp_path: String,
    mode: McpDriverMode,
    input_schema: Option<Value>,
    template_runtime: Option<TemplateRuntime>,
    _catalog_guard: Option<Arc<McpCatalogContributor>>,
}

impl McpInvocationDriver {
    /// Create a driver for a declarative `response.mcp` mock.
    #[must_use]
    pub fn declarative(
        sessions: Arc<McpSessionStore>,
        mcp_path: String,
        response: McpResponseConfig,
        input_schema: Option<Value>,
        template_runtime: Option<TemplateRuntime>,
        catalog_guard: Option<Arc<McpCatalogContributor>>,
    ) -> Self {
        Self {
            sessions,
            mcp_path,
            mode: McpDriverMode::Declarative(Arc::new(response)),
            input_schema,
            template_runtime,
            _catalog_guard: catalog_guard,
        }
    }

    /// Create a driver wrapping a standard [`ResponseGenerator`] (e.g. plain JSON,
    /// Tera template, or `when:`/`states:`/`fire:` state machine).
    #[must_use]
    pub fn inner_generator(
        sessions: Arc<McpSessionStore>,
        mcp_path: String,
        generator: ResponseGenerator,
        template_runtime: Option<TemplateRuntime>,
        catalog_guard: Option<Arc<McpCatalogContributor>>,
    ) -> Self {
        Self {
            sessions,
            mcp_path,
            mode: McpDriverMode::InnerGenerator(Arc::new(generator)),
            input_schema: None,
            template_runtime,
            _catalog_guard: catalog_guard,
        }
    }

    /// Convert into a [`DynamicStreamFn`] ready for `MockDefinition.streaming`.
    #[must_use]
    pub fn into_handler(self) -> DynamicStreamFn {
        let driver = Arc::new(self);
        Arc::new(move |ctx: RequestContext| {
            let drv = Arc::clone(&driver);
            Box::pin(async move { drv.handle(ctx).await })
        })
    }

    async fn handle(&self, mut ctx: RequestContext) -> crate::Result<DynamicStreamOutcome> {
        let host = header_get_ci(&ctx.headers, "host").map(str::to_string);
        let policy = self.sessions.policy_for(host.as_deref(), &self.mcp_path);

        if let Some(refused) = validate_origin(&self.sessions, &policy, &self.mcp_path, &ctx) {
            return Ok(refused);
        }

        // 1. OAuth 2.1 Bearer auth check
        if let Some(unauth) = check_bearer_auth(policy.auth.as_ref(), &self.mcp_path, &ctx) {
            return Ok(unauth);
        }

        // 2. Which revision the request speaks
        let tool_schema = |name: &str| {
            self.input_schema.clone().or_else(|| {
                self.sessions
                    .tool_input_schema(host.as_deref(), &self.mcp_path, name)
            })
        };
        let stateless = match modern::admit(&policy, &ctx, tool_schema) {
            Ok(call) => call,
            Err(refused) => return Ok(refused),
        };
        if stateless.is_none()
            && let Some(bad_ver) = validate_protocol_version(&ctx)
        {
            return Ok(bad_ver);
        }

        // 3. Accept negotiation
        let accept = header_get_ci(&ctx.headers, "accept").map(str::to_string);
        let allows_json = accept_allows(accept.as_deref(), "application/json");
        let allows_sse = accept_allows(accept.as_deref(), "text/event-stream");
        if !allows_json && !allows_sse {
            let body = json!({
                "error": "Not Acceptable: client must accept application/json or text/event-stream",
            });
            return Ok(build_json_response(
                StatusCode::NOT_ACCEPTABLE,
                FxHashMap::default(),
                &body,
            ));
        }

        // 4. Shared session resolution
        let session = if stateless.is_some() {
            None
        } else {
            match resolve_session(
                &self.sessions,
                &policy,
                host.as_deref(),
                &self.mcp_path,
                &ctx,
            ) {
                Ok(s) => s,
                Err(err_outcome) => return Ok(err_outcome),
            }
        };

        // 5. Parse JSON-RPC envelope
        let Some(payload) = ctx.body_json.clone() else {
            let err = json_rpc_error(
                &Value::Null,
                ERR_PARSE,
                "Parse error: invalid JSON body",
                None,
            );
            return Ok(build_json_response(
                StatusCode::BAD_REQUEST,
                FxHashMap::default(),
                &err,
            ));
        };

        let (req_id, method, params) = match JsonRpcEnvelope::parse(&payload) {
            Ok(JsonRpcEnvelope::Request { id, method, params }) => (id, method, params),
            Ok(JsonRpcEnvelope::Notification { method, .. }) => {
                if method == "notifications/initialized"
                    && let Some(ref sess) = session
                {
                    sess.mark_initialized();
                }
                return Ok(DynamicStreamOutcome::Buffered(DynamicResponse {
                    status: Some(StatusCode::ACCEPTED),
                    headers: None,
                    body: Bytes::new(),
                    ..DynamicResponse::default()
                }));
            }
            Ok(JsonRpcEnvelope::Response { id, .. }) => {
                if let Some(ref sess) = session {
                    let key = id_to_key(&id);
                    if let Some((_, waiter)) = sess.pending_requests.remove(&key) {
                        let _ = waiter.send(payload);
                    }
                }
                return Ok(DynamicStreamOutcome::Buffered(DynamicResponse {
                    status: Some(StatusCode::ACCEPTED),
                    headers: None,
                    body: Bytes::new(),
                    ..DynamicResponse::default()
                }));
            }
            Err((id, code, msg)) => {
                let err = json_rpc_error(&id, code, msg, None);
                return Ok(build_json_response(
                    StatusCode::BAD_REQUEST,
                    FxHashMap::default(),
                    &err,
                ));
            }
        };

        let headers = session_headers(session.as_ref());
        let wants_sse = accept_explicitly_includes(accept.as_deref(), "text/event-stream");
        if let Some(call) = &stateless
            && let Some(state) = &call.state
        {
            return Ok(resume(
                &self.sessions,
                call.clone(),
                state,
                req_id,
                &method,
                &params,
                wants_sse,
            ));
        }

        // 6. Strict `inputSchema` validation on `tools/call` when enabled on policy
        if method == "tools/call" && policy.validate_strict {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let schema = self.input_schema.clone().or_else(|| {
                self.sessions
                    .tool_input_schema(host.as_deref(), &self.mcp_path, tool_name)
            });
            if let Some(ref schema) = schema {
                let args_val = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let violations = validate_tool_arguments(schema, &args_val);
                if !violations.is_empty() {
                    let err = json_rpc_error(
                        &req_id,
                        ERR_INVALID_PARAMS,
                        format!("Invalid arguments for tool '{tool_name}'"),
                        Some(json!({ "violations": violations })),
                    );
                    return Ok(match &stateless {
                        Some(call) => stateless_reply(call, &method, err, headers),
                        None => build_json_response(StatusCode::OK, headers, &err),
                    });
                }
            }
        }

        // 7. Inject `vars.args` (also surfaced as top-level `args` in Tera) & `vars.mcp`
        inject_mcp_vars(
            &mut ctx,
            &req_id,
            &method,
            &params,
            session.as_ref(),
            stateless.as_ref(),
        );

        // 8. Resolve McpResponseConfig (either directly or by running the inner generator)
        let resolved_mcp: McpResponseConfig = match &self.mode {
            McpDriverMode::Declarative(cfg) => (**cfg).clone(),
            McpDriverMode::InnerGenerator(generator) => {
                let dyn_resp =
                    run_inner_generator(generator, &ctx, self.template_runtime.clone()).await?;
                if dyn_resp.is_fallthrough()
                    || dyn_resp.is_passthrough()
                    || dyn_resp.is_network_error()
                {
                    return Ok(DynamicStreamOutcome::Buffered(dyn_resp));
                }
                let is_mcp_marker = dyn_resp.headers.as_ref().is_some_and(|h| {
                    h.keys()
                        .any(|k| k.eq_ignore_ascii_case(MCP_RESPONSE_MARKER_HEADER))
                });
                if is_mcp_marker {
                    serde_json::from_slice::<McpResponseConfig>(&dyn_resp.body).map_err(|e| {
                        crate::mp_err!("Invalid lowered MCP state response JSON: {e}")
                    })?
                } else {
                    return Ok(envelope_plain_response(
                        &req_id,
                        &method,
                        &params,
                        dyn_resp,
                        headers,
                        session.as_ref(),
                        stateless.as_ref(),
                    ));
                }
            }
        };

        Ok(answer_call(
            &self.sessions,
            WaitingCall {
                target: target_of(&params),
                method,
                response: resolved_mcp,
                ctx,
                runtime: self.template_runtime.clone(),
            },
            req_id,
            params,
            session,
            stateless,
            headers,
            wants_sse,
        ))
    }
}

fn validate_tool_arguments(schema: &Value, args_val: &Value) -> Vec<Value> {
    #[cfg(feature = "spec")]
    {
        crate::spec::validate::validate_value_against_json_schema(
            schema,
            args_val,
            crate::spec::validate::ValidationDirection::Request,
        )
        .into_iter()
        .map(|v| serde_json::to_value(v).unwrap_or_else(|_| json!({})))
        .collect()
    }
    #[cfg(not(feature = "spec"))]
    {
        validate_against_input_schema(schema, args_val)
    }
}

fn with_optional_runtime<R>(runtime: Option<&TemplateRuntime>, f: impl FnOnce() -> R) -> R {
    let _guard = runtime.map(|rt| ScopedTemplateRuntime::enter(rt.clone()));
    f()
}

fn inject_mcp_vars(
    ctx: &mut RequestContext,
    req_id: &Value,
    method: &str,
    params: &Value,
    session: Option<&Arc<McpSession>>,
    stateless: Option<&StatelessCall>,
) {
    let vars = ctx.vars.get_or_insert_with(serde_json::Map::new);
    if let Some(args) = params.get("arguments") {
        vars.insert("args".to_string(), args.clone());
    }
    let tool = if method == "tools/call" {
        params.get("name").cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let uri = if method == "resources/read" {
        params.get("uri").cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let prompt = if method == "prompts/get" {
        params.get("name").cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let session_id = session.map_or(Value::Null, |s| json!(s.id));
    let protocol_version = match (session, stateless) {
        (Some(s), _) => json!(s.protocol_version.read().clone()),
        (None, Some(_)) => json!(MODERN_PROTOCOL_VERSION),
        (None, None) => Value::Null,
    };

    vars.insert(
        "mcp".to_string(),
        json!({
            "id": req_id,
            "method": method,
            "tool": tool,
            "uri": uri,
            "prompt": prompt,
            "arguments": params.get("arguments").cloned().unwrap_or_else(|| json!({})),
            "uri_params": ctx.captures,
            "params": params,
            "session_id": session_id,
            "protocol_version": protocol_version,
        }),
    );
}

async fn run_inner_generator(
    generator: &ResponseGenerator,
    ctx: &RequestContext,
    runtime: Option<TemplateRuntime>,
) -> crate::Result<DynamicResponse> {
    let mut header_map = HeaderMap::with_capacity(ctx.headers.len());
    for (k, v) in &ctx.headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            header_map.insert(name, val);
        }
    }
    let query_str = ctx.uri.split_once('?').map(|(_, q)| q);
    generator
        .generate_dynamic_with_runtime(
            &ctx.method,
            &ctx.path,
            query_str,
            &header_map,
            ctx.body_as_bytes(),
            ctx.captures.clone(),
            ctx.vars.as_ref(),
            runtime,
        )
        .await
}

fn envelope_plain_response(
    req_id: &Value,
    method: &str,
    params: &Value,
    dyn_resp: DynamicResponse,
    mut headers: FxHashMap<String, String>,
    session: Option<&Arc<McpSession>>,
    stateless: Option<&StatelessCall>,
) -> DynamicStreamOutcome {
    if let Some(extra) = dyn_resp.headers {
        for (k, v) in extra {
            if !k.eq_ignore_ascii_case("content-type") {
                headers.insert(k, v);
            }
        }
    }

    let body_str = String::from_utf8_lossy(&dyn_resp.body).into_owned();
    let parsed_json = serde_json::from_str::<Value>(&body_str).ok();

    // If the body is already a full JSON-RPC 2.0 envelope, pass it verbatim.
    let rpc = if let Some(ref val) = parsed_json
        && val.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
        && (val.get("result").is_some() || val.get("error").is_some())
    {
        val.clone()
    } else {
        let result = match method {
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                let mime = if parsed_json.is_some() {
                    "application/json"
                } else {
                    "text/plain"
                };
                json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": mime,
                        "text": body_str,
                    }]
                })
            }
            "prompts/get" => json!({
                "messages": [{
                    "role": "user",
                    "content": { "type": "text", "text": body_str }
                }]
            }),
            _ => {
                let mut out = serde_json::Map::new();
                out.insert(
                    "content".to_string(),
                    json!([{ "type": "text", "text": body_str }]),
                );
                if let Some(val) = parsed_json
                    && val.is_object()
                {
                    out.insert("structuredContent".to_string(), val);
                }
                if dyn_resp
                    .status
                    .is_some_and(|s| s.is_client_error() || s.is_server_error())
                {
                    out.insert("isError".to_string(), json!(true));
                }
                Value::Object(out)
            }
        };
        let rpc = json_rpc_result(req_id, &result);
        if let Some(call) = stateless {
            return stateless_reply(call, method, rpc, headers);
        }
        rpc
    };

    if let Some(sess) = session {
        let _ = sess.record_and_broadcast(SseMessage {
            id: None,
            event: Some("message".to_string()),
            data: rpc.to_string(),
            retry: None,
        });
    }
    build_json_response(StatusCode::OK, headers, &rpc)
}

#[allow(clippy::too_many_arguments)]
async fn stream_mcp_invocation(
    tx: mpsc::UnboundedSender<SseSinkMsg>,
    session: Option<Arc<McpSession>>,
    stateless: Option<StatelessCall>,
    resp: McpResponseConfig,
    mut ctx: RequestContext,
    req_id: Value,
    method: String,
    params: Value,
    progress_token: Option<Value>,
    runtime: Option<TemplateRuntime>,
) {
    let emit_json = |payload: &Value| -> bool {
        let raw_msg = SseMessage {
            id: None,
            event: Some("message".to_string()),
            data: payload.to_string(),
            retry: None,
        };
        let msg = match &session {
            Some(sess) => sess.record_and_broadcast(raw_msg),
            None => raw_msg,
        };
        tx.send(SseSinkMsg::Message(msg)).is_ok()
    };

    // 1. Log notifications (`notifications/message`)
    for log in &resp.logs {
        if let Some(ref d) = log.delay {
            sleep_if_nonzero(d.as_duration()).await;
        }
        let mut p = serde_json::Map::new();
        p.insert("level".to_string(), json!(log.level));
        if let Some(ref logger) = log.logger {
            p.insert("logger".to_string(), json!(logger));
        }
        let rendered_data =
            with_optional_runtime(runtime.as_ref(), || render_json_templates(&log.data, &ctx));
        p.insert("data".to_string(), rendered_data);
        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/message",
            "params": Value::Object(p),
        });
        if !emit_json(&notif) {
            return;
        }
    }

    // 2. Progress notifications (`notifications/progress`)
    if let Some(ref token) = progress_token {
        for step in &resp.progress {
            if let Some(ref d) = step.delay {
                sleep_if_nonzero(d.as_duration()).await;
            }
            let mut p = serde_json::Map::new();
            p.insert("progressToken".to_string(), token.clone());
            p.insert("progress".to_string(), json!(step.progress));
            if let Some(total) = step.total {
                p.insert("total".to_string(), json!(total));
            }
            if let Some(ref msg) = step.message {
                let rendered =
                    with_optional_runtime(runtime.as_ref(), || render_template_str(msg, &ctx));
                p.insert("message".to_string(), json!(rendered));
            }
            let notif = json!({
                "jsonrpc": "2.0",
                "method": "notifications/progress",
                "params": Value::Object(p),
            });
            if !emit_json(&notif) {
                return;
            }
        }
    }

    // 3. Server-initiated `elicitation/create` round-trip
    if let Some(ref elicit) = resp.elicitation
        && let Some(ref sess) = session
    {
        let srv_id = sess.next_server_request_id("srv-elicit");
        let (resp_tx, resp_rx) = oneshot::channel();
        sess.pending_requests.insert(srv_id.clone(), resp_tx);

        let request = json!({
            "jsonrpc": "2.0",
            "id": srv_id,
            "method": "elicitation/create",
            "params": elicitation_params(elicit, &ctx, runtime.as_ref()),
        });
        if !emit_json(&request) {
            let _ = sess.pending_requests.remove(&srv_id);
            return;
        }

        let timeout = elicit
            .timeout
            .as_ref()
            .map_or(DEFAULT_SERVER_REQUEST_TIMEOUT, DurationSpec::as_duration);
        if let Ok(Ok(reply)) = crate::task::timeout(timeout, resp_rx).await {
            let vars = ctx.vars.get_or_insert_with(serde_json::Map::new);
            let result_val = reply.get("result").cloned().unwrap_or(reply);
            vars.insert("elicitation".to_string(), result_val);
        } else {
            let _ = sess.pending_requests.remove(&srv_id);
            let err = json_rpc_error(
                &req_id,
                ERR_SERVER,
                "Elicitation request timed out waiting for client response",
                None,
            );
            let _ = emit_json(&err);
            let _ = tx.send(SseSinkMsg::Close);
            return;
        }
    }

    // 4. Server-initiated `sampling/createMessage` round-trip
    if let Some(ref sampling) = resp.sampling
        && let Some(ref sess) = session
    {
        let srv_id = sess.next_server_request_id("srv-sample");
        let (resp_tx, resp_rx) = oneshot::channel();
        sess.pending_requests.insert(srv_id.clone(), resp_tx);

        let request = json!({
            "jsonrpc": "2.0",
            "id": srv_id,
            "method": "sampling/createMessage",
            "params": sampling_params(sampling, &ctx, runtime.as_ref()),
        });
        if !emit_json(&request) {
            let _ = sess.pending_requests.remove(&srv_id);
            return;
        }

        let timeout = sampling
            .timeout
            .as_ref()
            .map_or(DEFAULT_SERVER_REQUEST_TIMEOUT, DurationSpec::as_duration);
        if let Ok(Ok(reply)) = crate::task::timeout(timeout, resp_rx).await {
            let vars = ctx.vars.get_or_insert_with(serde_json::Map::new);
            let result_val = reply.get("result").cloned().unwrap_or(reply);
            vars.insert("sampling".to_string(), result_val);
        } else {
            let _ = sess.pending_requests.remove(&srv_id);
            let err = json_rpc_error(
                &req_id,
                ERR_SERVER,
                "Sampling request timed out waiting for client response",
                None,
            );
            let _ = emit_json(&err);
            let _ = tx.send(SseSinkMsg::Close);
            return;
        }
    }

    // 5. Final JSON-RPC result
    let rpc = with_optional_runtime(runtime.as_ref(), || {
        render_mcp_rpc_response(&req_id, &method, &params, &resp, &ctx)
    });
    let rpc = match &stateless {
        Some(call) => call.finish(&method, rpc).1,
        None => rpc,
    };
    let _ = emit_json(&rpc);
    let _ = tx.send(SseSinkMsg::Close);
}

// ---------------------------------------------------------------------------
// 3. Dynamic catalog contribution helper for higher-priority `match.mcp` mocks
// ---------------------------------------------------------------------------

/// Build a [`McpCatalogContribution`] from a higher-priority `match.mcp` mock.
///
/// Merged into `tools/list`, `resources/list`, `resources/templates/list`, and
/// `prompts/list` so overridden or newly added capabilities are automatically
/// discoverable.
#[must_use]
pub fn catalog_contribution_from_mock(
    mock_id: &LeanString,
    matcher: &McpMatcher,
    resp: Option<&McpResponseConfig>,
) -> Option<McpCatalogContribution> {
    let mut contrib = McpCatalogContribution {
        mock_id: mock_id.clone(),
        ..McpCatalogContribution::default()
    };

    if let Some(tool_name) = matcher.tool.as_ref().and_then(McpPattern::as_exact) {
        contrib.tools.push(McpToolDef {
            name: tool_name.to_string(),
            title: resp.and_then(|r| r.title.clone()),
            description: resp.and_then(|r| r.description.clone()),
            input_schema: resp
                .and_then(|r| r.input_schema.clone())
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
            output_schema: resp.and_then(|r| r.output_schema.clone()),
            annotations: None,
            execution: None,
        });
    }

    if let Some(res_pat) = matcher.resource.as_ref() {
        if let Some(uri) = res_pat.as_exact() {
            contrib.resources.push(McpResourceDef {
                uri: uri.to_string(),
                name: mock_id.to_string(),
                description: resp.and_then(|r| r.description.clone()),
                mime_type: resp.and_then(|r| r.mime_type.clone()),
            });
        } else if let Some(tmpl) = res_pat.as_uri_template() {
            contrib.resource_templates.push(McpResourceTemplateDef {
                uri_template: tmpl.to_string(),
                name: mock_id.to_string(),
                description: resp.and_then(|r| r.description.clone()),
                mime_type: resp.and_then(|r| r.mime_type.clone()),
            });
        }
    }

    if let Some(prompt_name) = matcher.prompt.as_ref().and_then(McpPattern::as_exact) {
        contrib.prompts.push(McpPromptDef {
            name: prompt_name.to_string(),
            description: resp.and_then(|r| r.description.clone()),
            arguments: Vec::new(),
        });
    }

    (!contrib.is_empty()).then_some(contrib)
}

// ---------------------------------------------------------------------------
// 4. `serve: { protocol: mcp, mcp: { ... } }` expansion
// ---------------------------------------------------------------------------

/// Expand an inline `serve: { protocol: mcp, mcp: { ... } }` mount into mocks.
///
/// Emits per-capability mocks (`<id>#tool:<name>`, `<id>#resource:<name>`,
/// `<id>#prompt:<name>`), optional `<id>#oauth-protected-resource`, and
/// `<id>#lifecycle`.
pub fn expand_inline_mcp(
    template: MockDefinition,
    serve_opts: &McpServeOptions,
    behaviour: Behaviour,
    sessions: &Arc<McpSessionStore>,
    template_runtime: Option<&TemplateRuntime>,
) -> crate::Result<Vec<MockDefinition>> {
    let (endpoint_key, mcp_path) = extract_mcp_endpoint_key(&template.request);
    let policy =
        McpEndpointPolicy::from_serve_options(serve_opts, behaviour.validate.validates_request());
    let policy_guard = Arc::new(sessions.register_policy(endpoint_key, policy));

    let mut mocks = Vec::new();

    // 1. Optional OAuth 2.1 RFC 9728 Protected Resource Metadata endpoint
    if let Some(ref auth) = serve_opts.auth {
        mocks.push(build_oauth_mock_definition(&template, auth, &mcp_path));
    }

    // 2. Per-tool mocks (`<id>#tool:<name>`) at `template.priority` (default SERVED_PRIORITY = 50)
    for tool in &serve_opts.tools {
        let mut req = template.request.clone();
        req.methods.clear();
        req.methods.push(Method::POST);
        req.mcp_matcher = Some(McpMatcher::tool_exact(&tool.name));

        let driver = McpInvocationDriver::declarative(
            Arc::clone(sessions),
            mcp_path.clone(),
            tool.to_response_config(),
            Some(tool.input_schema.clone()),
            template_runtime.cloned(),
            None,
        );

        let mut def = template.clone();
        def.id = LeanString::from(format!("{}#tool:{}", template.id, tool.name));
        def.request = req;
        def.streaming = Some(StreamingResponse::DynamicStream(driver.into_handler()));
        mocks.push(def);
    }

    // 3. Per-resource mocks (`<id>#resource:<name>`) at `template.priority`
    for res in &serve_opts.resources {
        let mut req = template.request.clone();
        req.methods.clear();
        req.methods.push(Method::POST);
        req.mcp_matcher = Some(McpMatcher::resource_pattern(McpPattern::parse(
            &res.uri, true,
        )?));

        let driver = McpInvocationDriver::declarative(
            Arc::clone(sessions),
            mcp_path.clone(),
            res.to_response_config(),
            None,
            template_runtime.cloned(),
            None,
        );

        let mut def = template.clone();
        def.id = LeanString::from(format!("{}#resource:{}", template.id, res.name));
        def.request = req;
        def.streaming = Some(StreamingResponse::DynamicStream(driver.into_handler()));
        mocks.push(def);
    }

    // 4. Per-prompt mocks (`<id>#prompt:<name>`) at `template.priority`
    for prompt in &serve_opts.prompts {
        let mut req = template.request.clone();
        req.methods.clear();
        req.methods.push(Method::POST);
        req.mcp_matcher = Some(McpMatcher::prompt_exact(&prompt.name));

        let driver = McpInvocationDriver::declarative(
            Arc::clone(sessions),
            mcp_path.clone(),
            prompt.to_response_config(),
            None,
            template_runtime.cloned(),
            None,
        );

        let mut def = template.clone();
        def.id = LeanString::from(format!("{}#prompt:{}", template.id, prompt.name));
        def.request = req;
        def.streaming = Some(StreamingResponse::DynamicStream(driver.into_handler()));
        mocks.push(def);
    }

    // 5. Lifecycle mock (`<id>#lifecycle`, `POST`/`GET`/`DELETE`, `McpMatcher::any()`)
    //    Mounted at `template.priority.saturating_sub(1)` so per-capability mocks
    //    always win over the wildcard lifecycle catch-all regardless of insertion order.
    let mut lifecycle_req = template.request.clone();
    lifecycle_req.methods.clear();
    lifecycle_req.methods.push(Method::POST);
    lifecycle_req.methods.push(Method::GET);
    lifecycle_req.methods.push(Method::DELETE);
    lifecycle_req.mcp_matcher = Some(McpMatcher::any());

    let dispatcher = McpDispatcher::new(Arc::clone(sessions), mcp_path);
    let lifecycle_handler = build_lifecycle_handler(dispatcher, policy_guard);

    let mut lifecycle = template;
    lifecycle.id = LeanString::from(format!("{}#lifecycle", lifecycle.id));
    lifecycle.priority = lifecycle.priority.saturating_sub(1);
    lifecycle.request = lifecycle_req;
    lifecycle.streaming = Some(StreamingResponse::DynamicStream(lifecycle_handler));
    mocks.push(lifecycle);

    Ok(mocks)
}
