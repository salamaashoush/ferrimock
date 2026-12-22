//! Live GraphQL subscription transports for `serve: graphql` backends:
//!
//! - **WebSocket (`graphql-transport-ws`)**: `connection_init` -> `connection_ack`,
//!   `ping` -> `pong`, `subscribe { id, payload }` -> stream of `next` frames +
//!   `complete`, and `complete { id }` cancellation.
//! - **Server-Sent Events (`graphql-sse`)**: distinct-connections mode when
//!   `Accept: text/event-stream`, emitting `event: next\ndata: <ExecutionResult>\n\n`
//!   and `event: complete\ndata: \n\n`.

use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use rustc_hash::FxHashMap;
use serde_json::Value as JsonValue;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use crate::core::world::viewer::Credential;
use crate::graphql::apq::ApqStore;
use crate::spec::bind::graphql::{GraphQLBackend, request_from_json, resolve_apq_json};
use crate::streaming::{KillSignal, StreamingConnections};
use crate::types::MockDefinition;

/// Subprotocol identifier defined by the `graphql-ws` (`graphql-transport-ws`) specification.
pub const GRAPHQL_TRANSPORT_WS_PROTOCOL: &str = "graphql-transport-ws";

/// Whether `Sec-WebSocket-Protocol` advertises `graphql-transport-ws`.
#[must_use]
pub fn requests_graphql_ws_subprotocol(headers: &http::HeaderMap) -> bool {
    headers
        .get_all(http::header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|proto| {
            proto
                .trim()
                .eq_ignore_ascii_case(GRAPHQL_TRANSPORT_WS_PROTOCOL)
        })
}

/// Whether `Accept` requests `text/event-stream` (`graphql-sse`).
#[must_use]
pub fn accepts_event_stream(headers: &http::HeaderMap) -> bool {
    headers
        .get_all(http::header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|part| {
            part.split(';')
                .next()
                .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/event-stream"))
        })
}

/// Upgrade an HTTP WebSocket handshake into a live `graphql-transport-ws` session
/// backed by `backend`.
pub fn ws_upgrade_response(
    upgrade: WebSocketUpgrade,
    backend: Arc<GraphQLBackend>,
    apq: Arc<ApqStore>,
    mock_id: &str,
    headers: &http::HeaderMap,
    tracker: &Arc<StreamingConnections>,
) -> Response {
    let header_map: FxHashMap<String, String> = headers
        .iter()
        .filter_map(|(k, v)| v.to_str().ok().map(|s| (k.to_string(), s.to_string())))
        .collect();
    let credential = Credential::read(&header_map);

    let (guard, kill) = tracker.register(mock_id);
    let mock_id_owned = mock_id.to_string();

    let upgrade = if requests_graphql_ws_subprotocol(headers) {
        upgrade.protocols([GRAPHQL_TRANSPORT_WS_PROTOCOL])
    } else {
        upgrade
    };

    let mut response = upgrade.on_upgrade(move |socket| async move {
        let _guard = guard;
        run_ws_session(socket, backend, apq, credential, kill).await;
    });

    if let Ok(value) = http::HeaderValue::from_str(&mock_id_owned) {
        response.headers_mut().insert("x-mock-id", value);
    }
    response
}

enum OutboundEvent {
    Text(String),
    Finished(String),
}

fn close_frame(code: u16, reason: &'static str) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }))
}

fn credential_from_init_payload(payload: Option<&JsonValue>, fallback: &Credential) -> Credential {
    let Some(obj) = payload.and_then(JsonValue::as_object) else {
        return fallback.clone();
    };
    let mut headers = FxHashMap::default();
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            headers.insert(k.to_ascii_lowercase(), s.to_string());
        }
    }
    let from_payload = Credential::read(&headers);
    if from_payload == Credential::Absent {
        fallback.clone()
    } else {
        from_payload
    }
}

