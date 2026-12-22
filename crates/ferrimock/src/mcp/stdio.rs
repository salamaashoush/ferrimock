//! MCP `stdio` transport adapter (newline-delimited JSON-RPC 2.0 over stdin/stdout).
//!
//! Runs every incoming JSON-RPC request through the exact same [`MockMatcher`]
//! and registry-scoped [`crate::mcp::McpSessionStore`] as Streamable HTTP:
//! - `serve: mcp` mounts (`initialize`, `tools/list`, `resources/list`, `prompts/list`,
//!   per-capability mocks, strict `inputSchema` validation) work identically over stdio.
//! - Higher-priority `match.mcp` overrides (`times: 1`, `arguments`, `when:`/`states:`,
//!   progress, logs, `elicitation/create`, `sampling/createMessage`) compose identically.
//! - Incoming client JSON-RPC responses (no `method`, has `id` + `result`/`error`) are
//!   routed straight into `session.pending_requests` so bidirectional server-initiated
//!   `elicitation/create` and `sampling/createMessage` round-trips work over stdio too.
//! - Zero logs are ever written to the output stream; only newline-delimited JSON-RPC
//!   messages are emitted to `writer`.

use std::sync::Arc;

use http::{HeaderMap, HeaderName, HeaderValue, Method};
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex;

use crate::engine::{MockMatcher, ResponseGeneratorExt};
use crate::mcp::modern::{META_PROTOCOL_VERSION, STDIO_HEADER};
use crate::mcp::protocol::{
    ERR_INTERNAL, ERR_METHOD_NOT_FOUND, ERR_PARSE, JsonRpcEnvelope, id_to_key, json_rpc_error,
};
use crate::mcp::session::McpSession;
use crate::mcp::{DEFAULT_PROTOCOL_VERSION, MODERN_PROTOCOL_VERSION};
use crate::types::{
    DynamicStreamOutcome, MockRequest, RequestContext, SseSinkMsg, StreamingResponse,
};

/// Options controlling how [`serve_stdio`] maps NDJSON stdio traffic onto the
/// [`MockMatcher`] registry.
#[derive(Debug, Clone)]
pub struct StdioServeOptions {
    /// Virtual endpoint path matched against registered MCP mocks (default `"/mcp"`).
    pub endpoint_path: String,
    /// Optional virtual `Host` header for host-scoped MCP mocks.
    pub host: Option<String>,
    /// Preferred virtual session identifier. If already present in the registry's
    /// session store it is reused; otherwise a new virtual session is created.
    pub session_id: String,
}

impl Default for StdioServeOptions {
    fn default() -> Self {
        Self {
            endpoint_path: "/mcp".to_string(),
            host: None,
            session_id: String::new(),
        }
    }
}

