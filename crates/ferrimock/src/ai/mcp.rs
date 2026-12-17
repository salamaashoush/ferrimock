//! Full MCP Streamable HTTP Server mock driver (`2025-03-26` / `2025-06-18` / `2025-11-25`).
//!
//! Includes session lifecycle, `EventRingBuffer` `Last-Event-ID` replay,
//! request-scoped SSE streaming, bidirectional `elicitation/create` &
//! `sampling/createMessage` oneshot correlation, and OAuth 2.1 RFC 9728 metadata.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use dashmap::DashMap;
use http::StatusCode;
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use tokio::sync::{Notify, broadcast, mpsc, oneshot};
use uuid::Uuid;

use crate::ai::cadence::{render_json_templates, render_template_str, sleep_if_nonzero};
use crate::ai::{build_json_response, header_get_ci};
use crate::config::ai::{DurationSpec, McpAuthConfig, McpConfig, McpToolConfig};
use crate::types::{
    DynamicResponse, DynamicStreamFn, DynamicStreamOutcome, RequestContext, SseMessage, SseSinkMsg,
};

/// Supported MCP Streamable HTTP protocol versions.
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-11-25";
const DEFAULT_SERVER_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Bounded ring buffer of session SSE events for `Last-Event-ID` replay.
#[derive(Debug)]
struct EventRingBuffer {
    capacity: usize,
    entries: VecDeque<(u64, SseMessage)>,
}

impl EventRingBuffer {
    fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            entries: VecDeque::with_capacity(cap),
        }
    }

    fn push(&mut self, seq: u64, msg: SseMessage) {
        if self.entries.len() >= self.capacity {
            let _ = self.entries.pop_front();
        }
        self.entries.push_back((seq, msg));
    }

    /// Return every buffered event strictly after `last_event_id`.
    fn events_after(&self, last_event_id: &str) -> Vec<(u64, SseMessage)> {
        let trimmed = last_event_id.trim();
        if let Ok(last_seq) = trimmed.parse::<u64>() {
            return self
                .entries
                .iter()
                .filter(|(seq, _)| *seq > last_seq)
                .cloned()
                .collect();
        }
        // Fallback: exact string id match
        if let Some(pos) = self
            .entries
            .iter()
            .position(|(_, msg)| msg.id.as_deref() == Some(trimmed))
        {
            return self.entries.iter().skip(pos + 1).cloned().collect();
        }
        Vec::new()
    }
}

/// Live state for a single MCP session (`Mcp-Session-Id`).
struct McpSession {
    id: String,
    protocol_version: RwLock<String>,
    next_event_id: AtomicU64,
    next_server_req_id: AtomicU64,
    event_ring: Mutex<EventRingBuffer>,
    broadcast_tx: broadcast::Sender<(u64, SseMessage)>,
    pending_requests: DashMap<String, oneshot::Sender<Value>>,
    subscriptions: DashMap<String, ()>,
    closed: AtomicBool,
    close_notify: Notify,
}

impl McpSession {
    fn new(id: String, protocol_version: String, buffer_size: usize) -> Self {
        let (broadcast_tx, _) = broadcast::channel(buffer_size.max(32));
        Self {
            id,
            protocol_version: RwLock::new(protocol_version),
            next_event_id: AtomicU64::new(0),
            next_server_req_id: AtomicU64::new(1),
            event_ring: Mutex::new(EventRingBuffer::new(buffer_size)),
            broadcast_tx,
            pending_requests: DashMap::new(),
            subscriptions: DashMap::new(),
            closed: AtomicBool::new(false),
            close_notify: Notify::new(),
        }
    }

    /// Record an event with a monotonic id, store it in the replay ring, and
    /// broadcast it to any live `GET` SSE subscribers.
    fn record_and_broadcast(&self, mut msg: SseMessage) -> SseMessage {
        let seq = self.next_event_id.fetch_add(1, Ordering::SeqCst) + 1;
        msg.id = Some(seq.to_string());
        {
            let mut ring = self.event_ring.lock();
            ring.push(seq, msg.clone());
        }
        let _ = self.broadcast_tx.send((seq, msg.clone()));
        msg
    }

