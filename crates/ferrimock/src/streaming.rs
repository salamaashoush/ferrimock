//! Streaming connection runtime shared by every handler lane.
//!
//! [`drive_ws_connection`] is the
//! per-connection host loop behind the QuickJS and NAPI WebSocket
//! handler bridges: it owns the upstream passthrough connection and the
//! MSW forwarding semantics (client frames flow upstream unless a
//! listener prevented them, upstream frames flow to the client unless
//! prevented), so a lane only supplies an event-dispatch callback. The
//! SSE half mirrors it with
//! [`run_sse_upstream`] and
//! [`SseFrameParser`].
//! [`StreamingConnections`]
//! tracks live connections per mock id so registry reload paths can
//! tear them down.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dashmap::DashMap;
use lean_string::LeanString;
use tokio::sync::{mpsc, oneshot};

use crate::FerrimockError;
use crate::types::{RequestContext, SseMessage, WsConnection, WsFrame, WsInbound, WsOutbound};

// ---------------------------------------------------------------------------
// Per-mock connection tracking
// ---------------------------------------------------------------------------

/// Fires when the connection's mock is removed (hot reload, handler
/// reset). Resolving with `Err` means the tracker entry vanished without
/// an explicit close — treat both as a teardown signal.
pub type KillSignal = oneshot::Receiver<()>;

/// Live streaming connections keyed by the mock that spawned them.
///
/// Drivers register on connect and hold the [`ConnectionGuard`] for the
/// connection's lifetime; [`MockRegistry::remove_mock`](crate::engine::MockRegistry::remove_mock)
/// closes every connection of the removed mock so reloaded definitions
/// never serve through stale handler Arcs.
#[derive(Default)]
pub struct StreamingConnections {
    conns: DashMap<u64, (LeanString, oneshot::Sender<()>)>,
    counter: AtomicU64,
}

impl StreamingConnections {
    /// Track a new connection; the guard deregisters on drop, the signal
    /// fires when the mock is torn down.
    pub fn register(self: &Arc<Self>, mock_id: &str) -> (ConnectionGuard, KillSignal) {
        let id = self.counter.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.conns.insert(id, (LeanString::from(mock_id), tx));
        (
            ConnectionGuard {
                tracker: Arc::clone(self),
                id,
            },
            rx,
        )
    }

    /// Close every live connection served by `mock_id`.
    pub fn close_mock(&self, mock_id: &str) {
        let ids: Vec<u64> = self
            .conns
            .iter()
            .filter(|entry| entry.value().0.as_str() == mock_id)
            .map(|entry| *entry.key())
            .collect();
        for id in ids {
            if let Some((_, (_, tx))) = self.conns.remove(&id) {
                let _ = tx.send(());
            }
        }
    }

    /// Close every live connection (registry clear).
    pub fn close_all(&self) {
        let ids: Vec<u64> = self.conns.iter().map(|entry| *entry.key()).collect();
        for id in ids {
            if let Some((_, (_, tx))) = self.conns.remove(&id) {
                let _ = tx.send(());
            }
        }
    }

    /// Number of live tracked connections.
    pub fn len(&self) -> usize {
        self.conns.len()
    }

    pub fn is_empty(&self) -> bool {
        self.conns.is_empty()
    }
}

/// Deregisters its connection from the tracker on drop.
pub struct ConnectionGuard {
    tracker: Arc<StreamingConnections>,
    id: u64,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.tracker.conns.remove(&self.id);
    }
}

// ---------------------------------------------------------------------------
// WebSocket connection driver
// ---------------------------------------------------------------------------

/// Commands a lane's `server` object sends to the connection's host
/// loop (which owns the upstream passthrough connection).
#[derive(Debug)]
pub enum WsUpstreamCmd {
    /// Dial the real server (the link's absolute URL).
    Connect,
    /// Relay a frame to the real server.
    Send(WsFrame),
    /// Close the upstream connection.
    Close,
}

/// Everything a lane needs to build its `client`/`server` objects for a
/// new connection, delivered in [`WsDriverEvent::Connection`].
pub struct WsConnectionSeed {
    /// The handshake request; captures carry URL params.
    pub request: RequestContext,
    /// Subprotocols the client offered in the handshake.
    pub protocols: Vec<String>,
    /// Frames/closes toward the intercepted client.
    pub outbound: mpsc::UnboundedSender<WsOutbound>,
    /// Commands toward the upstream passthrough connection.
    pub upstream: mpsc::UnboundedSender<WsUpstreamCmd>,
    /// Whether [`WsUpstreamCmd::Connect`] can get anywhere.
    pub can_connect: bool,
}

