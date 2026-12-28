//! Comprehensive real TCP/TLS integration tests for:
//! - Proxy streaming unification (`sse:`, `ai:`, `mcp:`, `ws:`)
//! - `SseTeeBody` live SSE recording (YAML reload replay, HAR `_sseEvents`, early disconnect)
//! - Forward HTTP/HTTPS `CONNECT` MITM vs selective blind TCP tunneling
//! - VCR modes (`replay-strict`, `record-new` with hot-cache, `record-all`)

#![cfg(all(feature = "proxy", feature = "server"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

#[path = "proxy/upstream.rs"]
mod upstream;

use bytes::Bytes;
use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::proxy::{
    ForwardProxyConfig, MitmPolicy, ProxyConfig, ProxyHandle, RouteConfig, VcrMode,
};
use ferrimock::recorder::RecordingFormat;
use ferrimock::services::serve::{self, ServeInput};
use ferrimock::streaming::SseFrameParser;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{Full, StreamBody, combinators::BoxBody};
use hyper::body::{Frame, Incoming};
use hyper::{Request, Response, StatusCode};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

type TestBody = BoxBody<Bytes, Infallible>;

fn plain_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .build()
        .unwrap()
}

async fn registry_from_yaml(yaml: &str) -> MockRegistry {
    let registry = MockRegistry::new();
    registry.load_yaml_str(yaml).await.unwrap();
    registry
}

async fn start_reverse_proxy(
    upstream_url: &str,
    matcher: Option<MockMatcher>,
    vcr: VcrMode,
) -> ProxyHandle {
    let config = ProxyConfig {
        listen: ([127, 0, 0, 1], 0).into(),
        routes: vec![RouteConfig::parse(&format!("/={upstream_url}")).unwrap()],
        vcr,
        ..ProxyConfig::default()
    };
    ferrimock::proxy::start(config, matcher).await.unwrap()
}

/// Start a dedicated local HTTP upstream emitting 4 structured SSE events
/// (`event`, `id`, `data`) with small inter-event delays.
async fn start_sse4_upstream() -> (
    SocketAddr,
    Arc<AtomicUsize>,
    tokio::sync::oneshot::Sender<()>,
) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let hits_clone = Arc::clone(&hits);
    tokio::spawn(async move {
        loop {
            let stream = tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => stream,
                    Err(_) => continue,
                },
                _ = &mut shutdown_rx => break,
            };
            let hits_inner = Arc::clone(&hits_clone);
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |_req: Request<Incoming>| {
                    hits_inner.fetch_add(1, Ordering::SeqCst);
                    async move {
                        let (tx, rx) = mpsc::channel::<Result<Frame<Bytes>, Infallible>>(8);
                        tokio::spawn(async move {
                            let events = [
                                ("start", "evt-1", r#"{"step":1,"msg":"alpha"}"#),
                                ("delta", "evt-2", r#"{"step":2,"msg":"beta"}"#),
                                ("delta", "evt-3", r#"{"step":3,"msg":"gamma"}"#),
                                ("done", "evt-4", r#"{"step":4,"msg":"omega"}"#),
                            ];
                            for (ev, id, data) in events {
                                let payload = format!("event: {ev}\nid: {id}\ndata: {data}\n\n");
                                if tx
                                    .send(Ok(Frame::data(Bytes::from(payload))))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                        });
                        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                            rx.recv().await.map(|frame| (frame, rx))
                        });
                        let resp = Response::builder()
                            .status(StatusCode::OK)
                            .header(http::header::CONTENT_TYPE, "text/event-stream")
                            .header(http::header::CACHE_CONTROL, "no-cache")
                            .header("x-upstream-sse", "live")
                            .body(BoxBody::new(StreamBody::new(stream)))
                            .unwrap();
                        Ok::<Response<TestBody>, Infallible>(resp)
                    }
                });
                let _ = hyper_util::server::conn::auto::Builder::new(
                    hyper_util::rt::TokioExecutor::new(),
                )
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                .await;
            });
        }
    });

    (addr, hits, shutdown_tx)
}