    fn next_server_request_id(&self, prefix: &str) -> String {
        let n = self.next_server_req_id.fetch_add(1, Ordering::SeqCst);
        format!("{prefix}-{n}")
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.close_notify.notify_waiters();
        // Drop any pending server-request waiters so in-flight tool calls unblock.
        let keys: Vec<String> = self
            .pending_requests
            .iter()
            .map(|e| e.key().clone())
            .collect();
        for key in keys {
            let _ = self.pending_requests.remove(&key);
        }
    }
}

/// Shared state backing one MCP Streamable HTTP endpoint.
struct McpServerState {
    config: Arc<McpConfig>,
    mcp_path: String,
    sessions: DashMap<String, Arc<McpSession>>,
}

/// Build a [`DynamicStreamFn`] implementing MCP Streamable HTTP (`POST`, `GET`, `DELETE`).
#[must_use]
pub fn build_handler(config: Arc<McpConfig>, mcp_path: String) -> DynamicStreamFn {
    let state = Arc::new(McpServerState {
        config,
        mcp_path,
        sessions: DashMap::new(),
    });
    Arc::new(move |ctx: RequestContext| {
        let st = Arc::clone(&state);
        Box::pin(async move { Ok(handle_mcp_request(st, ctx).await) })
    })
}

/// Build the RFC 9728 OAuth 2.1 Protected Resource Metadata JSON payload.
#[must_use]
pub fn build_oauth_metadata_json(auth: &McpAuthConfig, mcp_path: &str) -> Value {
    let resource = auth
        .resource
        .clone()
        .unwrap_or_else(|| format!("http://localhost{mcp_path}"));
    let mut obj = serde_json::Map::new();
    obj.insert("resource".to_string(), json!(resource));
    obj.insert(
        "authorization_servers".to_string(),
        json!(auth.authorization_servers),
    );
    obj.insert(
        "bearer_methods_supported".to_string(),
        json!(auth.bearer_methods_supported),
    );
    if !auth.scopes_supported.is_empty() {
        obj.insert("scopes_supported".to_string(), json!(auth.scopes_supported));
    }
    Value::Object(obj)
}

fn check_bearer_auth(state: &McpServerState, ctx: &RequestContext) -> Option<DynamicStreamOutcome> {
    let auth = state.config.auth.as_ref()?;
    if !auth.require_bearer {
        return None;
    }

    let token = header_get_ci(&ctx.headers, "authorization")
        .and_then(|val| {
            let trimmed = val.trim();
            trimmed
                .strip_prefix("Bearer ")
                .or_else(|| trimmed.strip_prefix("bearer "))
        })
        .map(str::trim)
        .filter(|t| !t.is_empty());

    let authorized = match token {
        Some(_) if auth.valid_tokens.is_empty() => true,
        Some(t) => auth.valid_tokens.iter().any(|allowed| allowed == t),
        None => false,
    };

    if authorized {
        return None;
    }

    let metadata_url = auth.resource_metadata_url.clone().unwrap_or_else(|| {
        let host = header_get_ci(&ctx.headers, "host").unwrap_or("localhost");
        let suffix = if state.mcp_path == "/" {
            String::new()
        } else {
            state.mcp_path.clone()
        };
        format!("http://{host}/.well-known/oauth-protected-resource{suffix}")
    });

    let mut challenge = format!("Bearer resource_metadata=\"{metadata_url}\"");
    if !auth.scopes_supported.is_empty() {
        let _ = write!(challenge, ", scope=\"{}\"", auth.scopes_supported.join(" "));
    }

    let mut headers = FxHashMap::default();
    headers.insert("www-authenticate".to_string(), challenge);
    let body = json!({
        "error": "invalid_token",
        "error_description": "A valid OAuth 2.1 Bearer token is required to access this MCP resource.",
    });
    Some(build_json_response(StatusCode::UNAUTHORIZED, headers, &body))
}