/// One event dispatched to a lane's listeners.
///
/// The dispatch return value reports whether a listener called
/// `preventDefault()` — it gates the driver's forwarding
/// (client→upstream for [`Message`](Self::Message), upstream→client for
/// [`ServerMessage`](Self::ServerMessage), and the client close on
/// [`ServerClose`](Self::ServerClose)).
pub enum WsDriverEvent {
    Connection(Box<WsConnectionSeed>),
    Message(WsFrame),
    Close {
        code: Option<u16>,
        reason: Option<String>,
    },
    ServerOpen,
    ServerMessage(WsFrame),
    ServerError(String),
    ServerClose,
}

/// Lane callback invoked once per connection event, returning whether a
/// listener prevented the default action.
pub type WsDispatchFn = Arc<
    dyn Fn(WsDriverEvent) -> Pin<Box<dyn Future<Output = Result<bool, FerrimockError>> + Send>>
        + Send
        + Sync,
>;

/// Events flowing from the upstream passthrough connection into the
/// per-connection host loop.
#[derive(Debug)]
pub enum WsUpstreamEvent {
    Open,
    Frame(WsFrame),
    Error(String),
    Closed,
}

/// Connects to the real server at a URL, and tells of it through the sender.
/// What it returns takes the commands for it; `None` where it cannot connect,
/// after it has said why.
pub type WsDialFn = Arc<
    dyn Fn(
            String,
            mpsc::UnboundedSender<WsUpstreamEvent>,
        )
            -> Pin<Box<dyn Future<Output = Option<mpsc::UnboundedSender<WsUpstreamCmd>>> + Send>>
        + Send
        + Sync,
>;

/// Subprotocols offered in the handshake's `Sec-WebSocket-Protocol`.
pub fn requested_protocols(request: &RequestContext) -> Vec<String> {
    request
        .headers
        .get("sec-websocket-protocol")
        .map_or_default(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect()
        })
}

#[cfg(feature = "server")]
async fn dial_ws_upstream(
    url: String,
    evt_tx: mpsc::UnboundedSender<WsUpstreamEvent>,
) -> Option<mpsc::UnboundedSender<WsUpstreamCmd>> {
    let Some(mut upstream) = crate::server::ws::Upstream::connect(&url).await else {
        let _ = evt_tx.send(WsUpstreamEvent::Error(format!("connect to {url} failed")));
        return None;
    };
    let _ = evt_tx.send(WsUpstreamEvent::Open);

    // Dedicated pump: owns the upstream halves; commands arrive on the
    // returned sender, frames flow back through evt_tx.
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<WsUpstreamCmd>();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                frame = upstream.recv() => {
                    if let Some(frame) = frame {
                        let _ = evt_tx.send(WsUpstreamEvent::Frame(frame));
                    } else {
                        let _ = evt_tx.send(WsUpstreamEvent::Closed);
                        break;
                    }
                },
                cmd = cmd_rx.recv() => match cmd {
                    Some(WsUpstreamCmd::Send(frame)) => upstream.send(frame).await,
                    Some(WsUpstreamCmd::Close) | None => break,
                    Some(WsUpstreamCmd::Connect) => {}
                },
            }
        }
    });
    Some(cmd_tx)
}

#[cfg(not(feature = "server"))]
#[allow(clippy::unused_async)]
async fn dial_ws_upstream(
    url: String,
    evt_tx: mpsc::UnboundedSender<WsUpstreamEvent>,
) -> Option<mpsc::UnboundedSender<WsUpstreamCmd>> {
    let _ = evt_tx.send(WsUpstreamEvent::Error(format!(
        "ws upstream passthrough to {url} requires the `upstream-relay` feature"
    )));
    None
}