async fn run_ws_session(
    mut socket: WebSocket,
    backend: Arc<GraphQLBackend>,
    apq: Arc<ApqStore>,
    mut credential: Credential,
    mut kill: KillSignal,
) {
    let mut initialized = false;
    let mut active: FxHashMap<String, AbortHandle> = FxHashMap::default();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<OutboundEvent>();

    loop {
        tokio::select! {
            _ = &mut kill => {
                let _ = socket.send(close_frame(1001, "Mock removed")).await;
                break;
            }
            outbound = out_rx.recv() => {
                match outbound {
                    Some(OutboundEvent::Text(text)) => {
                        if socket.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                    Some(OutboundEvent::Finished(id)) => {
                        active.remove(&id);
                    }
                    None => break,
                }
            }
            inbound = socket.recv() => {
                let Some(Ok(message)) = inbound else {
                    break;
                };
                match message {
                    Message::Close(_) => break,
                    Message::Ping(payload) => {
                        let _ = socket.send(Message::Pong(payload)).await;
                    }
                    Message::Pong(_) | Message::Binary(_) => {}
                    Message::Text(text) => {
                        let Ok(frame) = serde_json::from_str::<JsonValue>(text.as_str()) else {
                            let _ = socket.send(close_frame(4400, "Invalid JSON")).await;
                            break;
                        };
                        let Some(msg_type) = frame.get("type").and_then(JsonValue::as_str) else {
                            let _ = socket.send(close_frame(4400, "Missing message type")).await;
                            break;
                        };

                        match msg_type {
                            "connection_init" => {
                                if initialized {
                                    let _ = socket
                                        .send(close_frame(4429, "Too many initialisation requests"))
                                        .await;
                                    break;
                                }
                                initialized = true;
                                credential = credential_from_init_payload(
                                    frame.get("payload"),
                                    &credential,
                                );
                                let ack = serde_json::json!({ "type": "connection_ack" }).to_string();
                                if socket.send(Message::Text(ack.into())).await.is_err() {
                                    break;
                                }
                            }
                            "ping" => {
                                let pong = match frame.get("payload") {
                                    Some(payload) => serde_json::json!({
                                        "type": "pong",
                                        "payload": payload,
                                    }),
                                    None => serde_json::json!({ "type": "pong" }),
                                };
                                if socket.send(Message::Text(pong.to_string().into())).await.is_err() {
                                    break;
                                }
                            }
                            "pong" => {}
                            "subscribe" => {
                                if !initialized {
                                    let _ = socket.send(close_frame(4401, "Unauthorized")).await;
                                    break;
                                }
                                let Some(id) = frame.get("id").and_then(JsonValue::as_str).map(ToString::to_string) else {
                                    let _ = socket.send(close_frame(4400, "Missing subscription id")).await;
                                    break;
                                };
                                if active.contains_key(&id) {
                                    let _ = socket
                                        .send(close_frame(4409, "Subscriber already exists"))
                                        .await;
                                    break;
                                }
                                let Some(payload) = frame.get("payload") else {
                                    let _ = socket.send(close_frame(4400, "Missing subscribe payload")).await;
                                    break;
                                };

                                let resolved = match resolve_apq_json(payload, &apq) {
                                    Ok(val) => val,
                                    Err(apq_err) => {
                                        let err_msg = serde_json::json!({
                                            "id": id,
                                            "type": "error",
                                            "payload": [apq_err.to_error_object()],
                                        });
                                        let _ = socket.send(Message::Text(err_msg.to_string().into())).await;
                                        continue;
                                    }
                                };

                                let request = match request_from_json(&resolved) {
                                    Ok(req) => req.data(credential.clone()),
                                    Err(error) => {
                                        let err_msg = serde_json::json!({
                                            "id": id,
                                            "type": "error",
                                            "payload": [{ "message": error.to_string() }],
                                        });
                                        let _ = socket.send(Message::Text(err_msg.to_string().into())).await;
                                        continue;
                                    }
                                };

                                let task_backend = Arc::clone(&backend);
                                let task_tx = out_tx.clone();
                                let task_id = id.clone();
                                let handle = tokio::spawn(async move {
                                    let mut stream = task_backend.execute_stream(request);
                                    while let Some(response) = stream.next().await {
                                        if let Ok(payload_json) = serde_json::to_value(&response) {
                                            let next_msg = serde_json::json!({
                                                "id": task_id,
                                                "type": "next",
                                                "payload": payload_json,
                                            });
                                            if task_tx
                                                .send(OutboundEvent::Text(next_msg.to_string()))
                                                .is_err()
                                            {
                                                return;
                                            }
                                        }
                                    }
                                    let complete_msg = serde_json::json!({
                                        "id": task_id,
                                        "type": "complete",
                                    });
                                    let _ = task_tx.send(OutboundEvent::Text(complete_msg.to_string()));
                                    let _ = task_tx.send(OutboundEvent::Finished(task_id));
                                });
                                active.insert(id, handle.abort_handle());
                            }
                            "complete" => {
                                if let Some(id) = frame.get("id").and_then(JsonValue::as_str)
                                    && let Some(abort_handle) = active.remove(id)
                                {
                                    abort_handle.abort();
                                }
                            }
                            _ => {
                                let _ = socket.send(close_frame(4400, "Unknown message type")).await;
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    for (_, handle) in active {
        handle.abort();
    }
}

/// Stream a GraphQL execution / subscription over Server-Sent Events
/// (`graphql-sse` distinct-connections protocol).
pub fn sse_response(
    backend: Arc<GraphQLBackend>,
    request: async_graphql::Request,
    mock: &MockDefinition,
    tracker: &Arc<StreamingConnections>,
) -> Response {
    let (guard, kill) = tracker.register(mock.id.as_str());
    let (tx, rx) = mpsc::channel::<Event>(32);

    tokio::spawn(async move {
        let mut stream = backend.execute_stream(request);
        loop {
            tokio::select! {
                () = tx.closed() => break,
                next_item = stream.next() => {
                    if let Some(response) = next_item {
                        if let Ok(json) = serde_json::to_string(&response) {
                            let event = Event::default().event("next").data(json);
                            if tx.send(event).await.is_err() {
                                return;
                            }
                        }
                    } else {
                        let complete = Event::default().event("complete").data("");
                        let _ = tx.send(complete).await;
                        break;
                    }
                }
            }
        }
    });

    let event_stream = futures_util::stream::unfold((rx, guard), |(mut rx, guard)| async move {
        rx.recv()
            .await
            .map(|event| (Ok::<Event, Infallible>(event), (rx, guard)))
    })
    .take_until(kill);

    let mut response = Sse::new(event_stream).into_response();
    for (key, value) in &mock.response.headers {
        if key.eq_ignore_ascii_case("content-type") {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            http::header::HeaderName::try_from(key.as_str()),
            http::HeaderValue::from_str(value),
        ) {
            response.headers_mut().insert(name, val);
        }
    }
    if let Ok(value) = http::HeaderValue::from_str(mock.id.as_str()) {
        response.headers_mut().insert("x-mock-id", value);
    }
    response
}
