#![cfg(all(feature = "server", feature = "api"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
//! Wave 4B integration tests:
//! - Race-free wait-free `times: Option<u32>` under 32-way concurrency + `restore_handlers()` + fall-through refund
//! - Deterministic seeded chaos & fault injection (`SplitMix64`, bit-identical replay across fresh servers and `reset_chaos()`)
//! - Real loopback HTTP transport tests via `axum` + `reqwest`:
//!   `tcp_reset`, `truncate_body { reset_after: true }`, `corrupt_body`, `throttle`, `stall`, `sse_abort`,
//!   and live management API routes (`PUT/DELETE /__ferrimock/chaos`, `POST /__ferrimock/chaos/reset`,
//!   `GET/DELETE /__ferrimock/contract/violations`).

use axum::routing::any;
use ferrimock::api::{MockApiConfig, MockApiState, create_mock_router};
use ferrimock::config::MockCollectionConfig;
use ferrimock::engine::{MockMatcher, MockRegistry, SyncMatchResult};
use ferrimock::server::MockState;
use ferrimock::types::{CHAOS_HEADER, DynamicResponse, MockRequest};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct TestServer {
    base_url: String,
    registry: Arc<MockRegistry>,
    matcher: MockMatcher,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl TestServer {
    async fn start_yaml(yaml: &str) -> Self {
        let registry = Arc::new(MockRegistry::isolated());
        if !yaml.trim().is_empty() {
            registry
                .load_yaml_str(yaml)
                .await
                .expect("load YAML collection");
        }
        Self::start_with_registry(registry).await
    }

    async fn start_with_registry(registry: Arc<MockRegistry>) -> Self {
        let matcher = MockMatcher::new((*registry).clone());
        let mock_state = MockState {
            mock_registry: Arc::clone(&registry),
            mock_matcher: Arc::new(matcher.clone()),
            mock_recorder: Arc::new(tokio::sync::RwLock::new(None)),
        };
        let api_state = MockApiState {
            mock: mock_state,
            config: Arc::new(MockApiConfig {
                collections_dir: None,
                recordings_dir: None,
                recording_enabled: false,
            }),
        };

        let fallback_matcher = matcher.clone();
        let app = create_mock_router().with_state(api_state).fallback(any(
            move |req: axum::extract::Request| {
                let m = fallback_matcher.clone();
                async move { ferrimock::services::serve::handle_request(&m, req).await }
            },
        ));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local_addr");
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await;
        });

        Self {
            base_url: format!("http://{addr}"),
            registry,
            matcher,
            shutdown_tx: Some(shutdown_tx),
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .no_proxy()
        .build()
        .expect("build reqwest client")
}

// ============================================================================
// 1. Wait-Free `times: Option<u32>` — Validation, Concurrency, Restore, Refund
// ============================================================================

#[tokio::test]
async fn times_config_validation_and_once_lowering() {
    // times: 0 must fail validation
    let zero_yaml = r#"
mocks:
  - id: zero
    match: { method: GET, url: /zero }
    times: 0
    response: { status: 200, body: "ok" }
"#;
    let err = MockCollectionConfig::from_yaml(zero_yaml)
        .unwrap()
        .into_mock_definitions()
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("times"),
        "expected times validation error, got: {err}"
    );

    // once: true + times: 3 must fail validation
    let conflict_yaml = r#"
mocks:
  - id: conflict
    match: { method: GET, url: /conflict }
    once: true
    times: 3
    response: { status: 200, body: "ok" }
"#;
    let err = MockCollectionConfig::from_yaml(conflict_yaml)
        .unwrap()
        .into_mock_definitions()
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("once") && err.to_string().contains("times"),
        "expected once/times conflict error, got: {err}"
    );

    // once: true lowers to times: Some(1) and keeps once == true
    // times: 1 sets once == true; times: 3 sets once == false
    let valid_yaml = r#"
mocks:
  - id: m-once
    match: { method: GET, url: /a }
    once: true
    response: { status: 200, body: "a" }
  - id: m-one
    match: { method: GET, url: /b }
    times: 1
    response: { status: 200, body: "b" }
  - id: m-three
    match: { method: GET, url: /c }
    times: 3
    response: { status: 200, body: "c" }