/// Per-connection host loop shared by every WebSocket handler lane.
///
/// Dispatches [`WsDriverEvent::Connection`] first (the lane registers
/// its listeners), then pumps client frames, upstream commands, and
/// upstream events until the client closes or the dispatch callback
/// fails. Events dispatch sequentially — each one is awaited before the
/// next is delivered, so listener ordering matches frame arrival.
pub async fn drive_ws_connection(
    connection: WsConnection,
    upstream_url: Option<String>,
    dispatch: WsDispatchFn,
) -> Result<(), FerrimockError> {
    let WsConnection {
        request,
        outbound,
        mut inbound,
        dial,
        ready,
    } = connection;
    // A host that dials knows the URL the client asked for, where the link was
    // not given as one.
    let upstream_url = upstream_url.or_else(|| dial.is_some().then(|| request.uri.clone()));
    let can_connect = upstream_url.is_some() && (dial.is_some() || cfg!(feature = "server"));

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<WsUpstreamCmd>();
    let (evt_tx, mut evt_rx) = mpsc::unbounded_channel::<WsUpstreamEvent>();

    let protocols = requested_protocols(&request);
    let seed = WsConnectionSeed {
        request,
        protocols,
        outbound: outbound.clone(),
        upstream: cmd_tx.clone(),
        can_connect,
    };
    dispatch(WsDriverEvent::Connection(Box::new(seed))).await?;

    let mut upstream_cmd: Option<mpsc::UnboundedSender<WsUpstreamCmd>> = None;
    let connect = async || {
        let url = upstream_url.clone()?;
        match &dial {
            Some(dial) => dial(url, evt_tx.clone()).await,
            None => dial_ws_upstream(url, evt_tx.clone()).await,
        }
    };
    let mut asked = std::collections::VecDeque::new();
    while let Ok(command) = cmd_rx.try_recv() {
        if matches!(command, WsUpstreamCmd::Connect) && upstream_cmd.is_none() {
            upstream_cmd = connect().await;
        } else {
            asked.push_back(command);
        }
    }
    if let Some(up) = &upstream_cmd {
        for command in asked {
            let _ = up.send(command);
        }
    }
    if let Some(ready) = ready {
        let _ = ready.send(());
    }

    loop {
        tokio::select! {
            message = inbound.recv() => match message {
                Some(WsInbound::Frame(frame)) => {
                    let prevented =
                        dispatch(WsDriverEvent::Message(frame.clone())).await?;
                    if !prevented && let Some(up) = &upstream_cmd {
                        let _ = up.send(WsUpstreamCmd::Send(frame));
                    }
                }
                Some(WsInbound::Closed { code, reason }) => {
                    let _ = dispatch(WsDriverEvent::Close { code, reason }).await;
                    return Ok(());
                }
                None => {
                    let _ = dispatch(WsDriverEvent::Close { code: None, reason: None }).await;
                    return Ok(());
                }
            },
            cmd = cmd_rx.recv() => match cmd {
                Some(WsUpstreamCmd::Connect) => {
                    if upstream_cmd.is_none() {
                        upstream_cmd = connect().await;
                    }
                }
                Some(other) => {
                    if let Some(up) = &upstream_cmd {
                        let _ = up.send(other);
                    }
                }
                None => {}
            },
            event = evt_rx.recv() => match event {
                Some(WsUpstreamEvent::Open) => {
                    dispatch(WsDriverEvent::ServerOpen).await?;
                }
                Some(WsUpstreamEvent::Frame(frame)) => {
                    let prevented =
                        dispatch(WsDriverEvent::ServerMessage(frame.clone())).await?;
                    if !prevented {
                        let _ = outbound.send(WsOutbound::Frame(frame));
                    }
                }
                Some(WsUpstreamEvent::Error(message)) => {
                    tracing::warn!("ws upstream error: {message}");
                    dispatch(WsDriverEvent::ServerError(message)).await?;
                }
                Some(WsUpstreamEvent::Closed) => {
                    upstream_cmd = None;
                    // Forward the real server's close to the client
                    // unless a listener prevented it.
                    let prevented = dispatch(WsDriverEvent::ServerClose).await?;
                    if !prevented {
                        let _ = outbound.send(WsOutbound::Close { code: Some(1000), reason: None });
                        return Ok(());
                    }
                }
                None => {}
            },
        }
    }
}

// ---------------------------------------------------------------------------
// SSE upstream passthrough
// ---------------------------------------------------------------------------

/// Commands a lane's `server` object sends to the SSE host loop.
#[derive(Debug)]
pub enum SseUpstreamCmd {
    Connect,
    Close,
}

/// Events flowing from the upstream SSE connection into the host loop.
#[derive(Debug)]
pub enum SseUpstreamEvent {
    Open,
    Frame(SseMessage),
    /// The stream dropped after opening; the pump redials after the
    /// current retry delay (EventSource semantics). Lanes surface it as
    /// an `error` event; another [`Open`](Self::Open) follows when the
    /// redial succeeds.
    Reconnecting,
    Error(String),
}