fn validate_protocol_version(ctx: &RequestContext) -> Option<DynamicStreamOutcome> {
    let version = header_get_ci(&ctx.headers, "mcp-protocol-version")?;
    let trimmed = version.trim();
    if SUPPORTED_PROTOCOL_VERSIONS.contains(&trimmed) {
        return None;
    }
    let body = json!({
        "jsonrpc": "2.0",
        "error": {
            "code": -32600,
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

fn json_rpc_error(id: &Value, code: i64, message: impl Into<String>, data: Option<Value>) -> Value {
    let mut err = serde_json::Map::new();
    err.insert("code".to_string(), json!(code));
    err.insert("message".to_string(), json!(message.into()));
    if let Some(d) = data {
        err.insert("data".to_string(), d);
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": Value::Object(err),
    })
}

fn json_rpc_result(id: &Value, result: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn id_to_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn resolve_session(
    state: &McpServerState,
    ctx: &RequestContext,
) -> Result<Option<Arc<McpSession>>, DynamicStreamOutcome> {
    if !state.config.sessions.enabled {
        return Ok(None);
    }
    let header_sid = header_get_ci(&ctx.headers, "mcp-session-id")
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match header_sid {
        None => {
            if state.config.sessions.required {
                let body = json!({
                    "jsonrpc": "2.0",
                    "error": {
                        "code": -32600,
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
            if let Some(entry) = state.sessions.get(sid) {
                Ok(Some(Arc::clone(entry.value())))
            } else {
                let body = json!({
                    "jsonrpc": "2.0",
                    "error": {
                        "code": -32001,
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

async fn handle_mcp_request(state: Arc<McpServerState>, ctx: RequestContext) -> DynamicStreamOutcome {
    if let Some(unauth) = check_bearer_auth(&state, &ctx) {
        return unauth;
    }

    if let Some(bad_ver) = validate_protocol_version(&ctx) {
        return bad_ver;
    }

    match ctx.method.as_str() {
        "POST" => handle_post(state, ctx).await,
        "GET" => handle_get(&state, &ctx),
        "DELETE" => handle_delete(&state, &ctx),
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

fn handle_delete(state: &McpServerState, ctx: &RequestContext) -> DynamicStreamOutcome {
    let sid = header_get_ci(&ctx.headers, "mcp-session-id")
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let Some(sid) = sid else {
        let body = json!({ "error": "Missing Mcp-Session-Id header" });
        return build_json_response(StatusCode::BAD_REQUEST, FxHashMap::default(), &body);
    };

    if let Some((_, session)) = state.sessions.remove(sid) {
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

fn handle_get(state: &McpServerState, ctx: &RequestContext) -> DynamicStreamOutcome {
    let accept = header_get_ci(&ctx.headers, "accept");
    if !accept_allows(accept, "text/event-stream") {
        let body = json!({
            "error": "Not Acceptable: GET MCP stream requires Accept: text/event-stream",
        });
        return build_json_response(StatusCode::NOT_ACCEPTABLE, FxHashMap::default(), &body);
    }

    let session = match resolve_session(state, ctx) {
        Ok(Some(s)) => s,
        Ok(None) => {
            let body = json!({ "error": "GET SSE stream requires an active MCP session" });
            return build_json_response(StatusCode::BAD_REQUEST, FxHashMap::default(), &body);
        }
        Err(err_outcome) => return err_outcome,
    };

    // Subscribe to live broadcast BEFORE reading ring buffer so no event is missed.
    let mut bcast_rx = session.broadcast_tx.subscribe();
    let replay = header_get_ci(&ctx.headers, "last-event-id").map_or_else(Vec::new, |last_id| {
        let ring = session.event_ring.lock();
        ring.events_after(last_id)
    });

    let mut headers = FxHashMap::default();
    headers.insert("mcp-session-id".to_string(), session.id.clone());
    headers.insert(
        "mcp-protocol-version".to_string(),
        session.protocol_version.read().clone(),
    );

    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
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
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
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

async fn handle_post(state: Arc<McpServerState>, ctx: RequestContext) -> DynamicStreamOutcome {
    let accept = header_get_ci(&ctx.headers, "accept").map(str::to_string);
    let allows_json = accept_allows(accept.as_deref(), "application/json");
    let allows_sse = accept_allows(accept.as_deref(), "text/event-stream");
    if !allows_json && !allows_sse {
        let body = json!({
            "error": "Not Acceptable: client must accept application/json or text/event-stream",
        });
        return build_json_response(StatusCode::NOT_ACCEPTABLE, FxHashMap::default(), &body);
    }

    let Some(payload) = ctx.body_json.clone() else {
        let err = json_rpc_error(&Value::Null, -32700, "Parse error: invalid JSON body", None);
        return build_json_response(StatusCode::BAD_REQUEST, FxHashMap::default(), &err);
    };

    let Some(obj) = payload.as_object() else {
        let err = json_rpc_error(
            &Value::Null,
            -32600,
            "Invalid Request: JSON-RPC payload must be an object",
            None,
        );
        return build_json_response(StatusCode::BAD_REQUEST, FxHashMap::default(), &err);
    };

    let method = obj.get("method").and_then(Value::as_str);
    let id = obj.get("id").cloned();
    let has_result_or_error = obj.contains_key("result") || obj.contains_key("error");

    // 1. Client JSON-RPC response (reply to server-initiated elicitation/sampling)
    if method.is_none() && has_result_or_error {
        let session = match resolve_session(&state, &ctx) {
            Ok(s) => s,
            Err(err_outcome) => return err_outcome,
        };
        if let (Some(sess), Some(resp_id)) = (session, id) {
            let key = id_to_key(&resp_id);
            if let Some((_, waiter)) = sess.pending_requests.remove(&key) {
                let _ = waiter.send(payload);
            }
        }
        return DynamicStreamOutcome::Buffered(DynamicResponse {
            status: Some(StatusCode::ACCEPTED),
            headers: None,
            body: Bytes::new(),
            ..DynamicResponse::default()
        });
    }

    let Some(method_name) = method else {
        let err = json_rpc_error(
            id.as_ref().unwrap_or(&Value::Null),
            -32600,
            "Invalid Request: missing 'method'",
            None,
        );
        return build_json_response(StatusCode::BAD_REQUEST, FxHashMap::default(), &err);
    };

    // 2. Notification (no `id` -> 202 Accepted empty body)
    let Some(req_id) = id else {
        if let Err(err_outcome) = resolve_session(&state, &ctx) {
            return err_outcome;
        }
        return DynamicStreamOutcome::Buffered(DynamicResponse {
            status: Some(StatusCode::ACCEPTED),
            headers: None,
            body: Bytes::new(),
            ..DynamicResponse::default()
        });
    };

    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

    // 3. `initialize` — creates session and negotiates protocol version
    if method_name == "initialize" {
        return handle_initialize(&state, &req_id, &params);
    }

    // 4. All other JSON-RPC requests require valid session (if enabled)
    let session = match resolve_session(&state, &ctx) {
        Ok(s) => s,
        Err(err_outcome) => return err_outcome,
    };

    let mut headers = FxHashMap::default();
    if let Some(ref sess) = session {
        headers.insert("mcp-session-id".to_string(), sess.id.clone());
        headers.insert(
            "mcp-protocol-version".to_string(),
            sess.protocol_version.read().clone(),
        );
    }

    match method_name {
        "ping" => build_json_response(StatusCode::OK, headers, &json_rpc_result(&req_id, &json!({}))),
        "tools/list" => {
            let tools: Vec<Value> = state
                .config
                .tools
                .iter()
                .map(|t| {
                    let mut m = serde_json::Map::new();
                    m.insert("name".to_string(), json!(t.name));
                    if let Some(ref title) = t.title {
                        m.insert("title".to_string(), json!(title));
                    }
                    if let Some(ref desc) = t.description {
                        m.insert("description".to_string(), json!(desc));
                    }
                    m.insert("inputSchema".to_string(), t.input_schema.clone());
                    if let Some(ref out_schema) = t.output_schema {
                        m.insert("outputSchema".to_string(), out_schema.clone());
                    }
                    Value::Object(m)
                })
                .collect();
            build_json_response(
                StatusCode::OK,
                headers,
                &json_rpc_result(&req_id, &json!({ "tools": tools })),
            )
        }
        "resources/list" => {
            let resources: Vec<Value> = state
                .config
                .resources
                .iter()
                .map(|r| {
                    let mut m = serde_json::Map::new();
                    m.insert("uri".to_string(), json!(r.uri));
                    m.insert("name".to_string(), json!(r.name));
                    if let Some(ref desc) = r.description {
                        m.insert("description".to_string(), json!(desc));
                    }
                    if let Some(ref mime) = r.mime_type {
                        m.insert("mimeType".to_string(), json!(mime));
                    }
                    Value::Object(m)
                })
                .collect();
            build_json_response(
                StatusCode::OK,
                headers,
                &json_rpc_result(&req_id, &json!({ "resources": resources })),
            )
        }
        "resources/templates/list" => {
            let templates: Vec<Value> = state
                .config
                .resource_templates
                .iter()
                .map(|rt| {
                    let mut m = serde_json::Map::new();
                    m.insert("uriTemplate".to_string(), json!(rt.uri_template));
                    m.insert("name".to_string(), json!(rt.name));
                    if let Some(ref desc) = rt.description {
                        m.insert("description".to_string(), json!(desc));
                    }
                    if let Some(ref mime) = rt.mime_type {
                        m.insert("mimeType".to_string(), json!(mime));
                    }
                    Value::Object(m)
                })
                .collect();
            build_json_response(
                StatusCode::OK,
                headers,
                &json_rpc_result(&req_id, &json!({ "resourceTemplates": templates })),
            )
        }
        "resources/read" => {
            let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
            if let Some(res) = state.config.resources.iter().find(|r| r.uri == uri) {
                let mut item = serde_json::Map::new();
                item.insert("uri".to_string(), json!(res.uri));
                if let Some(ref mime) = res.mime_type {
                    item.insert("mimeType".to_string(), json!(mime));
                }
                if let Some(ref text) = res.text {
                    item.insert("text".to_string(), json!(render_template_str(text, &ctx)));
                }
                if let Some(ref blob) = res.blob {
                    item.insert("blob".to_string(), json!(blob));
                }
                build_json_response(
                    StatusCode::OK,
                    headers,
                    &json_rpc_result(&req_id, &json!({ "contents": [Value::Object(item)] })),
                )
            } else {
                build_json_response(
                    StatusCode::OK,
                    headers,
                    &json_rpc_error(
                        &req_id,
                        -32002,
                        format!("Resource not found: {uri}"),
                        Some(json!({ "uri": uri })),
                    ),
                )
            }
        }
        "resources/subscribe" => {
            let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
            if let Some(ref sess) = session
                && !uri.is_empty()
            {
                sess.subscriptions.insert(uri.to_string(), ());
            }
            build_json_response(StatusCode::OK, headers, &json_rpc_result(&req_id, &json!({})))
        }
        "resources/unsubscribe" => {
            let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
            if let Some(ref sess) = session {
                let _ = sess.subscriptions.remove(uri);
            }
            build_json_response(StatusCode::OK, headers, &json_rpc_result(&req_id, &json!({})))
        }
        "prompts/list" => {
            let prompts: Vec<Value> = state
                .config
                .prompts
                .iter()
                .map(|p| {
                    let mut m = serde_json::Map::new();
                    m.insert("name".to_string(), json!(p.name));
                    if let Some(ref desc) = p.description {
                        m.insert("description".to_string(), json!(desc));
                    }
                    if !p.arguments.is_empty() {
                        let args: Vec<Value> = p
                            .arguments
                            .iter()
                            .map(|a| {
                                let mut am = serde_json::Map::new();
                                am.insert("name".to_string(), json!(a.name));
                                if let Some(ref d) = a.description {
                                    am.insert("description".to_string(), json!(d));
                                }
                                am.insert("required".to_string(), json!(a.required));
                                Value::Object(am)
                            })
                            .collect();
                        m.insert("arguments".to_string(), Value::Array(args));
                    }
                    Value::Object(m)
                })
                .collect();
            build_json_response(
                StatusCode::OK,
                headers,
                &json_rpc_result(&req_id, &json!({ "prompts": prompts })),
            )
        }
        "prompts/get" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if let Some(prompt) = state.config.prompts.iter().find(|p| p.name == name) {
                let mut render_ctx = ctx.clone();
                if let Some(args) = params.get("arguments") {
                    let vars = render_ctx.vars.get_or_insert_with(serde_json::Map::new);
                    vars.insert("args".to_string(), args.clone());
                }
                let messages: Vec<Value> = prompt
                    .messages
                    .iter()
                    .map(|m| render_json_templates(m, &render_ctx))
                    .collect();
                let mut res = serde_json::Map::new();
                if let Some(ref desc) = prompt.description {
                    res.insert("description".to_string(), json!(desc));
                }
                res.insert("messages".to_string(), Value::Array(messages));
                build_json_response(
                    StatusCode::OK,
                    headers,
                    &json_rpc_result(&req_id, &Value::Object(res)),
                )
            } else {
                build_json_response(
                    StatusCode::OK,
                    headers,
                    &json_rpc_error(&req_id, -32602, format!("Unknown prompt: {name}"), None),
                )
            }
        }
        "tools/call" => {
            handle_tool_call(
                &state,
                session,
                ctx,
                req_id,
                params,
                headers,
                accept.as_deref(),
            )
            .await
        }
        other => build_json_response(
            StatusCode::OK,
            headers,
            &json_rpc_error(&req_id, -32601, format!("Method not found: {other}"), None),
        ),
    }
}

fn handle_initialize(
    state: &McpServerState,
    req_id: &Value,
    params: &Value,
) -> DynamicStreamOutcome {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_PROTOCOL_VERSION);

    let negotiated = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
        requested.to_string()
    } else {
        state
            .config
            .protocol_version
            .clone()
            .unwrap_or_else(|| DEFAULT_PROTOCOL_VERSION.to_string())
    };

    let mut headers = FxHashMap::default();
    headers.insert("mcp-protocol-version".to_string(), negotiated.clone());

    if state.config.sessions.enabled {
        let session_id = Uuid::new_v4().to_string();
        let session = Arc::new(McpSession::new(
            session_id.clone(),
            negotiated.clone(),
            state.config.sessions.event_buffer_size,
        ));
        state.sessions.insert(session_id.clone(), session);
        headers.insert("mcp-session-id".to_string(), session_id);
    }

    let mut result = serde_json::Map::new();
    result.insert("protocolVersion".to_string(), json!(negotiated));
    result.insert(
        "capabilities".to_string(),
        json!({
            "tools": { "listChanged": false },
            "resources": { "subscribe": true, "listChanged": false },
            "prompts": { "listChanged": false },
            "logging": {},
        }),
    );
    result.insert(
        "serverInfo".to_string(),
        json!({
            "name": state.config.server_name,
            "version": state.config.server_version,
        }),
    );
    if let Some(ref instructions) = state.config.instructions {
        result.insert("instructions".to_string(), json!(instructions));
    }

    build_json_response(
        StatusCode::OK,
        headers,
        &json_rpc_result(req_id, &Value::Object(result)),
    )
}

#[allow(clippy::unused_async)]
async fn handle_tool_call(
    state: &McpServerState,
    session: Option<Arc<McpSession>>,
    mut ctx: RequestContext,
    req_id: Value,
    params: Value,
    headers: FxHashMap<String, String>,
    accept: Option<&str>,
) -> DynamicStreamOutcome {
    let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let Some(tool) = state
        .config
        .tools
        .iter()
        .find(|t| t.name == tool_name)
        .cloned()
    else {
        return build_json_response(
            StatusCode::OK,
            headers,
            &json_rpc_error(&req_id, -32602, format!("Unknown tool: {tool_name}"), None),
        );
    };

    if let Some(args) = params.get("arguments") {
        let vars = ctx.vars.get_or_insert_with(serde_json::Map::new);
        vars.insert("args".to_string(), args.clone());
    }

    let progress_token = params
        .get("_meta")
        .and_then(|m| m.get("progressToken"))
        .cloned();

    let wants_sse = accept_explicitly_includes(accept, "text/event-stream");
    let has_streaming_work = !tool.logs.is_empty()
        || (progress_token.is_some() && !tool.progress_steps.is_empty())
        || tool.elicitation.is_some()
        || tool.sampling.is_some();

    if !wants_sse || !has_streaming_work {
        let result_val = build_tool_result(&tool, &ctx);
        let rpc = json_rpc_result(&req_id, &result_val);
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

    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        stream_tool_call(tx, session, tool, ctx, req_id, progress_token).await;
    });

    DynamicStreamOutcome::Sse {
        status: StatusCode::OK,
        headers,
        rx,
    }
}

async fn stream_tool_call(
    tx: mpsc::UnboundedSender<SseSinkMsg>,
    session: Option<Arc<McpSession>>,
    tool: McpToolConfig,
    mut ctx: RequestContext,
    req_id: Value,
    progress_token: Option<Value>,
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
    for log in &tool.logs {
        if let Some(ref d) = log.delay {
            sleep_if_nonzero(d.as_duration()).await;
        }
        let mut p = serde_json::Map::new();
        p.insert("level".to_string(), json!(log.level));
        if let Some(ref logger) = log.logger {
            p.insert("logger".to_string(), json!(logger));
        }
        p.insert("data".to_string(), render_json_templates(&log.data, &ctx));
        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/message",
            "params": Value::Object(p),
        });
        if !emit_json(&notif) {
            return;
        }
    }

    // 2. Progress notifications (`notifications/progress`) when `_meta.progressToken` present
    if let Some(ref token) = progress_token {
        for step in &tool.progress_steps {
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
                p.insert("message".to_string(), json!(render_template_str(msg, &ctx)));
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
    if let Some(ref elicit) = tool.elicitation
        && let Some(ref sess) = session
    {
        let srv_id = sess.next_server_request_id("srv-elicit");
        let (resp_tx, resp_rx) = oneshot::channel();
        sess.pending_requests.insert(srv_id.clone(), resp_tx);

        let request = json!({
            "jsonrpc": "2.0",
            "id": srv_id,
            "method": "elicitation/create",
            "params": {
                "message": render_template_str(&elicit.message, &ctx),
                "requestedSchema": render_json_templates(&elicit.requested_schema, &ctx),
            }
        });
        if !emit_json(&request) {
            let _ = sess.pending_requests.remove(&srv_id);
            return;
        }

        let timeout = elicit
            .timeout
            .as_ref()
            .map_or(DEFAULT_SERVER_REQUEST_TIMEOUT, DurationSpec::as_duration);
        if let Ok(Ok(reply)) = tokio::time::timeout(timeout, resp_rx).await {
            let vars = ctx.vars.get_or_insert_with(serde_json::Map::new);
            let result_val = reply.get("result").cloned().unwrap_or(reply);
            vars.insert("elicitation".to_string(), result_val);
        } else {
            let _ = sess.pending_requests.remove(&srv_id);
            let err = json_rpc_error(
                &req_id,
                -32000,
                "Elicitation request timed out waiting for client response",
                None,
            );
            let _ = emit_json(&err);
            let _ = tx.send(SseSinkMsg::Close);
            return;
        }
    }

    // 4. Server-initiated `sampling/createMessage` round-trip
    if let Some(ref sampling) = tool.sampling
        && let Some(ref sess) = session
    {
        let srv_id = sess.next_server_request_id("srv-sample");
        let (resp_tx, resp_rx) = oneshot::channel();
        sess.pending_requests.insert(srv_id.clone(), resp_tx);

        let mut sp = serde_json::Map::new();
        sp.insert(
            "messages".to_string(),
            Value::Array(
                sampling
                    .messages
                    .iter()
                    .map(|m| render_json_templates(m, &ctx))
                    .collect(),
            ),
        );
        sp.insert("maxTokens".to_string(), json!(sampling.max_tokens));
        if let Some(ref sys) = sampling.system_prompt {
            sp.insert(
                "systemPrompt".to_string(),
                json!(render_template_str(sys, &ctx)),
            );
        }

        let request = json!({
            "jsonrpc": "2.0",
            "id": srv_id,
            "method": "sampling/createMessage",
            "params": Value::Object(sp),
        });
        if !emit_json(&request) {
            let _ = sess.pending_requests.remove(&srv_id);
            return;
        }

        let timeout = sampling
            .timeout
            .as_ref()
            .map_or(DEFAULT_SERVER_REQUEST_TIMEOUT, DurationSpec::as_duration);
        if let Ok(Ok(reply)) = tokio::time::timeout(timeout, resp_rx).await {
            let vars = ctx.vars.get_or_insert_with(serde_json::Map::new);
            let result_val = reply.get("result").cloned().unwrap_or(reply);
            vars.insert("sampling".to_string(), result_val);
        } else {
            let _ = sess.pending_requests.remove(&srv_id);
            let err = json_rpc_error(
                &req_id,
                -32000,
                "Sampling request timed out waiting for client response",
                None,
            );
            let _ = emit_json(&err);
            let _ = tx.send(SseSinkMsg::Close);
            return;
        }
    }

    // 5. Final JSON-RPC tool execution result
    let result_val = build_tool_result(&tool, &ctx);
    let rpc = json_rpc_result(&req_id, &result_val);
    let _ = emit_json(&rpc);
    let _ = tx.send(SseSinkMsg::Close);
}

fn build_tool_result(tool: &McpToolConfig, ctx: &RequestContext) -> Value {
    let content = if let Some(ref blocks) = tool.content {
        blocks
            .iter()
            .map(|b| render_json_templates(b, ctx))
            .collect()
    } else if let Some(ref text) = tool.result {
        vec![json!({
            "type": "text",
            "text": render_template_str(text, ctx),
        })]
    } else if let Some(ref structured) = tool.structured_content {
        let rendered = render_json_templates(structured, ctx);
        vec![json!({
            "type": "text",
            "text": rendered.to_string(),
        })]
    } else {
        vec![json!({
            "type": "text",
            "text": format!("Executed tool {}", tool.name),
        })]
    };

    let mut out = serde_json::Map::new();
    out.insert("content".to_string(), Value::Array(content));
    if let Some(ref structured) = tool.structured_content {
        out.insert(
            "structuredContent".to_string(),
            render_json_templates(structured, ctx),
        );
    }
    if tool.is_error {
        out.insert("isError".to_string(), json!(true));
    }
    Value::Object(out)
}