"#;
    let defs = MockCollectionConfig::from_yaml(valid_yaml)
        .unwrap()
        .into_mock_definitions()
        .await
        .unwrap();
    assert_eq!(defs[0].times, Some(1));
    assert!(defs[0].once);
    assert_eq!(defs[1].times, Some(1));
    assert!(defs[1].once);
    assert_eq!(defs[2].times, Some(3));
    assert!(!defs[2].once);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn times_wait_free_concurrency_32_tasks_exact_5_hits_and_restore() {
    let yaml = r#"
mocks:
  - id: limited-5
    priority: 200
    times: 5
    match: { method: GET, url: /api/limited }
    response:
      status: 200
      body: "limited"
  - id: fallback
    priority: 50
    match: { method: GET, url: /api/limited }
    response:
      status: 200
      body: "fallback"
"#;

    let server = TestServer::start_yaml(yaml).await;
    let client = http_client();

    // Fire 32 concurrent requests simultaneously using a Barrier so every task races.
    let barrier = Arc::new(tokio::sync::Barrier::new(32));
    let mut handles = Vec::with_capacity(32);
    for _ in 0..32 {
        let c = client.clone();
        let url = format!("{}/api/limited", server.base_url);
        let b = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            b.wait().await;
            let resp = c.get(&url).send().await.expect("GET /api/limited");
            let mock_id = resp
                .headers()
                .get("x-mock-id")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let body = resp.text().await.expect("body");
            (mock_id, body)
        }));
    }

    let mut limited_hits = 0usize;
    let mut fallback_hits = 0usize;
    for h in handles {
        let (mock_id, body) = h.await.expect("join task");
        if mock_id == "limited-5" {
            assert_eq!(body, "limited");
            limited_hits += 1;
        } else {
            assert_eq!(mock_id, "fallback");
            assert_eq!(body, "fallback");
            fallback_hits += 1;
        }
    }

    assert_eq!(
        limited_hits, 5,
        "EXACTLY 5 concurrent requests must hit limited-5"
    );
    assert_eq!(
        fallback_hits, 27,
        "Remaining 27 requests must fall through to fallback"
    );
    assert_eq!(server.registry.match_count("limited-5"), 5);
    assert_eq!(server.registry.remaining_uses("limited-5"), Some(0));
    assert!(
        !server.registry.get_mock("limited-5").unwrap().enabled,
        "exhausted mock must be disabled"
    );

    // Restore handlers and verify all 5 uses are restored!
    server.registry.restore_handlers();
    assert_eq!(server.registry.remaining_uses("limited-5"), Some(5));
    assert!(server.registry.get_mock("limited-5").unwrap().enabled);

    let mut second_round_limited = 0usize;
    let mut second_round_fallback = 0usize;
    for _ in 0..8 {
        let body = client
            .get(format!("{}/api/limited", server.base_url))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        if body == "limited" {
            second_round_limited += 1;
        } else {
            second_round_fallback += 1;
        }
    }
    assert_eq!(second_round_limited, 5);
    assert_eq!(second_round_fallback, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn times_fallthrough_refund_restores_use_and_reenables() {
    let registry = Arc::new(MockRegistry::isolated());
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_clone = Arc::clone(&calls);

    let mut limited = ferrimock::handler::http::get("/api/refund", move |_ctx| {
        let n = calls_clone.fetch_add(1, Ordering::SeqCst);
        async move {
            // First call falls through (should refund use!); second call answers!
            if n == 0 {
                Ok(DynamicResponse::fallthrough())
            } else {
                Ok(DynamicResponse::body_only(bytes::Bytes::from_static(
                    b"answered-by-limited",
                )))
            }
        }
    });
    limited.id = "limited-refund".into();
    limited.priority = 200;
    limited.times = Some(1);
    limited.once = true;

    let mut fallback = ferrimock::handler::http::get("/api/refund", |_ctx| async {
        Ok(DynamicResponse::body_only(bytes::Bytes::from_static(
            b"fallback",
        )))
    });
    fallback.id = "fallback-refund".into();
    fallback.priority = 50;

    registry.add_mock(limited);
    registry.add_mock(fallback);

    let server = TestServer::start_with_registry(Arc::clone(&registry)).await;
    let client = http_client();

    // Hit 1: limited falls through -> refunded! Fallback answers.
    let r1 = client
        .get(format!("{}/api/refund", server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(r1, "fallback");
    assert_eq!(registry.remaining_uses("limited-refund"), Some(1));
    assert!(registry.get_mock("limited-refund").unwrap().enabled);

    // Hit 2: limited still has its refunded use -> answers and now exhausts!
    let r2 = client
        .get(format!("{}/api/refund", server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(r2, "answered-by-limited");
    assert_eq!(registry.remaining_uses("limited-refund"), Some(0));

    // Hit 3: limited is now exhausted -> fallback answers!
    let r3 = client
        .get(format!("{}/api/refund", server.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(r3, "fallback");
}

// ============================================================================
// 2. Deterministic Seeded Chaos — 60-Request Bit-Identical Sequence Replay
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum ObservedOutcome {
    TransportError,
    Response {
        status: u16,
        chaos_header: Option<String>,
        body: Vec<u8>,
    },
}

async fn run_60_requests(base_url: &str) -> Vec<ObservedOutcome> {
    let client = http_client();
    let url = format!("{base_url}/api/chaos-mix");
    let mut out = Vec::with_capacity(60);
    for _ in 0..60 {
        match client.get(&url).send().await {
            Err(_) => out.push(ObservedOutcome::TransportError),
            Ok(resp) => {
                let status = resp.status().as_u16();
                let chaos_header = resp
                    .headers()
                    .get(CHAOS_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                match resp.bytes().await {
                    Ok(bytes) => out.push(ObservedOutcome::Response {
                        status,
                        chaos_header,
                        body: bytes.to_vec(),
                    }),
                    Err(_) => out.push(ObservedOutcome::TransportError),
                }
            }
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chaos_determinism_60_requests_bit_identical_across_servers_and_reset() {
    let yaml = r#"
chaos:
  seed: 42
  faults:
    - type: status
      rate: 0.22
      codes: [500, 502, 503]
      headers:
        x-injected: "yes"
      body: '{"error":"chaos_status"}'
    - type: tcp_reset
      rate: 0.20
    - type: truncate_body
      rate: 0.22
      after_bytes: 10
      reset_after: false
    - type: corrupt_body
      rate: 0.22
      mode: invalid_json
mocks:
  - id: chaos-mix
    match: { method: GET, url: /api/chaos-mix }
    response:
      status: 200
      headers:
        content-type: application/json
      body: '{"status":"healthy","items":[1,2,3,4,5],"ok":true}'
"#;

    let server_a = TestServer::start_yaml(yaml).await;
    let server_b = TestServer::start_yaml(yaml).await;

    let seq_a = run_60_requests(&server_a.base_url).await;
    let seq_b = run_60_requests(&server_b.base_url).await;
    assert_eq!(
        seq_a, seq_b,
        "two fresh servers with seed=42 must produce bit-identical sequences"
    );

    // Reset chaos counters on server A and replay: must match bit-for-bit!
    server_a.registry.reset_chaos();
    let seq_a_replay = run_60_requests(&server_a.base_url).await;
    assert_eq!(
        seq_a, seq_a_replay,
        "reset_chaos() must replay the exact same 60-request sequence bit-for-bit"
    );

    // Verify every configured fault kind actually fired within the 60 requests!
    let saw_tcp_reset = seq_a
        .iter()
        .any(|o| matches!(o, ObservedOutcome::TransportError));
    let saw_status = seq_a.iter().any(|o| {
        matches!(
            o,
            ObservedOutcome::Response { status, chaos_header: Some(h), .. }
            if [500, 502, 503].contains(status) && h.starts_with("status;seq=")
        )
    });
    let saw_truncate = seq_a.iter().any(|o| {
        matches!(
            o,
            ObservedOutcome::Response { status: 200, chaos_header: Some(h), body }
            if h.starts_with("truncate_body;seq=") && body.len() == 10
        )
    });
    let saw_corrupt = seq_a.iter().any(|o| {
        matches!(
            o,
            ObservedOutcome::Response { status: 200, chaos_header: Some(h), body }
            if h.starts_with("corrupt_body;seq=") && serde_json::from_slice::<serde_json::Value>(body).is_err()
        )
    });
    let saw_normal = seq_a.iter().any(|o| {
        matches!(
            o,
            ObservedOutcome::Response { status: 200, chaos_header: None, body }
            if body == br#"{"status":"healthy","items":[1,2,3,4,5],"ok":true}"#
        )
    });

    assert!(
        saw_tcp_reset,
        "expected at least one tcp_reset fault in 60 hits"
    );
    assert!(saw_status, "expected at least one status fault in 60 hits");
    assert!(
        saw_truncate,
        "expected at least one truncate_body fault in 60 hits"
    );
    assert!(
        saw_corrupt,
        "expected at least one corrupt_body fault in 60 hits"
    );
    assert!(
        saw_normal,
        "expected at least one clean response in 60 hits"
    );
}

#[tokio::test]
async fn zero_chaos_stays_sync_and_active_chaos_hands_off_to_async() {
    let yaml = r#"
mocks:
  - id: clean
    match: { method: GET, url: /clean }
    response: { status: 200, body: "fast" }
  - id: chaotic
    match: { method: GET, url: /chaotic }
    chaos:
      seed: 1
      latency: { type: fixed, duration: "1ms" }
    response: { status: 200, body: "slow" }
"#;
    let registry = MockRegistry::isolated();
    registry.load_yaml_str(yaml).await.unwrap();
    let matcher = MockMatcher::new(registry.clone());
    let headers = http::HeaderMap::new();

    // Clean mock resolves synchronously with zero chaos overhead.
    let clean_def = registry.get_mock("clean").unwrap();
    assert!(clean_def.can_generate_sync());
    let req_clean = MockRequest::new(&http::Method::GET, "/clean", None, &headers, None);
    assert!(matches!(
        matcher.try_match_request_sync(&req_clean),
        SyncMatchResult::Action(_)
    ));

    // Mock with chaos profile hands off to async.
    let chaotic_def = registry.get_mock("chaotic").unwrap();
    assert!(!chaotic_def.can_generate_sync());
    let req_chaotic = MockRequest::new(&http::Method::GET, "/chaotic", None, &headers, None);
    assert!(matches!(
        matcher.try_match_request_sync(&req_chaotic),
        SyncMatchResult::NeedsAsync(_)
    ));

    // Installing global chaos override forces even clean mocks onto async path.
    registry.set_global_chaos(ferrimock::types::ChaosProfile {
        seed: 7,
        latency: None,
        faults: vec![],
    });
    assert!(matches!(
        matcher.try_match_request_sync(&req_clean),
        SyncMatchResult::NeedsAsync(_)
    ));
    registry.clear_global_chaos();
    assert!(matches!(
        matcher.try_match_request_sync(&req_clean),
        SyncMatchResult::Action(_)
    ));
}

// ============================================================================
// 3. Real Transport Fault Tests over Loopback + Live Management API
// ============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transport_tcp_reset_triggers_connection_error() {
    let yaml = r#"
mocks:
  - id: reset-me
    match: { method: GET, url: /reset }
    chaos:
      seed: 1
      faults:
        - type: tcp_reset
          rate: 1.0
    response: { status: 200, body: "never-seen" }
"#;
    let server = TestServer::start_yaml(yaml).await;
    let client = http_client();
    let res = client
        .get(format!("{}/reset", server.base_url))
        .send()
        .await;
    assert!(
        res.is_err(),
        "tcp_reset must cause a transport error in reqwest"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transport_truncate_body_reset_after_delivers_partial_then_errors() {
    let yaml = r#"
mocks:
  - id: trunc-reset
    match: { method: GET, url: /trunc }
    chaos:
      seed: 1
      faults:
        - type: truncate_body
          rate: 1.0
          after_bytes: 12
          reset_after: true
    response:
      status: 200
      body: "0123456789abcdefghijklmnopqrstuvwxyz"
"#;
    let server = TestServer::start_yaml(yaml).await;
    let client = http_client();

    let mut resp = client
        .get(format!("{}/trunc", server.base_url))
        .send()
        .await
        .expect("head should arrive before mid-body reset");
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get(CHAOS_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some("truncate_body;seq=0")
    );

    let mut received = Vec::new();
    let mut saw_stream_error = false;
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => received.extend_from_slice(&chunk),
            Ok(None) => break,
            Err(_) => {
                saw_stream_error = true;
                break;
            }
        }
    }

    assert!(
        saw_stream_error,
        "truncate_body with reset_after: true must abort the stream with a read error"
    );
    assert_eq!(
        received, b"0123456789ab",
        "client should receive the exact 12-byte prefix before the reset"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transport_corrupt_body_invalid_json_and_flip_bytes() {
    let yaml = r#"
mocks:
  - id: corrupt-json
    match: { method: GET, url: /corrupt-json }
    chaos:
      seed: 10
      faults:
        - type: corrupt_body
          rate: 1.0
          mode: invalid_json
    response:
      status: 200
      headers: { content-type: application/json }
      body: '{"hello":"world","count":42}'
  - id: corrupt-flip
    match: { method: GET, url: /corrupt-flip }
    chaos:
      seed: 10
      faults:
        - type: corrupt_body
          rate: 1.0
          mode:
            flip_bytes: 4
    response:
      status: 200
      body: "0123456789abcdef0123456789abcdef"
"#;
    let server = TestServer::start_yaml(yaml).await;
    let client = http_client();

    let resp = client
        .get(format!("{}/corrupt-json", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get(CHAOS_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some("corrupt_body;seq=0")
    );
    let body = resp.bytes().await.unwrap();
    assert!(
        serde_json::from_slice::<serde_json::Value>(&body).is_err(),
        "corrupt_body invalid_json must produce unparsable JSON, got: {:?}",
        String::from_utf8_lossy(&body)
    );

    let flip_resp = client
        .get(format!("{}/corrupt-flip", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(
        flip_resp
            .headers()
            .get(CHAOS_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some("corrupt_body;seq=0")
    );
    let flipped = flip_resp.bytes().await.unwrap();
    assert_eq!(flipped.len(), 32);
    assert_ne!(flipped.as_ref(), b"0123456789abcdef0123456789abcdef");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transport_throttle_enforces_measurable_duration_and_preserves_body() {
    let payload = "A".repeat(1200);
    let yaml = format!(
        r#"
mocks:
  - id: throttled
    match: {{ method: GET, url: /throttled }}
    chaos:
      seed: 1
      faults:
        - type: throttle
          rate: 1.0
          bytes_per_sec: 4000
    response:
      status: 200
      body: "{payload}"
"#
    );
    // 1200 bytes at 4000 bytes/sec => ~300ms expected duration.
    let server = TestServer::start_yaml(&yaml).await;
    let client = http_client();

    let started = Instant::now();
    let resp = client
        .get(format!("{}/throttled", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get(CHAOS_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some("throttle;seq=0")
    );
    let body = resp.text().await.unwrap();
    let elapsed = started.elapsed();

    assert_eq!(
        body, payload,
        "throttled body must arrive completely intact"
    );
    assert!(
        elapsed >= Duration::from_millis(220),
        "expected throttled transfer >= 220ms for 1200B @ 4000B/s, took {elapsed:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transport_stall_sleeps_before_headers() {
    let yaml = r#"
mocks:
  - id: stalled
    match: { method: GET, url: /stalled }
    chaos:
      seed: 1
      faults:
        - type: stall
          rate: 1.0
          duration: "120ms"
    response:
      status: 200
      body: "eventually"
"#;
    let server = TestServer::start_yaml(yaml).await;
    let client = http_client();

    let started = Instant::now();
    let resp = client
        .get(format!("{}/stalled", server.base_url))
        .send()
        .await
        .unwrap();
    let head_elapsed = started.elapsed();
    assert!(
        head_elapsed >= Duration::from_millis(100),
        "stall must delay headers by >= 100ms, took {head_elapsed:?}"
    );
    assert_eq!(
        resp.headers()
            .get(CHAOS_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some("stall;seq=0")
    );
    assert_eq!(resp.text().await.unwrap(), "eventually");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transport_sse_abort_cuts_stream_cleanly_after_2_events() {
    let yaml = r#"
mocks:
  - id: sse-cut
    match: { method: GET, url: /events }
    chaos:
      seed: 5
      faults:
        - type: sse_abort
          rate: 1.0
          after_events: 2
          error_payload: '{"error":"chaos_sse_abort"}'
    sse:
      events:
        - "evt-1"
        - "evt-2"
        - "evt-3"
        - "evt-4"
        - "evt-5"
"#;
    let server = TestServer::start_yaml(yaml).await;
    let client = http_client();

    let resp = client
        .get(format!("{}/events", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get(CHAOS_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some("sse_abort;seq=0")
    );
    let text = resp.text().await.unwrap();

    assert!(text.contains("evt-1"), "expected evt-1 in {text:?}");
    assert!(text.contains("evt-2"), "expected evt-2 in {text:?}");
    assert!(
        text.contains("event: error") && text.contains("chaos_sse_abort"),
        "expected injected error event in {text:?}"
    );
    assert!(
        !text.contains("evt-3"),
        "evt-3 must not be emitted: {text:?}"
    );
    assert!(
        !text.contains("evt-4"),
        "evt-4 must not be emitted: {text:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn management_api_chaos_override_reset_clear_and_contract_violations() {
    let yaml = r#"
mocks:
  - id: clean-endpoint
    match: { method: GET, url: /api/ping }
    response:
      status: 200
      body: "pong"
"#;
    let server = TestServer::start_yaml(yaml).await;
    let client = http_client();

    // 1. Baseline: clean 200 without chaos header.
    let r0 = client
        .get(format!("{}/api/ping", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(r0.status(), 200);
    assert!(r0.headers().get(CHAOS_HEADER).is_none());
    assert_eq!(r0.text().await.unwrap(), "pong");

    // 2. PUT /__ferrimock/chaos installs global runtime chaos override.
    let put_resp = client
        .put(format!("{}/__ferrimock/chaos", server.base_url))
        .json(&serde_json::json!({
            "seed": 99,
            "faults": [
                {
                    "type": "status",
                    "rate": 1.0,
                    "codes": [503],
                    "body": "injected-503"
                }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_resp.status(), 200);

    let r1 = client
        .get(format!("{}/api/ping", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 503);
    assert_eq!(
        r1.headers().get(CHAOS_HEADER).and_then(|v| v.to_str().ok()),
        Some("status;seq=0")
    );
    assert_eq!(r1.text().await.unwrap(), "injected-503");

    let r2 = client
        .get(format!("{}/api/ping", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r2.headers().get(CHAOS_HEADER).and_then(|v| v.to_str().ok()),
        Some("status;seq=1")
    );

    // 3. POST /__ferrimock/chaos/reset rewinds sequence counters back to 0!
    let reset_resp = client
        .post(format!("{}/__ferrimock/chaos/reset", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(reset_resp.status(), 200);

    let r3 = client
        .get(format!("{}/api/ping", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), 503);
    assert_eq!(
        r3.headers().get(CHAOS_HEADER).and_then(|v| v.to_str().ok()),
        Some("status;seq=0")
    );

    // 4. DELETE /__ferrimock/chaos clears the global override -> normal 200 returns!
    let del_resp = client
        .delete(format!("{}/__ferrimock/chaos", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), 200);

    let r4 = client
        .get(format!("{}/api/ping", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(r4.status(), 200);
    assert!(r4.headers().get(CHAOS_HEADER).is_none());
    assert_eq!(r4.text().await.unwrap(), "pong");

    // 5. GET & DELETE /__ferrimock/contract/violations are live (verify::router() merged!).
    let violations_resp = client
        .get(format!(
            "{}/__ferrimock/contract/violations",
            server.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(violations_resp.status(), 200);
    let v_json: serde_json::Value = violations_resp.json().await.unwrap();
    assert_eq!(v_json["total"], 0);
    assert_eq!(v_json["violations"], serde_json::json!([]));

    let clear_v_resp = client
        .delete(format!(
            "{}/__ferrimock/contract/violations",
            server.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(clear_v_resp.status(), 200);
    let cv_json: serde_json::Value = clear_v_resp.json().await.unwrap();
    assert_eq!(cv_json["cleared"], 0);
    assert_eq!(cv_json["total"], 0);

    // Verify matcher reference is kept alive and functional.
    assert!(server.matcher.registry().is_enabled());
}