/// Incremental SSE frame parser (handles `\n`, `\r\n`, and `\r` line
/// separators). Mirrors the wire shape the drivers emit: `data:` per
/// line, `event`/`id`/`retry` fields, comment lines skipped.
#[derive(Default)]
pub struct SseFrameParser {
    buffer: String,
}

impl SseFrameParser {
    pub fn push(&mut self, chunk: &str) -> Vec<SseMessage> {
        self.buffer.push_str(chunk);
        let normalized = self.buffer.replace("\r\n", "\n").replace('\r', "\n");
        let mut parts: Vec<&str> = normalized.split("\n\n").collect();
        let rest = parts.pop().unwrap_or_default().to_string();
        let frames = parts
            .iter()
            .filter_map(|block| parse_block(block))
            .collect();
        self.buffer = rest;
        frames
    }
}

fn parse_block(block: &str) -> Option<SseMessage> {
    let mut id: Option<String> = None;
    let mut event: Option<String> = None;
    let mut retry: Option<u32> = None;
    let mut data: Vec<&str> = Vec::new();
    let mut saw_field = false;

    for line in block.split('\n') {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "id" => {
                id = Some(value.to_string());
                saw_field = true;
            }
            "event" => {
                event = Some(value.to_string());
                saw_field = true;
            }
            "data" => {
                data.push(value);
                saw_field = true;
            }
            "retry" => {
                retry = value.parse().ok();
                saw_field = true;
            }
            _ => {}
        }
    }

    if !saw_field {
        return None;
    }
    if data.is_empty() && id.is_none() && retry.is_none() {
        return None;
    }
    Some(SseMessage {
        id,
        event,
        data: data.join("\n"),
        retry,
    })
}

#[cfg(feature = "upstream-relay")]
fn sse_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(reqwest::Client::new)
}

/// EventSource default reconnection delay, overridden by `retry:` frames.
#[cfg(feature = "upstream-relay")]
const SSE_DEFAULT_RETRY_MS: u64 = 3000;

/// Wait out the reconnection delay. Returns false when the client sink
/// closed — the pump must stop instead of redialing.
#[cfg(feature = "upstream-relay")]
async fn sse_reconnect_delay(
    evt_tx: &mpsc::UnboundedSender<SseUpstreamEvent>,
    retry_ms: u64,
) -> bool {
    if evt_tx.send(SseUpstreamEvent::Reconnecting).is_err() {
        return false;
    }
    tokio::select! {
        () = crate::task::sleep(std::time::Duration::from_millis(retry_ms)) => true,
        () = evt_tx.closed() => false,
    }
}

