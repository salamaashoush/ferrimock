//! Mounting a schema-backed [`McpBackend`] as per-capability
//! [`MockDefinition`]s at `SERVED_PRIORITY = 50`.
//!
//! Emits:
//! - `<id>#oauth-protected-resource` (when `serve.mcp.auth` is configured)
//! - `<id>#tool:<name>` (one per tool)
//! - `<id>#resource:<name>` (one per static resource and resource template)
//! - `<id>#prompt:<name>` (one per prompt)
//! - `<id>#lifecycle` (`POST`/`GET`/`DELETE`, `McpMatcher::any()` at `priority - 1`)

use std::sync::Arc;

use bytes::Bytes;
use http::{Method, StatusCode};
use lean_string::LeanString;
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Value as JsonValue, json};

use crate::ai::{build_json_response, header_get_ci};
use crate::config::mcp::McpServeOptions;
use crate::mcp::auth::{build_oauth_mock_definition, check_bearer_auth};
use crate::mcp::dispatcher::McpDispatcher;
use crate::mcp::http::{build_lifecycle_handler, extract_mcp_endpoint_key};
use crate::mcp::protocol::{
    ERR_INVALID_REQUEST, ERR_PARSE, ERR_SESSION_NOT_FOUND, JsonRpcEnvelope, id_to_key,
    json_rpc_error,
};
use crate::mcp::session::{McpEndpointPolicy, McpSession, McpSessionStore};
use crate::mcp::{DEFAULT_PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS};
use crate::spec::bind::mcp::McpBackend;
use crate::spec::validate::{CONTRACT_WARNINGS_HEADER, format_warnings_header};
use crate::types::{
    DynamicResponse, DynamicStreamFn, DynamicStreamOutcome, McpMatcher, McpPattern, MockDefinition,
    RequestContext, SseMessage, StreamingResponse,
};