/// Start a real local HTTPS server with its own independent self-signed cert
/// for `127.0.0.1` (completely unrelated to `MitmCa`).
async fn start_local_https_upstream() -> (
    SocketAddr,
    String,
    Arc<AtomicUsize>,
    tokio::sync::oneshot::Sender<()>,
) {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let certified =
        rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string(), "localhost".to_string()])
            .unwrap();
    let cert_pem = certified.cert.pem();
    let cert_der = certified.cert.der().clone();
    let key_der =
        rustls::pki_types::PrivateKeyDer::try_from(certified.signing_key.serialize_der()).unwrap();

    let provider = rustls::crypto::CryptoProvider::get_default().map_or_else(
        || Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
        Arc::clone,
    );
    let mut server_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .unwrap();
    server_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let hits_clone = Arc::clone(&hits);
    tokio::spawn(async move {
        loop {
            let stream = tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => stream,
                    Err(_) => continue,
                },
                _ = &mut shutdown_rx => break,
            };
            let acceptor = acceptor.clone();
            let hits_inner = Arc::clone(&hits_clone);
            tokio::spawn(async move {
                let Ok(tls_stream) = acceptor.accept(stream).await else {
                    return;
                };
                let service = hyper::service::service_fn(move |req: Request<Incoming>| {
                    let count = hits_inner.fetch_add(1, Ordering::SeqCst) + 1;
                    let path = req.uri().path().to_string();
                    async move {
                        let body = serde_json::json!({
                            "origin": "real-https-upstream",
                            "path": path,
                            "hit": count,
                        })
                        .to_string();
                        let resp = Response::builder()
                            .status(StatusCode::OK)
                            .header(http::header::CONTENT_TYPE, "application/json")
                            .body(BoxBody::new(Full::new(Bytes::from(body))))
                            .unwrap();
                        Ok::<Response<TestBody>, Infallible>(resp)
                    }
                });
                let _ = hyper_util::server::conn::auto::Builder::new(
                    hyper_util::rt::TokioExecutor::new(),
                )
                .serve_connection(hyper_util::rt::TokioIo::new(tls_stream), service)
                .await;
            });
        }
    });

    (addr, cert_pem, hits, shutdown_tx)
}

// =========================================================================
// 1. Reverse proxy streaming mocks (sse:, ai:, mcp:, ws:) + upstream fallback
// =========================================================================