/// Serve MCP JSON-RPC 2.0 over newline-delimited JSON (`reader` -> `writer`)
/// backed by `matcher`.
///
/// Generic over `R` and `W` so integration tests can drive full bidirectional
/// sessions in-memory via `tokio::io::duplex` while `ferrimock serve --stdio`
/// passes `tokio::io::BufReader::new(tokio::io::stdin())` and `tokio::io::stdout()`.
pub async fn serve_stdio<R, W>(
    matcher: MockMatcher,
    reader: R,
    writer: W,
    opts: StdioServeOptions,
) -> crate::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let sessions = matcher.registry().mcp_sessions();
    let initial_session = if !opts.session_id.is_empty()
        && let Some(existing) =
            sessions.get_session(opts.host.as_deref(), &opts.endpoint_path, &opts.session_id)
    {
        existing
    } else {
        sessions.create_session(
            opts.host.as_deref(),
            &opts.endpoint_path,
            DEFAULT_PROTOCOL_VERSION.to_string(),
        )
    };

    let active_session = Arc::new(RwLock::new(Arc::clone(&initial_session)));
    let writer = Arc::new(Mutex::new(writer));

    let mut lines = reader.lines();
    let mut tasks = tokio::task::JoinSet::new();
    // Subscriptions stay open until they are cancelled or stdin closes.
    let mut listening: FxHashMap<String, tokio::task::AbortHandle> = FxHashMap::default();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let payload: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err =
                    json_rpc_error(&Value::Null, ERR_PARSE, format!("Parse error: {e}"), None);
                write_json_line(&writer, &err).await?;
                continue;
            }
        };

        let envelope = match JsonRpcEnvelope::parse(&payload) {
            Ok(env) => env,
            Err((id, code, msg)) => {
                let err = json_rpc_error(&id, code, msg, None);
                write_json_line(&writer, &err).await?;
                continue;
            }
        };

        match envelope {
            JsonRpcEnvelope::Response { id, .. } => {
                // Route incoming client JSON-RPC responses directly into
                // `session.pending_requests` so server-initiated `elicitation/create`
                // and `sampling/createMessage` complete over stdio.
                let key = id_to_key(&id);
                let current = Arc::clone(&active_session.read());
                if let Some((_, waiter)) = current.pending_requests.remove(&key) {
                    let _ = waiter.send(payload);
                } else if initial_session.id != current.id
                    && let Some((_, waiter)) = initial_session.pending_requests.remove(&key)
                {
                    let _ = waiter.send(payload);
                }
            }
            JsonRpcEnvelope::Notification { method, params } => {
                if method == "notifications/cancelled"
                    && let Some(stream) = params
                        .get("requestId")
                        .and_then(|id| listening.remove(&id_to_key(id)))
                {
                    stream.abort();
                }
                // Execute notification inline (updates match counts / state, emits nothing).
                let _ = dispatch_stdio_request(
                    &matcher,
                    &active_session,
                    &writer,
                    &opts,
                    None,
                    trimmed.as_bytes(),
                    false,
                )
                .await;
            }
            JsonRpcEnvelope::Request { id, method, .. } => {
                if method == "initialize" {
                    // Run handshake inline so the negotiated session is active
                    // before any pipelined subsequent line is dispatched.
                    dispatch_stdio_request(
                        &matcher,
                        &active_session,
                        &writer,
                        &opts,
                        Some((id, method)),
                        trimmed.as_bytes(),
                        true,
                    )
                    .await?;
                } else {
                    // Spawn concurrent task so the read loop stays free to
                    // consume client JSON-RPC replies to elicitation/sampling.
                    let matcher_c = matcher.clone();
                    let active_c = Arc::clone(&active_session);
                    let writer_c = Arc::clone(&writer);
                    let opts_c = opts.clone();
                    let raw_bytes = trimmed.as_bytes().to_vec();
                    let subscribes = (method == "subscriptions/listen").then(|| id_to_key(&id));
                    let task = tasks.spawn(async move {
                        if let Err(e) = dispatch_stdio_request(
                            &matcher_c,
                            &active_c,
                            &writer_c,
                            &opts_c,
                            Some((id, method)),
                            &raw_bytes,
                            true,
                        )
                        .await
                        {
                            tracing::warn!("stdio MCP request task failed: {e}");
                        }
                    });
                    if let Some(id) = subscribes {
                        listening.insert(id, task);
                    }
                }
            }
        }
    }

    for stream in listening.into_values() {
        stream.abort();
    }

    // Stdin reached EOF: no further client responses can arrive, so release any
    // pending elicitation/sampling waiters instead of waiting out their timeout.
    release_pending_requests(&active_session.read());
    if initial_session.id != active_session.read().id {
        release_pending_requests(&initial_session);
    }

    while let Some(joined) = tasks.join_next().await {
        if let Err(e) = joined
            && !e.is_cancelled()
        {
            tracing::warn!("stdio MCP task join error: {e}");
        }
    }

    // Clean up virtual sessions from the registry store.
    let current_id = active_session.read().id.clone();
    if let Some(sess) = matcher.registry().mcp_sessions().remove_session(
        opts.host.as_deref(),
        &opts.endpoint_path,
        &current_id,
    ) {
        sess.close();
    }
    if initial_session.id != current_id
        && let Some(sess) = matcher.registry().mcp_sessions().remove_session(
            opts.host.as_deref(),
            &opts.endpoint_path,
            &initial_session.id,
        )
    {
        sess.close();
    }

    let mut w = writer.lock().await;
    w.flush().await?;
    Ok(())
}