/// Expand a schema-backed [`McpBackend`] into per-capability [`MockDefinition`]s
/// plus the shared `<id>#lifecycle` handler.
pub fn bind_mcp(
    template: MockDefinition,
    backend: &McpBackend,
    serve_opts: Option<&McpServeOptions>,
    sessions: &Arc<McpSessionStore>,
) -> crate::Result<Vec<MockDefinition>> {
    let (endpoint_key, mcp_path) = extract_mcp_endpoint_key(&template.request);
    let policy = build_endpoint_policy(backend, serve_opts);
    let policy_guard = Arc::new(sessions.register_policy(endpoint_key, policy));

    let mut mocks = Vec::new();
    let mut used_ids: FxHashSet<String> = FxHashSet::default();

    // 1. Optional OAuth 2.1 RFC 9728 Protected Resource Metadata endpoint
    if let Some(auth) = serve_opts.and_then(|o| o.auth.as_ref()) {
        mocks.push(build_oauth_mock_definition(&template, auth, &mcp_path));
    }

    // 2. Per-tool mocks (`<id>#tool:<name>`)
    for bound_tool in &backend.tools {
        let mut req = template.request.clone();
        req.methods.clear();
        req.methods.push(Method::POST);
        req.mcp_matcher = Some(McpMatcher::tool_exact(&bound_tool.def.name));

        let tool = Arc::clone(bound_tool);
        let sess_store = Arc::clone(sessions);
        let path_clone = mcp_path.clone();
        let handler: DynamicStreamFn = Arc::new(move |ctx: RequestContext| {
            let tool = Arc::clone(&tool);
            let sess_store = Arc::clone(&sess_store);
            let path = path_clone.clone();
            Box::pin(async move {
                let prepared = match prepare_rpc_request(&sess_store, &path, &ctx) {
                    Ok(p) => p,
                    Err(early) => return Ok(early),
                };
                let exec = tool.execute(&prepared.req_id, &prepared.params, &ctx, &path);
                let mut headers = prepared.headers;
                if !exec.warnings.is_empty() {
                    headers.insert(
                        CONTRACT_WARNINGS_HEADER.to_ascii_lowercase(),
                        format_warnings_header(&exec.warnings),
                    );
                }
                if let Some(ref sess) = prepared.session {
                    let _ = sess.record_and_broadcast(SseMessage {
                        id: None,
                        event: Some("message".to_string()),
                        data: exec.rpc_payload.to_string(),
                        retry: None,
                    });
                }
                Ok(build_json_response(
                    StatusCode::OK,
                    headers,
                    &exec.rpc_payload,
                ))
            })
        });

        let mut def = template.clone();
        def.id = unique_mock_id(
            &format!("{}#tool:{}", template.id, bound_tool.def.name),
            &mut used_ids,
        );
        def.request = req;
        def.streaming = Some(StreamingResponse::DynamicStream(handler));
        mocks.push(def);
    }

    // 3. Per-resource mocks (`<id>#resource:<name>`) for static resources
    for bound_res in &backend.resources {
        let mut req = template.request.clone();
        req.methods.clear();
        req.methods.push(Method::POST);
        req.mcp_matcher = Some(McpMatcher::resource_pattern(McpPattern::Exact(
            bound_res.def.uri.clone(),
        )));

        let res = Arc::clone(bound_res);
        let sess_store = Arc::clone(sessions);
        let path_clone = mcp_path.clone();
        let handler: DynamicStreamFn = Arc::new(move |ctx: RequestContext| {
            let res = Arc::clone(&res);
            let sess_store = Arc::clone(&sess_store);
            let path = path_clone.clone();
            Box::pin(async move {
                let prepared = match prepare_rpc_request(&sess_store, &path, &ctx) {
                    Ok(p) => p,
                    Err(early) => return Ok(early),
                };
                let rpc = res.read(&prepared.req_id, &prepared.params);
                if let Some(ref sess) = prepared.session {
                    let _ = sess.record_and_broadcast(SseMessage {
                        id: None,
                        event: Some("message".to_string()),
                        data: rpc.to_string(),
                        retry: None,
                    });
                }
                Ok(build_json_response(StatusCode::OK, prepared.headers, &rpc))
            })
        });

        let mut def = template.clone();
        def.id = unique_mock_id(
            &format!("{}#resource:{}", template.id, bound_res.def.name),
            &mut used_ids,
        );
        def.request = req;
        def.streaming = Some(StreamingResponse::DynamicStream(handler));
        mocks.push(def);
    }

    // 4. Per-resource-template mocks (`<id>#resource:<name>`) for RFC 6570 URI templates
    for bound_tmpl in &backend.resource_templates {
        let mut req = template.request.clone();
        req.methods.clear();
        req.methods.push(Method::POST);
        req.mcp_matcher = Some(McpMatcher::resource_pattern(bound_tmpl.pattern.clone()));

        let tmpl = Arc::clone(bound_tmpl);
        let sess_store = Arc::clone(sessions);
        let path_clone = mcp_path.clone();
        let handler: DynamicStreamFn = Arc::new(move |ctx: RequestContext| {
            let tmpl = Arc::clone(&tmpl);
            let sess_store = Arc::clone(&sess_store);
            let path = path_clone.clone();
            Box::pin(async move {
                let prepared = match prepare_rpc_request(&sess_store, &path, &ctx) {
                    Ok(p) => p,
                    Err(early) => return Ok(early),
                };
                let rpc = tmpl.read(&prepared.req_id, &prepared.params, &ctx.captures);
                if let Some(ref sess) = prepared.session {
                    let _ = sess.record_and_broadcast(SseMessage {
                        id: None,
                        event: Some("message".to_string()),
                        data: rpc.to_string(),
                        retry: None,
                    });
                }
                Ok(build_json_response(StatusCode::OK, prepared.headers, &rpc))
            })
        });

        let mut def = template.clone();
        def.id = unique_mock_id(
            &format!("{}#resource:{}", template.id, bound_tmpl.def.name),
            &mut used_ids,
        );
        def.request = req;
        def.streaming = Some(StreamingResponse::DynamicStream(handler));
        mocks.push(def);
    }

    // 5. Per-prompt mocks (`<id>#prompt:<name>`)
    for bound_prompt in &backend.prompts {
        let mut req = template.request.clone();
        req.methods.clear();
        req.methods.push(Method::POST);
        req.mcp_matcher = Some(McpMatcher::prompt_exact(&bound_prompt.def.name));

        let prompt = Arc::clone(bound_prompt);
        let sess_store = Arc::clone(sessions);
        let path_clone = mcp_path.clone();
        let handler: DynamicStreamFn = Arc::new(move |ctx: RequestContext| {
            let prompt = Arc::clone(&prompt);
            let sess_store = Arc::clone(&sess_store);
            let path = path_clone.clone();
            Box::pin(async move {
                let prepared = match prepare_rpc_request(&sess_store, &path, &ctx) {
                    Ok(p) => p,
                    Err(early) => return Ok(early),
                };
                let rpc = prompt.get(&prepared.req_id, &prepared.params);
                if let Some(ref sess) = prepared.session {
                    let _ = sess.record_and_broadcast(SseMessage {
                        id: None,
                        event: Some("message".to_string()),
                        data: rpc.to_string(),
                        retry: None,
                    });
                }
                Ok(build_json_response(StatusCode::OK, prepared.headers, &rpc))
            })
        });

        let mut def = template.clone();
        def.id = unique_mock_id(
            &format!("{}#prompt:{}", template.id, bound_prompt.def.name),
            &mut used_ids,
        );
        def.request = req;
        def.streaming = Some(StreamingResponse::DynamicStream(handler));
        mocks.push(def);
    }

    // 6. Lifecycle mock (`<id>#lifecycle`) at `priority - 1` so per-capability mocks always win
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

fn build_endpoint_policy(
    backend: &McpBackend,
    serve_opts: Option<&McpServeOptions>,
) -> McpEndpointPolicy {
    let validate_strict = backend.behaviour.validate.rejects_request();
    let manifest = &backend.manifest;

    let mut policy = match serve_opts {
        Some(opts) => McpEndpointPolicy::from_serve_options(opts, validate_strict),
        None => McpEndpointPolicy {
            validate_strict,
            ..McpEndpointPolicy::default()
        },
    };

    // Apply manifest metadata unless explicitly overridden by serve.mcp options.
    if let Some(ref name) = manifest.server_name
        && (serve_opts.is_none() || policy.server_name == "ferrimock-mcp")
    {
        policy.server_name.clone_from(name);
    }
    if let Some(ref ver) = manifest.server_version
        && (serve_opts.is_none() || policy.server_version == "1.0.0")
    {
        policy.server_version.clone_from(ver);
    }
    if policy.protocol_version.is_none() {
        policy.protocol_version = manifest
            .protocol_version
            .clone()
            .or_else(|| Some(DEFAULT_PROTOCOL_VERSION.to_string()));
    }
    if policy.instructions.is_none() {
        policy.instructions.clone_from(&manifest.instructions);
    }

    policy.base_tools.clone_from(&manifest.tools);
    policy.base_resources.clone_from(&manifest.resources);
    policy
        .base_resource_templates
        .clone_from(&manifest.resource_templates);
    policy.base_prompts.clone_from(&manifest.prompts);
    policy
}

fn unique_mock_id(base: &str, used: &mut FxHashSet<String>) -> LeanString {
    if used.insert(base.to_string()) {
        return LeanString::from(base);
    }
    let mut n = 2u32;
    loop {
        let candidate = format!("{base}#{n}");
        if used.insert(candidate.clone()) {
            return LeanString::from(candidate.as_str());
        }
        n = n.saturating_add(1);
    }
}

struct PreparedRpc {
    req_id: JsonValue,
    params: JsonValue,
    session: Option<Arc<McpSession>>,
    headers: FxHashMap<String, String>,
}

fn prepare_rpc_request(
    sessions: &McpSessionStore,
    mcp_path: &str,
    ctx: &RequestContext,
) -> Result<PreparedRpc, DynamicStreamOutcome> {
    let host = header_get_ci(&ctx.headers, "host");
    let policy = sessions.policy_for(host, mcp_path);

    // 1. OAuth 2.1 Bearer auth check
    if let Some(unauth) = check_bearer_auth(policy.auth.as_ref(), mcp_path, ctx) {
        return Err(unauth);
    }

    // 2. MCP-Protocol-Version header validation
    if let Some(version) = header_get_ci(&ctx.headers, "mcp-protocol-version") {
        let trimmed = version.trim();
        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&trimmed) {
            let body = json!({
                "jsonrpc": "2.0",
                "error": {
                    "code": ERR_INVALID_REQUEST,
                    "message": format!("Unsupported MCP-Protocol-Version: {trimmed}"),
                    "data": { "supported": SUPPORTED_PROTOCOL_VERSIONS },
                }
            });
            return Err(build_json_response(
                StatusCode::BAD_REQUEST,
                FxHashMap::default(),
                &body,
            ));
        }
    }

    // 3. Accept negotiation
    let accept = header_get_ci(&ctx.headers, "accept");
    let allows_json = accept.is_none_or(|a| {
        let lower = a.to_ascii_lowercase();
        lower.contains("application/json") || lower.contains("*/*")
    });
    let allows_sse = accept.is_none_or(|a| {
        let lower = a.to_ascii_lowercase();
        lower.contains("text/event-stream") || lower.contains("*/*")
    });
    if !allows_json && !allows_sse {
        let body = json!({
            "error": "Not Acceptable: client must accept application/json or text/event-stream",
        });
        return Err(build_json_response(
            StatusCode::NOT_ACCEPTABLE,
            FxHashMap::default(),
            &body,
        ));
    }

    // 4. Shared session resolution
    let session = if policy.sessions.enabled {
        let header_sid = header_get_ci(&ctx.headers, "mcp-session-id")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match header_sid {
            None if policy.sessions.required => {
                let body = json!({
                    "jsonrpc": "2.0",
                    "error": {
                        "code": ERR_INVALID_REQUEST,
                        "message": "Missing required Mcp-Session-Id header",
                    }
                });
                return Err(build_json_response(
                    StatusCode::BAD_REQUEST,
                    FxHashMap::default(),
                    &body,
                ));
            }
            None => None,
            Some(sid) => {
                if let Some(s) = sessions.get_session(host, mcp_path, sid) {
                    Some(s)
                } else {
                    let body = json!({
                        "jsonrpc": "2.0",
                        "error": {
                            "code": ERR_SESSION_NOT_FOUND,
                            "message": format!("Unknown or terminated MCP session: {sid}"),
                        }
                    });
                    return Err(build_json_response(
                        StatusCode::NOT_FOUND,
                        FxHashMap::default(),
                        &body,
                    ));
                }
            }
        }
    } else {
        None
    };

    // 5. Parse JSON-RPC envelope
    let Some(payload) = ctx.body_json.as_ref() else {
        let err = json_rpc_error(
            &JsonValue::Null,
            ERR_PARSE,
            "Parse error: invalid JSON body",
            None,
        );
        return Err(build_json_response(
            StatusCode::BAD_REQUEST,
            FxHashMap::default(),
            &err,
        ));
    };

    let (req_id, params) = match JsonRpcEnvelope::parse(payload) {
        Ok(JsonRpcEnvelope::Request { id, params, .. }) => (id, params),
        Ok(JsonRpcEnvelope::Notification { .. }) => {
            return Err(DynamicStreamOutcome::Buffered(DynamicResponse {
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
                    let _ = waiter.send(payload.clone());
                }
            }
            return Err(DynamicStreamOutcome::Buffered(DynamicResponse {
                status: Some(StatusCode::ACCEPTED),
                headers: None,
                body: Bytes::new(),
                ..DynamicResponse::default()
            }));
        }
        Err((id, code, msg)) => {
            let err = json_rpc_error(&id, code, msg, None);
            return Err(build_json_response(
                StatusCode::BAD_REQUEST,
                FxHashMap::default(),
                &err,
            ));
        }
    };

    let mut headers = FxHashMap::default();
    if let Some(ref sess) = session {
        headers.insert("mcp-session-id".to_string(), sess.id.clone());
        headers.insert(
            "mcp-protocol-version".to_string(),
            sess.protocol_version.read().clone(),
        );
    }

    Ok(PreparedRpc {
        req_id,
        params,
        session,
        headers,
    })
}