/// Dial an upstream SSE endpoint and pump parsed frames into `evt_tx`.
///
/// Mirrors EventSource reconnect semantics (the Node lane's
/// `FerrimockEventSource`): once a connection has opened, a dropped or
/// ended stream redials after the current `retry:` delay (default 3s)
/// with the last seen `id:` sent as `Last-Event-ID`. Terminal
/// conditions: an HTTP error status or a non-`text/event-stream`
/// content type on any attempt, or a dial failure before the first open
/// (so callers can answer 502). Stops as soon as `evt_tx`'s receiver
/// drops, including mid-wait.
#[cfg(feature = "upstream-relay")]
pub async fn run_sse_upstream(
    url: String,
    last_event_id: Option<String>,
    evt_tx: mpsc::UnboundedSender<SseUpstreamEvent>,
) {
    let mut last_id = last_event_id;
    let mut retry_ms = SSE_DEFAULT_RETRY_MS;
    let mut opened = false;

    loop {
        let mut request = sse_client()
            .get(&url)
            .header(http::header::ACCEPT, "text/event-stream");
        if let Some(id) = &last_id {
            request = request.header("last-event-id", id.clone());
        }

        let mut response = match request.send().await {
            Ok(response) => response,
            Err(e) if !opened => {
                let _ = evt_tx.send(SseUpstreamEvent::Error(format!(
                    "sse upstream connect to {url} failed: {e}"
                )));
                return;
            }
            Err(e) => {
                tracing::debug!("sse upstream {url} redial failed: {e}");
                if !sse_reconnect_delay(&evt_tx, retry_ms).await {
                    return;
                }
                continue;
            }
        };

        let content_type = response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !response.status().is_success() || !content_type.contains("text/event-stream") {
            let _ = evt_tx.send(SseUpstreamEvent::Error(format!(
                "sse upstream {url} responded {} ({content_type})",
                response.status()
            )));
            return;
        }

        if evt_tx.send(SseUpstreamEvent::Open).is_err() {
            return;
        }
        opened = true;

        let mut parser = SseFrameParser::default();
        loop {
            let chunk = tokio::select! {
                chunk = response.chunk() => chunk,
                () = evt_tx.closed() => return,
            };
            match chunk {
                Ok(Some(bytes)) => {
                    let text = String::from_utf8_lossy(&bytes);
                    for frame in parser.push(&text) {
                        if let Some(id) = &frame.id {
                            last_id = Some(id.clone());
                        }
                        if let Some(retry) = frame.retry {
                            retry_ms = u64::from(retry);
                        }
                        if evt_tx.send(SseUpstreamEvent::Frame(frame)).is_err() {
                            return;
                        }
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    tracing::debug!("sse upstream {url} read failed: {e}");
                    break;
                }
            }
        }

        if !sse_reconnect_delay(&evt_tx, retry_ms).await {
            return;
        }
    }
}

#[cfg(not(feature = "upstream-relay"))]
#[allow(clippy::unused_async)]
pub async fn run_sse_upstream(
    url: String,
    _last_event_id: Option<String>,
    evt_tx: mpsc::UnboundedSender<SseUpstreamEvent>,
) {
    let _ = evt_tx.send(SseUpstreamEvent::Error(format!(
        "sse upstream passthrough to {url} requires the `upstream-relay` feature"
    )));
}

// ---------------------------------------------------------------------------
// 2026 AI / LLM / MCP SSE Streaming Presets
// ---------------------------------------------------------------------------

/// Declarative SSE script builders for 2026 AI/LLM and MCP streaming protocols.
///
/// Produces standard [`crate::types::SseScript`] instances that plug directly
/// into `MockDefinition.streaming = Some(StreamingResponse::Sse(Arc::new(script)))`,
/// supporting TTFT (time-to-first-token), per-token cadence, and POST request
/// body templating (`{{ body_json.model }}`).
pub mod presets {
    use crate::types::{SseData, SseEvent, SseRepeat, SseScript};
    use std::time::Duration;

    /// Build an OpenAI Chat Completions (`POST /v1/chat/completions`) SSE stream
    /// emitting token chunks (`chat.completion.chunk`) followed by `[DONE]`.
    #[must_use]
    pub fn openai_chat_sse(
        model: &str,
        tokens: &[&str],
        ttft_ms: u64,
        inter_token_ms: u64,
    ) -> SseScript {
        let mut events = Vec::with_capacity(tokens.len() + 2);
        let id = "chatcmpl-ferrimock";

        for (i, token) in tokens.iter().enumerate() {
            let delay = if i == 0 {
                (ttft_ms > 0).then(|| Duration::from_millis(ttft_ms))
            } else {
                (inter_token_ms > 0).then(|| Duration::from_millis(inter_token_ms))
            };
            let delta = if i == 0 {
                serde_json::json!({ "role": "assistant", "content": token })
            } else {
                serde_json::json!({ "content": token })
            };
            let payload = serde_json::json!({
                "id": id,
                "object": "chat.completion.chunk",
                "created": 1_700_000_000,
                "model": model,
                "choices": [{
                    "index": 0,
                    "delta": delta,
                    "finish_reason": serde_json::Value::Null
                }]
            });
            events.push(SseEvent {
                event: None,
                id: None,
                retry: None,
                delay,
                data: SseData::Static(payload.to_string()),
            });
        }

        // Final finish_reason chunk
        let stop_payload = serde_json::json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": 1_700_000_000,
            "model": model,
            "choices": [{
                "index": 0,
                "delta": {},
                "finish_reason": "stop"
            }]
        });
        events.push(SseEvent {
            event: None,
            id: None,
            retry: None,
            delay: (inter_token_ms > 0).then(|| Duration::from_millis(inter_token_ms)),
            data: SseData::Static(stop_payload.to_string()),
        });
        events.push(SseEvent {
            event: None,
            id: None,
            retry: None,
            delay: None,
            data: SseData::Static("[DONE]".to_string()),
        });

        SseScript {
            events,
            repeat: SseRepeat::Count(1),
            close_after: true,
            retry: None,
            keep_alive: None,
            upstream: None,
        }
    }

    /// Build an Anthropic Messages (`POST /v1/messages`) SSE stream.
    ///
    /// Follows the Anthropic event lifecycle: `message_start` ->
    /// `content_block_start` -> `content_block_delta`* -> `content_block_stop`
    /// -> `message_delta` -> `message_stop`.
    #[must_use]
    pub fn anthropic_messages_sse(
        model: &str,
        tokens: &[&str],
        ttft_ms: u64,
        inter_token_ms: u64,
    ) -> SseScript {
        let mut events = Vec::with_capacity(tokens.len() + 5);

        events.push(SseEvent {
            event: Some("message_start".to_string()),
            id: None,
            retry: None,
            delay: (ttft_ms > 0).then(|| Duration::from_millis(ttft_ms)),
            data: SseData::Static(
                serde_json::json!({
                    "type": "message_start",
                    "message": {
                        "id": "msg_ferrimock",
                        "type": "message",
                        "role": "assistant",
                        "model": model,
                        "content": [],
                        "stop_reason": serde_json::Value::Null,
                        "usage": { "input_tokens": 10, "output_tokens": 0 }
                    }
                })
                .to_string(),
            ),
        });

        events.push(SseEvent {
            event: Some("content_block_start".to_string()),
            id: None,
            retry: None,
            delay: None,
            data: SseData::Static(
                serde_json::json!({
                    "type": "content_block_start",
                    "index": 0,
                    "content_block": { "type": "text", "text": "" }
                })
                .to_string(),
            ),
        });

        for token in tokens {
            events.push(SseEvent {
                event: Some("content_block_delta".to_string()),
                id: None,
                retry: None,
                delay: (inter_token_ms > 0).then(|| Duration::from_millis(inter_token_ms)),
                data: SseData::Static(
                    serde_json::json!({
                        "type": "content_block_delta",
                        "index": 0,
                        "delta": { "type": "text_delta", "text": token }
                    })
                    .to_string(),
                ),
            });
        }

        events.push(SseEvent {
            event: Some("content_block_stop".to_string()),
            id: None,
            retry: None,
            delay: None,
            data: SseData::Static(
                serde_json::json!({ "type": "content_block_stop", "index": 0 }).to_string(),
            ),
        });

        events.push(SseEvent {
            event: Some("message_delta".to_string()),
            id: None,
            retry: None,
            delay: None,
            data: SseData::Static(
                serde_json::json!({
                    "type": "message_delta",
                    "delta": { "stop_reason": "end_turn" },
                    "usage": { "output_tokens": tokens.len() }
                })
                .to_string(),
            ),
        });

        events.push(SseEvent {
            event: Some("message_stop".to_string()),
            id: None,
            retry: None,
            delay: None,
            data: SseData::Static(serde_json::json!({ "type": "message_stop" }).to_string()),
        });

        SseScript {
            events,
            repeat: SseRepeat::Count(1),
            close_after: true,
            retry: None,
            keep_alive: None,
            upstream: None,
        }
    }

    /// Build an MCP Streamable HTTP (`POST /mcp`) JSON-RPC 2.0 SSE stream with
    /// optional progress notifications followed by the final `result` message.
    #[must_use]
    pub fn mcp_streamable_sse(
        request_id: &serde_json::Value,
        notifications: &[serde_json::Value],
        result: &serde_json::Value,
        interval_ms: u64,
    ) -> SseScript {
        let mut events = Vec::with_capacity(notifications.len() + 1);
        for (i, notif) in notifications.iter().enumerate() {
            events.push(SseEvent {
                event: Some("message".to_string()),
                id: Some(format!("evt-{i}")),
                retry: None,
                delay: (interval_ms > 0).then(|| Duration::from_millis(interval_ms)),
                data: SseData::Static(notif.to_string()),
            });
        }

        let response = serde_json::json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "result": result,
        });
        events.push(SseEvent {
            event: Some("message".to_string()),
            id: Some(format!("evt-{}", notifications.len())),
            retry: None,
            delay: (interval_ms > 0).then(|| Duration::from_millis(interval_ms)),
            data: SseData::Static(response.to_string()),
        });

        SseScript {
            events,
            repeat: SseRepeat::Count(1),
            close_after: true,
            retry: None,
            keep_alive: None,
            upstream: None,
        }
    }
}