fn release_pending_requests(session: &McpSession) {
    let keys: Vec<String> = session
        .pending_requests
        .iter()
        .map(|entry| entry.key().clone())
        .collect();
    for key in keys {
        let _ = session.pending_requests.remove(&key);
    }
}

/// Whether a message speaks the revision without sessions.
fn is_stateless(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body).is_ok_and(|payload| {
        payload
            .get("params")
            .and_then(|p| p.get("_meta"))
            .and_then(|m| m.get(META_PROTOCOL_VERSION))
            .and_then(Value::as_str)
            == Some(MODERN_PROTOCOL_VERSION)
    })
}

fn build_stdio_headers(
    opts: &StdioServeOptions,
    session: &McpSession,
    stateless: bool,
) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static(STDIO_HEADER),
        HeaderValue::from_static("1"),
    );
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        http::header::ACCEPT,
        HeaderValue::from_static("application/json, text/event-stream"),
    );
    let version = if stateless {
        MODERN_PROTOCOL_VERSION.to_string()
    } else {
        if let Ok(val) = HeaderValue::from_str(&session.id) {
            headers.insert(HeaderName::from_static("mcp-session-id"), val);
        }
        session.protocol_version.read().clone()
    };
    if let Ok(val) = HeaderValue::from_str(&version) {
        headers.insert(HeaderName::from_static("mcp-protocol-version"), val);
    }
    if let Some(ref host) = opts.host
        && let Ok(val) = HeaderValue::from_str(host)
    {
        headers.insert(http::header::HOST, val);
    }
    headers
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_stdio_request<W: AsyncWrite + Unpin>(
    matcher: &MockMatcher,
    active_session: &Arc<RwLock<Arc<McpSession>>>,
    writer: &Arc<Mutex<W>>,
    opts: &StdioServeOptions,
    request_meta: Option<(Value, String)>,
    body_bytes: &[u8],
    emit_response: bool,
) -> crate::Result<()> {
    let session_snapshot = Arc::clone(&active_session.read());
    let headers = build_stdio_headers(opts, &session_snapshot, is_stateless(body_bytes));
    let req = MockRequest::new(
        &Method::POST,
        &opts.endpoint_path,
        None,
        &headers,
        Some(body_bytes),
    );

    let mut exclude: Vec<String> = Vec::new();
    let is_initialize = request_meta
        .as_ref()
        .is_some_and(|(_, m)| m == "initialize");

    loop {
        let Some(mock_match) = matcher.find_match_request(&req, &exclude) else {
            if emit_response && let Some((ref req_id, ref method)) = request_meta {
                let err = json_rpc_error(
                    req_id,
                    ERR_METHOD_NOT_FOUND,
                    format!(
                        "No MCP mock matched method '{method}' on {}",
                        opts.endpoint_path
                    ),
                    None,
                );
                write_json_line(writer, &err).await?;
            }
            return Ok(());
        };

        let mock_def = &mock_match.mock;

        if let Some(delay) = mock_def.response.delay
            && !delay.is_zero()
        {
            tokio::time::sleep(delay).await;
        }
        if let Some(decision) = matcher.registry().evaluate_chaos_for_mock(mock_def) {
            let sleep = decision.pre_header_sleep();
            if !sleep.is_zero() {
                tokio::time::sleep(sleep).await;
            }
        }

        if let Some(StreamingResponse::DynamicStream(handler)) = &mock_def.streaming {
            let mut ctx = RequestContext::from_request(
                "POST",
                &opts.endpoint_path,
                None,
                &headers,
                Some(body_bytes),
            );
            ctx.captures = mock_match.captures;
            ctx.vars.clone_from(&mock_def.vars);

            match handler(ctx).await {
                Ok(DynamicStreamOutcome::Buffered(resp)) => {
                    if resp.is_fallthrough() {
                        if mock_def.effective_times().is_some() {
                            matcher.refund_use(mock_def.id.as_str());
                        }
                        exclude.push(mock_def.id.to_string());
                        continue;
                    }
                    if resp.is_passthrough() {
                        if emit_response && let Some((ref req_id, ref method)) = request_meta {
                            let err = json_rpc_error(
                                req_id,
                                ERR_METHOD_NOT_FOUND,
                                format!("Mock requested passthrough for '{method}' over stdio"),
                                None,
                            );
                            write_json_line(writer, &err).await?;
                        }
                        return Ok(());
                    }

                    if is_initialize
                        && let Some(new_sid) = resp.headers.as_ref().and_then(|hdrs| {
                            hdrs.iter()
                                .find(|(k, _)| k.eq_ignore_ascii_case("mcp-session-id"))
                                .map(|(_, v)| v.clone())
                        })
                        && let Some(new_sess) = matcher.registry().mcp_sessions().get_session(
                            opts.host.as_deref(),
                            &opts.endpoint_path,
                            &new_sid,
                        )
                    {
                        *active_session.write() = new_sess;
                    }

                    if emit_response && !resp.body.is_empty() {
                        write_raw_json_line(writer, &resp.body).await?;
                    }
                    return Ok(());
                }
                Ok(DynamicStreamOutcome::Sse { mut rx, .. }) => {
                    while let Some(msg) = rx.recv().await {
                        match msg {
                            SseSinkMsg::Message(sse) => {
                                let trimmed = sse.data.trim();
                                if !trimmed.is_empty() {
                                    write_raw_json_line(writer, trimmed.as_bytes()).await?;
                                }
                            }
                            SseSinkMsg::Close | SseSinkMsg::Error => break,
                        }
                    }
                    return Ok(());
                }
                Err(e) => {
                    if emit_response && let Some((ref req_id, _)) = request_meta {
                        let err = json_rpc_error(
                            req_id,
                            ERR_INTERNAL,
                            format!("MCP stdio handler error: {e}"),
                            None,
                        );
                        write_json_line(writer, &err).await?;
                    }
                    return Ok(());
                }
            }
        }

        // Fallback for non-streaming mocks matched directly on the endpoint
        let dyn_resp = mock_def
            .response
            .generate_dynamic_with_runtime(
                "POST",
                &opts.endpoint_path,
                None,
                &headers,
                Some(body_bytes),
                mock_match.captures,
                mock_def.vars.as_ref(),
                Some(matcher.registry().template_runtime()),
            )
            .await?;

        if dyn_resp.is_fallthrough() {
            if mock_def.effective_times().is_some() {
                matcher.refund_use(mock_def.id.as_str());
            }
            exclude.push(mock_def.id.to_string());
            continue;
        }
        if emit_response && !dyn_resp.body.is_empty() {
            write_raw_json_line(writer, &dyn_resp.body).await?;
        }
        return Ok(());
    }
}

async fn write_json_line<W: AsyncWrite + Unpin>(
    writer: &Arc<Mutex<W>>,
    value: &Value,
) -> crate::Result<()> {
    let mut line = serde_json::to_string(value)
        .map_err(|e| crate::mp_err!("Failed to serialize MCP JSON-RPC line: {e}"))?;
    line.push('\n');
    let mut w = writer.lock().await;
    w.write_all(line.as_bytes()).await?;
    w.flush().await?;
    Ok(())
}

async fn write_raw_json_line<W: AsyncWrite + Unpin>(
    writer: &Arc<Mutex<W>>,
    raw: &[u8],
) -> crate::Result<()> {
    if let Ok(val) = serde_json::from_slice::<Value>(raw) {
        return write_json_line(writer, &val).await;
    }
    let text = String::from_utf8_lossy(raw);
    let compact = text.replace(['\r', '\n'], " ");
    let mut w = writer.lock().await;
    w.write_all(compact.as_bytes()).await?;
    w.write_all(b"\n").await?;
    w.flush().await?;
    Ok(())
}