#[tokio::test]
async fn reverse_proxy_serves_sse_ai_mcp_and_ws_mocks_while_forwarding_unmatched() {
    let upstream = upstream::start().await;
    let registry = registry_from_yaml(
        r#"
mocks:
  - id: mock-sse
    match: GET /mock/events
    response:
      sse:
        close_after: true
        events:
          - event: tick
            id: "1"
            data: first
          - event: tick
            id: "2"
            data: second

  - id: mock-openai
    match: POST /v1/chat/completions
    response:
      ai:
        protocol: openai_chat
        model: gpt-4o-mini
        stream: auto
        tokens: ["Hello", " from", " proxy"]

  - id: mock-mcp
    serve: mcp
    at: /mcp
    mcp:
      server_name: proxy-mcp
      tools:
        - name: greet
          description: Say hello
          text: "hi from mcp"

  - id: mock-ws
    match: GET /mock/ws
    response:
      ws:
        on_connect:
          - send: welcome-from-mock
        on_message:
          - match:
              exact: ping
            actions:
              - send: pong-from-mock
"#,
    )
    .await;

    let proxy = start_reverse_proxy(
        &upstream.url(),
        Some(MockMatcher::new(registry)),
        VcrMode::Passthrough,
    )
    .await;
    let client = plain_client();

    // 1) Declarative SSE mock served directly by proxy
    let sse_resp = client
        .get(format!("{}/mock/events", proxy.url()))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), 200);
    assert_eq!(sse_resp.headers().get("x-mock-id").unwrap(), "mock-sse");
    assert!(
        sse_resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let sse_text = sse_resp.text().await.unwrap();
    let mut parser = SseFrameParser::default();
    let frames = parser.push(&sse_text);
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].event.as_deref(), Some("tick"));
    assert_eq!(frames[0].id.as_deref(), Some("1"));
    assert_eq!(frames[0].data, "first");
    assert_eq!(frames[1].data, "second");

    // 2) Declarative AI mock (streaming SSE mode) served live by proxy
    let ai_resp = client
        .post(format!("{}/v1/chat/completions", proxy.url()))
        .json(&serde_json::json!({
            "model": "gpt-4o-mini",
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ai_resp.status(), 200);
    assert_eq!(ai_resp.headers().get("x-mock-id").unwrap(), "mock-openai");
    assert!(
        ai_resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let ai_body = ai_resp.text().await.unwrap();
    assert!(ai_body.contains("Hello"), "missing first token: {ai_body}");
    assert!(ai_body.contains("proxy"), "missing last token: {ai_body}");
    assert!(ai_body.contains("[DONE]"), "missing [DONE]: {ai_body}");

    // 3) Declarative MCP mock served live by proxy
    let mcp_resp = client
        .post(format!("{}/mcp", proxy.url()))
        .header("accept", "application/json, text/event-stream")
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1.0"}
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(mcp_resp.status(), 200);
    assert!(
        mcp_resp.headers().get("mcp-session-id").is_some(),
        "MCP initialize must issue Mcp-Session-Id"
    );
    let mcp_json: serde_json::Value = mcp_resp.json().await.unwrap();
    assert_eq!(mcp_json["result"]["serverInfo"]["name"], "proxy-mcp");

    // 4) Declarative WS mock served directly by proxy
    let (mut ws_mock, ws_resp) =
        tokio_tungstenite::connect_async(format!("ws://{}/mock/ws", proxy.local_addr()))
            .await
            .unwrap();
    assert_eq!(ws_resp.status(), 101);
    assert_eq!(ws_resp.headers().get("x-mock-id").unwrap(), "mock-ws");
    let welcome = ws_mock.next().await.unwrap().unwrap();
    assert_eq!(welcome.to_text().unwrap(), "welcome-from-mock");
    ws_mock
        .send(tokio_tungstenite::tungstenite::Message::text("ping"))
        .await
        .unwrap();
    let pong = ws_mock.next().await.unwrap().unwrap();
    assert_eq!(pong.to_text().unwrap(), "pong-from-mock");
    let _ = ws_mock.close(None).await;

    // None of the 4 mocked streaming protocols should have touched upstream!
    assert_eq!(
        upstream.hit_count(),
        0,
        "mocked SSE/AI/MCP/WS requests must never touch upstream"
    );

    // 5) Unmatched HTTP request still forwards to upstream
    let fwd: serde_json::Value = client
        .get(format!("{}/unmatched/http", proxy.url()))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fwd["path"], "/unmatched/http");
    assert_eq!(upstream.hit_count(), 1);

    // 6) Unmatched WS request still relays to upstream WebSocket server
    let (mut ws_up, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/ws", proxy.local_addr()))
            .await
            .unwrap();
    ws_up
        .send(tokio_tungstenite::tungstenite::Message::text("hello"))
        .await
        .unwrap();
    let echoed = ws_up.next().await.unwrap().unwrap();
    assert_eq!(echoed.to_text().unwrap(), "echo:hello");
    let _ = ws_up.close(None).await;
    assert_eq!(upstream.hit_count(), 2);
}

// =========================================================================
// 2. SSE Stream Recording (SseTeeBody) -> YAML Reload Replay & HAR _sseEvents
// =========================================================================

#[tokio::test]
async fn proxy_records_four_sse_events_to_yaml_and_replays_intact_on_fresh_mock_server() {
    let (sse_addr, sse_hits, _shutdown) = start_sse4_upstream().await;
    let proxy =
        start_reverse_proxy(&format!("http://{sse_addr}"), None, VcrMode::Passthrough).await;

    let record_dir = tempfile::tempdir().unwrap();
    proxy
        .state()
        .start_recording(
            record_dir.path(),
            Some("sse-capture".into()),
            RecordingFormat::Yaml,
        )
        .await
        .unwrap();

    // Stream 4 events through the proxy and verify zero-buffering live delivery.
    let started = Instant::now();
    let resp = plain_client()
        .get(format!("{}/stream/4", proxy.url()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-upstream-sse"], "live");

    let mut body_stream = resp.bytes_stream();
    let first_chunk = body_stream.next().await.unwrap().unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(60),
        "first SSE frame must arrive immediately without waiting for stream EOF"
    );
    let mut full_raw = Vec::from(first_chunk);
    while let Some(chunk) = body_stream.next().await {
        full_raw.extend_from_slice(&chunk.unwrap());
    }
    let raw_str = String::from_utf8(full_raw).unwrap();
    assert!(raw_str.contains("evt-1") && raw_str.contains("evt-4"));
    assert_eq!(sse_hits.load(Ordering::SeqCst), 1);

    // Wait briefly for the spawned recorder write, then finalize YAML file.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let yaml_path = proxy.state().stop_recording().await.unwrap().unwrap();
    let yaml_content = std::fs::read_to_string(&yaml_path).unwrap();
    assert!(
        yaml_content.contains("sse:"),
        "recorded YAML should emit native `sse:` block:\n{yaml_content}"
    );
    assert!(
        yaml_content.contains("events:"),
        "recorded YAML should emit `events:` list:\n{yaml_content}"
    );

    // Reload generated YAML into a completely fresh standalone MockServer!
    let mut server = serve::start(ServeInput {
        port: 0,
        host: "127.0.0.1".into(),
        mock_file: Some(yaml_path.to_string_lossy().into_owned()),
        ..ServeInput::default()
    })
    .await
    .unwrap();

    let replayed_resp = plain_client()
        .get(format!("{}/stream/4", server.url))
        .send()
        .await
        .unwrap();
    assert_eq!(replayed_resp.status(), 200);
    assert!(
        replayed_resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    assert_eq!(replayed_resp.headers()["x-upstream-sse"], "live");

    let replayed_text = replayed_resp.text().await.unwrap();
    let mut parser = SseFrameParser::default();
    let replayed = parser.push(&replayed_text);
    assert_eq!(replayed.len(), 4, "all 4 SSE events must replay intact");

    let expected = [
        ("start", "evt-1", r#"{"step":1,"msg":"alpha"}"#),
        ("delta", "evt-2", r#"{"step":2,"msg":"beta"}"#),
        ("delta", "evt-3", r#"{"step":3,"msg":"gamma"}"#),
        ("done", "evt-4", r#"{"step":4,"msg":"omega"}"#),
    ];
    for (i, (ev, id, data)) in expected.iter().enumerate() {
        assert_eq!(replayed[i].event.as_deref(), Some(*ev), "event[{i}]");
        assert_eq!(replayed[i].id.as_deref(), Some(*id), "id[{i}]");
        assert_eq!(replayed[i].data, *data, "data[{i}]");
    }

    server.stop();
}

#[tokio::test]
async fn proxy_records_sse_to_har_with_raw_text_and_sse_events() {
    let (sse_addr, _hits, _shutdown) = start_sse4_upstream().await;
    let proxy =
        start_reverse_proxy(&format!("http://{sse_addr}"), None, VcrMode::Passthrough).await;

    let record_dir = tempfile::tempdir().unwrap();
    proxy
        .state()
        .start_recording(
            record_dir.path(),
            Some("sse-har".into()),
            RecordingFormat::Har,
        )
        .await
        .unwrap();

    let body = plain_client()
        .get(format!("{}/stream/har", proxy.url()))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("evt-4"));

    tokio::time::sleep(Duration::from_millis(150)).await;
    let har_path = proxy.state().stop_recording().await.unwrap().unwrap();
    let har_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&har_path).unwrap()).unwrap();

    let entry = &har_json["log"]["entries"][0];
    assert_eq!(
        entry["response"]["content"]["mimeType"],
        "text/event-stream"
    );
    let raw_text = entry["response"]["content"]["text"].as_str().unwrap();
    assert!(raw_text.contains("event: start"));
    assert!(raw_text.contains("id: evt-4"));

    let sse_events = entry["_sseEvents"].as_array().unwrap();
    assert_eq!(sse_events.len(), 4);
    assert_eq!(sse_events[0]["event"], "start");
    assert_eq!(sse_events[0]["id"], "evt-1");
    assert_eq!(sse_events[3]["event"], "done");
    assert_eq!(sse_events[3]["id"], "evt-4");
}

#[tokio::test]
async fn proxy_sse_recording_commits_on_early_client_disconnect() {
    let (sse_addr, _hits, _shutdown) = start_sse4_upstream().await;
    let proxy =
        start_reverse_proxy(&format!("http://{sse_addr}"), None, VcrMode::Passthrough).await;

    let record_dir = tempfile::tempdir().unwrap();
    proxy
        .state()
        .start_recording(
            record_dir.path(),
            Some("sse-early".into()),
            RecordingFormat::Yaml,
        )
        .await
        .unwrap();

    // Read only the first SSE event, then drop the response stream mid-flight.
    let mut stream = plain_client()
        .get(format!("{}/stream/early", proxy.url()))
        .send()
        .await
        .unwrap()
        .bytes_stream();
    let first = stream.next().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&first).contains("evt-1"));
    drop(stream);

    tokio::time::sleep(Duration::from_millis(200)).await;
    let yaml_path = proxy.state().stop_recording().await.unwrap().unwrap();
    let yaml_content = std::fs::read_to_string(&yaml_path).unwrap();
    assert!(
        yaml_content.contains("sse:") && yaml_content.contains("evt-1"),
        "early client disconnect after >=1 event must still commit captured SSE event:\n{yaml_content}"
    );
}

#[tokio::test]
async fn forward_mitm_persisted_ca_dir_reuses_root_cert_across_restarts() {
    let ca_dir = tempfile::tempdir().unwrap();

    // 1st proxy run initializes persistent ca-cert.pem + ca-key.pem.
    let proxy1 = ferrimock::proxy::start(
        ProxyConfig {
            listen: ([127, 0, 0, 1], 0).into(),
            forward: ForwardProxyConfig {
                enabled: true,
                mitm: MitmPolicy::Selective,
                ca_dir: Some(ca_dir.path().to_path_buf()),
                bypass_hosts: Vec::new(),
            },
            ..ProxyConfig::default()
        },
        None,
    )
    .await
    .unwrap();
    let first_pem = proxy1.mitm_ca().unwrap().ca_cert_pem().to_string();
    proxy1.wait().await;

    // 2nd proxy run reloads the SAME CA from disk and serves a mocked HTTPS host.
    let registry = registry_from_yaml(
        r"
mocks:
  - id: persisted-ca-mock
    match:
      method: GET
      host: persisted.nonexistent.invalid
      url: /check
    response:
      json: { persisted: true }
",
    )
    .await;
    let proxy2 = ferrimock::proxy::start(
        ProxyConfig {
            listen: ([127, 0, 0, 1], 0).into(),
            forward: ForwardProxyConfig {
                enabled: true,
                mitm: MitmPolicy::Selective,
                ca_dir: Some(ca_dir.path().to_path_buf()),
                bypass_hosts: Vec::new(),
            },
            ..ProxyConfig::default()
        },
        Some(MockMatcher::new(registry)),
    )
    .await
    .unwrap();
    assert_eq!(proxy2.mitm_ca().unwrap().ca_cert_pem(), first_pem);

    // Client trusts ONLY the PEM captured from run #1!
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(proxy2.url()).unwrap())
        .add_root_certificate(reqwest::Certificate::from_pem(first_pem.as_bytes()).unwrap())
        .build()
        .unwrap();

    let body: serde_json::Value = client
        .get("https://persisted.nonexistent.invalid/check")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["persisted"], true);
    proxy2.wait().await;
}

// =========================================================================
// 3. Forward HTTPS CONNECT MITM & Selective Blind TCP Tunnel
// =========================================================================

#[tokio::test]
async fn forward_https_connect_mitm_serves_nonexistent_domain_including_streaming_sse() {
    let registry = registry_from_yaml(
        r#"
mocks:
  - id: fake-models
    match:
      method: GET
      host: api.nonexistent.invalid
      url: /v1/models
    response:
      json:
        object: list
        data:
          - id: gpt-ferrimock

  - id: fake-openai-stream
    match:
      method: POST
      host: api.nonexistent.invalid
      url: /v1/chat/completions
    response:
      ai:
        protocol: openai_chat
        model: gpt-ferrimock
        stream: auto
        tokens: ["MITM", " streaming", " works!"]
"#,
    )
    .await;

    let config = ProxyConfig {
        listen: ([127, 0, 0, 1], 0).into(),
        forward: ForwardProxyConfig {
            enabled: true,
            mitm: MitmPolicy::Selective,
            ca_dir: None,
            bypass_hosts: Vec::new(),
        },
        ..ProxyConfig::default()
    };
    let proxy = ferrimock::proxy::start(config, Some(MockMatcher::new(registry)))
        .await
        .unwrap();

    let ca = proxy
        .mitm_ca()
        .expect("forward proxy with Selective MITM must initialize MitmCa");
    let ca_cert = reqwest::Certificate::from_pem(ca.ca_cert_pem().as_bytes()).unwrap();

    // Strict TLS client trusting ONLY the proxy's ephemeral MitmCa (no danger_accept_invalid_certs!).
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(proxy.url()).unwrap())
        .add_root_certificate(ca_cert)
        .build()
        .unwrap();

    // 1) JSON mock on a completely nonexistent DNS domain over real HTTPS CONNECT MITM
    let models_resp = client
        .get("https://api.nonexistent.invalid/v1/models")
        .send()
        .await
        .unwrap();
    assert_eq!(models_resp.status(), 200);
    assert_eq!(
        models_resp.headers().get("x-mock-id").unwrap(),
        "fake-models"
    );
    let models_json: serde_json::Value = models_resp.json().await.unwrap();
    assert_eq!(models_json["data"][0]["id"], "gpt-ferrimock");

    // 2) Streaming SSE AI mock on the same nonexistent domain over HTTPS CONNECT MITM
    let chat_resp = client
        .post("https://api.nonexistent.invalid/v1/chat/completions")
        .json(&serde_json::json!({
            "model": "gpt-ferrimock",
            "stream": true,
            "messages": [{"role": "user", "content": "test"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(chat_resp.status(), 200);
    assert_eq!(
        chat_resp.headers().get("x-mock-id").unwrap(),
        "fake-openai-stream"
    );
    assert!(
        chat_resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let chat_stream = chat_resp.text().await.unwrap();
    assert!(
        chat_stream.contains("MITM"),
        "missing token 1: {chat_stream}"
    );
    assert!(
        chat_stream.contains("streaming"),
        "missing token 2: {chat_stream}"
    );
    assert!(
        chat_stream.contains("works!"),
        "missing token 3: {chat_stream}"
    );
    assert!(
        chat_stream.contains("[DONE]"),
        "missing [DONE]: {chat_stream}"
    );
}

#[tokio::test]
async fn forward_selective_mitm_blind_tunnels_unmocked_https_server_without_decrypting() {
    let (https_addr, upstream_cert_pem, https_hits, _shutdown) = start_local_https_upstream().await;

    // Load a mock ONLY for `api.nonexistent.invalid` — NOT for `127.0.0.1`.
    let registry = registry_from_yaml(
        r"
mocks:
  - id: only-fake-domain
    match:
      method: GET
      host: api.nonexistent.invalid
      url: /v1/ping
    response:
      json: { pong: true }
",
    )
    .await;

    let config = ProxyConfig {
        listen: ([127, 0, 0, 1], 0).into(),
        forward: ForwardProxyConfig {
            enabled: true,
            mitm: MitmPolicy::Selective,
            ca_dir: None,
            bypass_hosts: Vec::new(),
        },
        ..ProxyConfig::default()
    };
    let proxy = ferrimock::proxy::start(config, Some(MockMatcher::new(registry)))
        .await
        .unwrap();

    // Trust ONLY the real local HTTPS server's certificate — explicitly do NOT trust MitmCa!
    // If the proxy mistakenly MITM'd 127.0.0.1, TLS certificate verification MUST fail.
    let upstream_cert = reqwest::Certificate::from_pem(upstream_cert_pem.as_bytes()).unwrap();
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(proxy.url()).unwrap())
        .add_root_certificate(upstream_cert)
        .tls_certs_only([reqwest::Certificate::from_pem(upstream_cert_pem.as_bytes()).unwrap()])
        .build()
        .unwrap();

    let resp = client
        .get(format!("https://{https_addr}/direct"))
        .send()
        .await
        .expect("Selective MITM must blind-tunnel unmocked HTTPS server with its real cert");
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["origin"], "real-https-upstream");
    assert_eq!(body["path"], "/direct");
    assert_eq!(https_hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn forward_plain_http_absolute_form_serves_mocks_and_forwards_misses() {
    let upstream = upstream::start().await;
    let registry = registry_from_yaml(
        r"
mocks:
  - id: mocked-http-host
    match:
      method: GET
      host: mocked.invalid
      url: /hello
    response:
      json: { from: forward-http-mock }
",
    )
    .await;

    let config = ProxyConfig {
        listen: ([127, 0, 0, 1], 0).into(),
        forward: ForwardProxyConfig {
            enabled: true,
            mitm: MitmPolicy::Selective,
            ca_dir: None,
            bypass_hosts: Vec::new(),
        },
        ..ProxyConfig::default()
    };
    let proxy = ferrimock::proxy::start(config, Some(MockMatcher::new(registry)))
        .await
        .unwrap();

    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(proxy.url()).unwrap())
        .build()
        .unwrap();

    // Mocked plain HTTP host
    let mocked: serde_json::Value = client
        .get("http://mocked.invalid/hello")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mocked["from"], "forward-http-mock");
    assert_eq!(upstream.hit_count(), 0);

    // Unmocked plain HTTP host -> absolute-form forwarded directly to upstream
    let forwarded: serde_json::Value = client
        .get(format!("{}/via-forward?k=v", upstream.url()))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(forwarded["path"], "/via-forward");
    assert_eq!(forwarded["query"], "k=v");
    assert_eq!(upstream.hit_count(), 1);
}

// =========================================================================
// 4. VCR Modes (ReplayStrict, RecordNew, RecordAll)
// =========================================================================

#[tokio::test]
async fn vcr_replay_strict_never_contacts_upstream_and_returns_501_with_diagnostics() {
    let upstream = upstream::start().await;
    let registry = registry_from_yaml(
        r"
mocks:
  - id: known-users
    match: GET /api/users
    response:
      json: { users: [alice] }
",
    )
    .await;

    let proxy = start_reverse_proxy(
        &upstream.url(),
        Some(MockMatcher::new(registry)),
        VcrMode::ReplayStrict,
    )
    .await;
    let client = plain_client();

    // Matching mock replays normally
    let hit = client
        .get(format!("{}/api/users", proxy.url()))
        .send()
        .await
        .unwrap();
    assert_eq!(hit.status(), 200);
    assert_eq!(hit.headers().get("x-mock-id").unwrap(), "known-users");

    // Unmatched request NEVER contacts upstream; returns 501 + X-Ferrimock-Vcr: miss + explain JSON
    let miss = client
        .get(format!("{}/api/orders", proxy.url()))
        .send()
        .await
        .unwrap();
    assert_eq!(miss.status(), 501);
    assert_eq!(
        miss.headers().get("x-ferrimock-vcr").unwrap(),
        "miss",
        "ReplayStrict miss must carry X-Ferrimock-Vcr: miss"
    );
    let diag: serde_json::Value = miss.json().await.unwrap();
    assert_eq!(diag["vcrMode"], "replay-strict");
    assert_eq!(diag["path"], "/api/orders");
    assert!(
        diag["explanation"].as_str().is_some_and(|s| !s.is_empty()),
        "expected matcher.explain summary in diagnostics: {diag}"
    );
    assert!(
        diag["nearMisses"].is_array(),
        "expected nearMisses array in diagnostics: {diag}"
    );
    assert_eq!(
        upstream.hit_count(),
        0,
        "ReplayStrict must NEVER contact upstream"
    );
}

#[tokio::test]
async fn vcr_record_new_hits_upstream_once_hot_caches_and_replays_second_request_locally() {
    let upstream = upstream::start().await;
    let registry = MockRegistry::new();
    let proxy = start_reverse_proxy(
        &upstream.url(),
        Some(MockMatcher::new(registry)),
        VcrMode::RecordNew,
    )
    .await;

    let cassette_dir = tempfile::tempdir().unwrap();
    proxy
        .state()
        .start_recording(
            cassette_dir.path(),
            Some("vcr-new".into()),
            RecordingFormat::Yaml,
        )
        .await
        .unwrap();

    let client = plain_client();

    // 1st request: cache miss -> hits upstream ONCE, records, and hot-inserts into MockRegistry
    let first = client
        .get(format!("{}/api/items?page=1", proxy.url()))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200);
    let first_body: serde_json::Value = first.json().await.unwrap();
    assert_eq!(first_body["path"], "/api/items");
    assert_eq!(first_body["query"], "page=1");
    assert_eq!(upstream.hit_count(), 1);

    // 2nd identical request IMMEDIATELY: served from hot-cached mock -> upstream hit count STILL 1!
    let second = client
        .get(format!("{}/api/items?page=1", proxy.url()))
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), 200);
    let mock_id = second
        .headers()
        .get("x-mock-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        mock_id.starts_with("vcr-recorded-"),
        "2nd request should be served from hot-cached VCR mock, got x-mock-id={mock_id:?}"
    );
    let second_body: serde_json::Value = second.json().await.unwrap();
    assert_eq!(second_body, first_body);
    assert_eq!(
        upstream.hit_count(),
        1,
        "2nd identical request in RecordNew must NOT hit upstream again"
    );

    tokio::time::sleep(Duration::from_millis(150)).await;
    let cassette_path = proxy.state().stop_recording().await.unwrap().unwrap();
    let saved = std::fs::read_to_string(&cassette_path).unwrap();
    assert!(
        saved.contains("/api/items?page=1"),
        "cassette should contain the recorded interaction:\n{saved}"
    );
}

#[tokio::test]
async fn vcr_record_all_bypasses_existing_mocks_and_records_every_interaction() {
    let upstream = upstream::start().await;
    let registry = registry_from_yaml(
        r"
mocks:
  - id: stale-mock
    match: GET /echo
    response:
      json: { stale: true }
",
    )
    .await;

    let proxy = start_reverse_proxy(
        &upstream.url(),
        Some(MockMatcher::new(registry)),
        VcrMode::RecordAll,
    )
    .await;

    let cassette_dir = tempfile::tempdir().unwrap();
    proxy
        .state()
        .start_recording(
            cassette_dir.path(),
            Some("vcr-all".into()),
            RecordingFormat::Json,
        )
        .await
        .unwrap();

    let client = plain_client();
    for _ in 0..2 {
        let resp = client
            .get(format!("{}/echo", proxy.url()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert!(
            resp.headers().get("x-mock-id").is_none(),
            "RecordAll must bypass loaded mocks"
        );
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["path"], "/echo");
    }

    assert_eq!(
        upstream.hit_count(),
        2,
        "RecordAll must forward every request upstream"
    );

    tokio::time::sleep(Duration::from_millis(150)).await;
    let cassette_path = proxy.state().stop_recording().await.unwrap().unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cassette_path).unwrap()).unwrap();
    assert_eq!(json["mocks"].as_array().unwrap().len(), 2);
}
