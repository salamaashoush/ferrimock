#![cfg(feature = "server")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
//! End-to-end integration tests for first-class MCP (`serve: mcp` + composable
//! `match.mcp` + `response.mcp`):
//! - Full MCP 2025-11-25 Streamable HTTP lifecycle (OAuth 2.1, `Mcp-Session-Id`,
//!   `Last-Event-ID` replay, progress/logs/elicitation/sampling, `DELETE` -> 404)
//! - Composable higher-priority `match.mcp` overrides (`times: 1`, `arguments`,
//!   fall-through to base `serve: mcp`, shared session & replay)
//! - Per-tool `coverage()` & `verify()`
//! - Resource URI-template captures (`logs://service/{name}`) + `when:`/`states:`
//! - Strict `inputSchema` validation (`behaviour.validate: strict` -> `-32602`)
//! - Dynamic `tools/list` catalog merge & cursor pagination
//! - `Criterion::Mcp` near-miss `explain()` diagnostics

use std::time::Duration;

use ferrimock::engine::{Expected, MockMatcher, MockRegistry};
use ferrimock::streaming::SseFrameParser;
use ferrimock::types::SseMessage;
use serde_json::{Value, json};
use tokio::sync::oneshot;

struct TestServer {
    base_url: String,
    registry: MockRegistry,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn start_server_from_yaml(yaml: &str) -> TestServer {
    let registry = MockRegistry::isolated();
    registry
        .load_yaml_str(yaml)
        .await
        .expect("valid YAML collection");
    let matcher = MockMatcher::new(registry.clone());

    let app =
        axum::Router::new().fallback(axum::routing::any(move |req: axum::extract::Request| {
            let matcher = matcher.clone();
            async move { ferrimock::services::serve::handle_request(&matcher, req).await }
        }));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    TestServer {
        base_url: format!("http://{addr}"),
        registry,
        shutdown_tx: Some(shutdown_tx),
    }
}

// ---------------------------------------------------------------------------
// 1. Full MCP Streamable HTTP Lifecycle (`serve: mcp`)
//    OAuth 2.1 -> 401 -> initialize -> 202 notification -> tools/list ->
//    tools/call SSE (progress + elicitation correlated via concurrent POST 202 +
//    structuredContent) -> GET Last-Event-ID replay -> resources/read &
//    prompts/get -> DELETE -> 404
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn mcp_streamable_http_full_lifecycle_oauth_elicitation_replay_and_delete() {
    let server = start_server_from_yaml(
        r#"
mocks:
  - id: mcp-prod
    match:
      url: /mcp
    serve:
      protocol: mcp
      behaviour:
        validate: strict
      mcp:
        server_name: ferrimock-demo-mcp
        server_version: "2.0.0"
        instructions: "Use deploy_service carefully."
        sessions:
          enabled: true
          required: true
          event_buffer_size: 64
        auth:
          resource: "https://mcp.example.test/mcp"
          authorization_servers:
            - "https://auth.example.test"
          scopes_supported:
            - "mcp:tools"
            - "mcp:resources"
          require_bearer: true
          valid_tokens:
            - "token-2026-ok"
        tools:
          - name: deploy_service
            title: Deploy Service
            description: Deploy a service with human approval
            input_schema:
              type: object
              properties:
                target: { type: string }
              required: [target]
            logs:
              - level: info
                logger: deployer
                data: "Preparing deployment for {{ args.target }}"
            progress_steps:
              - progress: 1
                total: 2
                message: "Building artifact for {{ vars.args.target }}"
              - progress: 2
                total: 2
                message: "Awaiting operator confirmation"
            elicitation:
              message: "Approve deployment to {{ args.target }}?"
              requested_schema:
                type: object
                properties:
                  approved: { type: string }
              timeout: "5s"
            result: "Deployed {{ args.target }} (approval={{ vars.elicitation.content.approved }})"
            structured_content:
              target: "{{ args.target }}"
              approval: "{{ vars.elicitation.content.approved }}"
              status: deployed
        resources:
          - uri: "config://cluster/status"
            name: Cluster Status
            mime_type: application/json
            text: '{"cluster":"prod","method":"{{ method }}"}'
        resource_templates:
          - uri_template: "logs://service/{name}"
            name: Service Logs
            mime_type: text/plain
        prompts:
          - name: incident_brief
            description: Summarize an incident
            arguments:
              - name: service
                required: true
            messages:
              - role: user
                content:
                  type: text
                  text: "Investigate alerts on {{ args.service }}"
"#,
    )
    .await;

    let client = reqwest::Client::new();
    let mcp_url = format!("{}/mcp", server.base_url);
    let auth_header = "Bearer token-2026-ok";

    // 1. OAuth 2.1 RFC 9728 Protected Resource Metadata (root + path-suffixed)
    for well_known in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
    ] {
        let meta_resp = client
            .get(format!("{}{}", server.base_url, well_known))
            .send()
            .await
            .expect("oauth metadata");
        assert_eq!(meta_resp.status(), 200);
        let meta: Value = meta_resp.json().await.expect("meta json");
        assert_eq!(meta["resource"], "https://mcp.example.test/mcp");
        assert_eq!(
            meta["authorization_servers"][0],
            "https://auth.example.test"
        );
        assert_eq!(meta["bearer_methods_supported"][0], "header");
    }

    // 2. Unauthenticated POST -> 401 + WWW-Authenticate Bearer resource_metadata="..."
    let unauth = client
        .post(&mcp_url)
        .header("accept", "application/json, text/event-stream")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
        .send()
        .await
        .expect("unauth request");
    assert_eq!(unauth.status(), 401);
    let www_auth = unauth
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .expect("WWW-Authenticate header");
    assert!(www_auth.contains("Bearer resource_metadata="));
    assert!(www_auth.contains("/.well-known/oauth-protected-resource/mcp"));

    // 3. Invalid Accept -> 406 Not Acceptable
    let bad_accept = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "text/plain")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .send()
        .await
        .expect("bad accept");
    assert_eq!(bad_accept.status(), 406);

    // 4. Unsupported MCP-Protocol-Version -> 400
    let bad_ver = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json")
        .header("mcp-protocol-version", "2020-01-01")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .send()
        .await
        .expect("bad version");
    assert_eq!(bad_ver.status(), 400);

    // 5. Missing Mcp-Session-Id on non-initialize -> 400
    let no_sid = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json")
        .header("mcp-protocol-version", "2025-11-25")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
        .send()
        .await
        .expect("missing session id");
    assert_eq!(no_sid.status(), 400);

    // 6. Initialize (2025-11-25) -> issues Mcp-Session-Id UUID
    let init_resp = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-11-25")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": { "elicitation": {} },
                "clientInfo": { "name": "test-client", "version": "1.0" }
            }
        }))
        .send()
        .await
        .expect("initialize");
    assert_eq!(init_resp.status(), 200);
    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .expect("Mcp-Session-Id header")
        .to_string();
    assert!(!session_id.is_empty());
    let init_json: Value = init_resp.json().await.expect("init json");
    assert_eq!(init_json["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(
        init_json["result"]["serverInfo"]["name"],
        "ferrimock-demo-mcp"
    );

    // 7. `notifications/initialized` -> 202 Accepted empty body
    let notif_resp = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-11-25")
        .header("mcp-session-id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .send()
        .await
        .expect("initialized notification");
    assert_eq!(notif_resp.status(), 202);
    assert!(notif_resp.bytes().await.expect("empty body").is_empty());

    // 7b. Strict `inputSchema` validation: missing required `target` -> JSON-RPC -32602 with JSON pointer
    let invalid_args: Value = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json")
        .header("mcp-session-id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 999,
            "method": "tools/call",
            "params": { "name": "deploy_service", "arguments": {} }
        }))
        .send()
        .await
        .expect("invalid args")
        .json()
        .await
        .expect("invalid args json");
    assert_eq!(invalid_args["error"]["code"], -32602);
    assert_eq!(
        invalid_args["error"]["data"]["violations"][0]["pointer"],
        "/target"
    );

    // 8. `tools/list`, `resources/read`, `prompts/get`
    let tools_json: Value = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json")
        .header("mcp-session-id", &session_id)
        .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
        .send()
        .await
        .expect("tools/list")
        .json()
        .await
        .expect("tools json");
    assert_eq!(tools_json["result"]["tools"][0]["name"], "deploy_service");

    let res_read: Value = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json")
        .header("mcp-session-id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "resources/read",
            "params": { "uri": "config://cluster/status" }
        }))
        .send()
        .await
        .expect("resources/read")
        .json()
        .await
        .expect("read json");
    assert!(
        res_read["result"]["contents"][0]["text"]
            .as_str()
            .is_some_and(|t| t.contains("\"cluster\":\"prod\""))
    );

    let prompt_get: Value = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json")
        .header("mcp-session-id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "prompts/get",
            "params": { "name": "incident_brief", "arguments": { "service": "payments" } }
        }))
        .send()
        .await
        .expect("prompts/get")
        .json()
        .await
        .expect("prompt json");
    assert_eq!(
        prompt_get["result"]["messages"][0]["content"]["text"],
        "Investigate alerts on payments"
    );

    // 9. `tools/call` over SSE with logs + progress + server-initiated `elicitation/create`
    let mut call_resp = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-11-25")
        .header("mcp-session-id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "deploy_service",
                "arguments": { "target": "eu-west-1" },
                "_meta": { "progressToken": "prog-42" }
            }
        }))
        .send()
        .await
        .expect("tools/call sse");
    assert_eq!(call_resp.status(), 200);
    assert!(
        call_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("text/event-stream"))
    );

    let mut parser = SseFrameParser::default();
    let mut all_frames: Vec<SseMessage> = Vec::new();
    let mut replied_elicitation = false;

    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(5), call_resp.chunk())
        .await
        .expect("sse chunk timeout")
        .expect("sse chunk io")
    {
        let text = String::from_utf8_lossy(&chunk);
        for frame in parser.push(&text) {
            let msg: Value = serde_json::from_str(&frame.data).expect("rpc frame json");
            if msg.get("method").and_then(Value::as_str) == Some("elicitation/create")
                && !replied_elicitation
            {
                replied_elicitation = true;
                assert_eq!(msg["params"]["message"], "Approve deployment to eu-west-1?");
                let srv_req_id = msg["id"].clone();
                let reply_resp = client
                    .post(&mcp_url)
                    .header("authorization", auth_header)
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2025-11-25")
                    .header("mcp-session-id", &session_id)
                    .json(&json!({
                        "jsonrpc": "2.0",
                        "id": srv_req_id,
                        "result": {
                            "action": "accept",
                            "content": { "approved": "yes-ship-it" }
                        }
                    }))
                    .send()
                    .await
                    .expect("elicitation reply");
                assert_eq!(reply_resp.status(), 202);
            }
            all_frames.push(frame);
        }
    }

    assert!(
        replied_elicitation,
        "must receive and reply to elicitation/create"
    );
    // Event IDs: res_read (1), prompt_get (2), then 5 SSE events for deploy_service (3..=7)
    assert_eq!(all_frames.len(), 5, "expected 5 SSE events: {all_frames:?}");
    let first_sse_id = all_frames[0].id.clone().expect("event id");

    let log_msg: Value = serde_json::from_str(&all_frames[0].data).unwrap();
    assert_eq!(log_msg["method"], "notifications/message");
    assert_eq!(
        log_msg["params"]["data"],
        "Preparing deployment for eu-west-1"
    );

    let prog_msg: Value = serde_json::from_str(&all_frames[1].data).unwrap();
    assert_eq!(prog_msg["method"], "notifications/progress");
    assert_eq!(prog_msg["params"]["progressToken"], "prog-42");

    let final_msg: Value = serde_json::from_str(&all_frames[4].data).unwrap();
    assert_eq!(final_msg["id"], 10);
    assert_eq!(
        final_msg["result"]["structuredContent"]["target"],
        "eu-west-1"
    );
    assert_eq!(
        final_msg["result"]["structuredContent"]["approval"],
        "yes-ship-it"
    );
    assert_eq!(
        final_msg["result"]["content"][0]["text"],
        "Deployed eu-west-1 (approval=yes-ship-it)"
    );

    // 10. `GET /mcp` reconnect with `Last-Event-ID` replays remaining 4 SSE events
    let mut get_resp = client
        .get(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "text/event-stream")
        .header("mcp-protocol-version", "2025-11-25")
        .header("mcp-session-id", &session_id)
        .header("last-event-id", &first_sse_id)
        .send()
        .await
        .expect("GET replay stream");
    assert_eq!(get_resp.status(), 200);

    let mut replay_parser = SseFrameParser::default();
    let mut replayed: Vec<SseMessage> = Vec::new();
    while replayed.len() < 4 {
        let chunk = tokio::time::timeout(Duration::from_secs(5), get_resp.chunk())
            .await
            .expect("replay timeout")
            .expect("replay io")
            .expect("replay stream open");
        replayed.extend(replay_parser.push(&String::from_utf8_lossy(&chunk)));
    }
    assert_eq!(replayed.len(), 4);

    // 11. `DELETE /mcp` closes session (and terminates the open GET stream)
    let del_resp = client
        .delete(&mcp_url)
        .header("authorization", auth_header)
        .header("mcp-session-id", &session_id)
        .send()
        .await
        .expect("DELETE session");
    assert_eq!(del_resp.status(), 200);

    let end = tokio::time::timeout(Duration::from_secs(2), get_resp.chunk())
        .await
        .expect("GET stream closes promptly on DELETE")
        .expect("clean EOF");
    assert!(end.is_none());

    // 12. Subsequent POST with deleted session ID returns 404
    let after_del = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json")
        .header("mcp-session-id", &session_id)
        .json(&json!({ "jsonrpc": "2.0", "id": 99, "method": "ping" }))
        .send()
        .await
        .expect("post after delete");
    assert_eq!(after_del.status(), 404);
}

// ---------------------------------------------------------------------------
// 2. MCP Bidirectional `sampling/createMessage` Round-Trip
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn mcp_sampling_create_message_round_trip() {
    let server = start_server_from_yaml(
        r#"
mocks:
  - id: mcp-sampling
    match:
      url: /mcp
    serve:
      protocol: mcp
      mcp:
        tools:
          - name: summarize
            description: Ask client LLM to summarize text
            sampling:
              system_prompt: "Be concise."
              max_tokens: 64
              messages:
                - role: user
                  content:
                    type: text
                    text: "Summarize: {{ args.doc }}"
            result: "Summary from client LLM: {{ vars.sampling.content.text }}"
"#,
    )
    .await;

    let client = reqwest::Client::new();
    let mcp_url = format!("{}/mcp", server.base_url);

    let init = client
        .post(&mcp_url)
        .header("accept", "application/json")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
        .send()
        .await
        .expect("init");
    let sid = init
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .expect("sid")
        .to_string();

    let mut resp = client
        .post(&mcp_url)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-session-id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "summarize",
                "arguments": { "doc": "Rust is fast." }
            }
        }))
        .send()
        .await
        .expect("call summarize");

    let mut parser = SseFrameParser::default();
    let mut final_text = None;
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(5), resp.chunk())
        .await
        .expect("timeout")
        .expect("chunk")
    {
        for frame in parser.push(&String::from_utf8_lossy(&chunk)) {
            let msg: Value = serde_json::from_str(&frame.data).expect("json");
            if msg.get("method").and_then(Value::as_str) == Some("sampling/createMessage") {
                assert_eq!(msg["params"]["maxTokens"], 64);
                assert_eq!(
                    msg["params"]["messages"][0]["content"]["text"],
                    "Summarize: Rust is fast."
                );
                let reply = client
                    .post(&mcp_url)
                    .header("accept", "application/json")
                    .header("mcp-session-id", &sid)
                    .json(&json!({
                        "jsonrpc": "2.0",
                        "id": msg["id"],
                        "result": {
                            "role": "assistant",
                            "model": "mock-client-llm",
                            "content": { "type": "text", "text": "Fast language." }
                        }
                    }))
                    .send()
                    .await
                    .expect("sampling reply");
                assert_eq!(reply.status(), 202);
            } else if msg.get("id") == Some(&json!(2)) {
                final_text = msg["result"]["content"][0]["text"]
                    .as_str()
                    .map(str::to_string);
            }
        }
    }

    assert_eq!(
        final_text.as_deref(),
        Some("Summary from client LLM: Fast language.")
    );
}

// ---------------------------------------------------------------------------
// 3. Composable `serve: mcp` + Higher-Priority `match.mcp` Overrides:
//    - `times: 1` prod lock override falling through to base `serve: mcp` on call #2
//    - Per-tool `coverage()` and `verify("ops#tool:deploy_service", ...)`
//    - Resource URI-template captures `logs://service/{name}` + `when:`/`states:`
//    - Dynamic `tools/list` catalog merge & cursor pagination
//    - `Criterion::Mcp` near-miss `explain()` diagnostics
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn composable_mcp_overrides_times_fallthrough_state_machine_coverage_and_catalog() {
    let server = start_server_from_yaml(
        r#"
machines:
  deploy:
    states:
      - name: idle
        on:
          start: running
      - name: running
        on:
          finish: idle

mocks:
  # 1) Base `serve: mcp` at SERVED_PRIORITY = 50
  - id: ops
    match:
      url: /mcp
    serve:
      protocol: mcp
      mcp:
        server_name: ops-mcp
        page_size: 2
        tools:
          - name: deploy_service
            description: Deploy a service
            input_schema:
              type: object
              properties:
                target: { type: string }
              required: [target]
            result: "Base deployed {{ args.target }}"
          - name: list_clusters
            description: List clusters
            result: "prod, staging"

  # 2) Higher-priority override (priority 100, times: 1) for `target: prod`
  - id: fail-prod-deploy-once
    times: 1
    match:
      url: /mcp
      mcp:
        tool: deploy_service
        arguments:
          target: prod
    response:
      mcp:
        is_error: true
        text: "Cluster {{ args.target }} is locked for maintenance"
        logs:
          - level: warning
            logger: ops
            data: "prod lock active"
        progress:
          - progress: 0.5
            total: 1.0
            message: "Checking lock..."

  # 3) Higher-priority override adding a NEW tool (merged dynamically into `tools/list`!)
  - id: extra-rollback-tool
    match:
      url: /mcp
      mcp:
        tool: rollback_service
    response:
      mcp:
        description: Roll back a service release
        text: "Rolled back {{ args.service }}"

  # 4) Resource URI-template override with captures & state machine (`when:` + `states:`)
  - id: service-log-override
    match:
      url: /mcp
      mcp:
        resource: "logs://service/{name}"
    when:
      machine: deploy
      key: "{{ captures.name }}"
    states:
      idle:
        mcp:
          resource_text: "{{ captures.name }}: idle"
          mime_type: "text/plain"
      running:
        mcp:
          resource_text: "{{ captures.name }}: deploying..."
          mime_type: "text/plain"

  # 5) Trigger state transition via REST endpoint (proving cross-protocol machine state!)
  - id: start-deploy-transition
    match:
      POST: /deploy/:name/start
    fire:
      machine: deploy
      event: start
      key: "{{ captures.name }}"
    response:
      json: { ok: true }
"#,
    )
    .await;

    let client = reqwest::Client::new();
    let mcp_url = format!("{}/mcp", server.base_url);

    // Initialize session once -> shared by `serve: mcp` AND every `match.mcp` override!
    let init = client
        .post(&mcp_url)
        .header("accept", "application/json")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
        .send()
        .await
        .expect("init");
    assert_eq!(init.status(), 200);
    let sid = init
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .expect("Mcp-Session-Id")
        .to_string();

    // A) Dynamic `tools/list` catalog merge + cursor pagination (`page_size: 2`, 3 tools total)
    let page1: Value = client
        .post(&mcp_url)
        .header("accept", "application/json")
        .header("mcp-session-id", &sid)
        .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
        .send()
        .await
        .expect("tools/list page 1")
        .json()
        .await
        .expect("page 1 json");
    assert_eq!(page1["result"]["tools"].as_array().map(Vec::len), Some(2));
    let cursor = page1["result"]["nextCursor"]
        .as_str()
        .expect("nextCursor for page 2")
        .to_string();

    let page2: Value = client
        .post(&mcp_url)
        .header("accept", "application/json")
        .header("mcp-session-id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list",
            "params": { "cursor": cursor }
        }))
        .send()
        .await
        .expect("tools/list page 2")
        .json()
        .await
        .expect("page 2 json");
    assert_eq!(page2["result"]["tools"].as_array().map(Vec::len), Some(1));
    assert!(page2["result"].get("nextCursor").is_none());
    assert_eq!(page2["result"]["tools"][0]["name"], "rollback_service");
    assert_eq!(
        page2["result"]["tools"][0]["description"],
        "Roll back a service release"
    );

    // B) Call #1 `deploy_service` with `target: prod` hits `fail-prod-deploy-once` (SSE logs + progress + isError!)
    let mut call1 = client
        .post(&mcp_url)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-session-id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "deploy_service",
                "arguments": { "target": "prod" },
                "_meta": { "progressToken": "p1" }
            }
        }))
        .send()
        .await
        .expect("prod call 1");
    assert_eq!(call1.status(), 200);
    let mut parser = SseFrameParser::default();
    let mut frames1 = Vec::new();
    while let Some(chunk) = call1.chunk().await.expect("chunk") {
        frames1.extend(parser.push(&String::from_utf8_lossy(&chunk)));
    }
    assert_eq!(frames1.len(), 3, "expected log + progress + final result");
    let final1: Value = serde_json::from_str(&frames1[2].data).unwrap();
    assert_eq!(final1["result"]["isError"], true);
    assert_eq!(
        final1["result"]["content"][0]["text"],
        "Cluster prod is locked for maintenance"
    );

    // C) Call #2 `deploy_service` with `target: prod` falls through to base `ops#tool:deploy_service`!
    let call2: Value = client
        .post(&mcp_url)
        .header("accept", "application/json")
        .header("mcp-session-id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "deploy_service",
                "arguments": { "target": "prod" }
            }
        }))
        .send()
        .await
        .expect("prod call 2")
        .json()
        .await
        .expect("prod call 2 json");
    assert!(call2["result"].get("isError").is_none());
    assert_eq!(call2["result"]["content"][0]["text"], "Base deployed prod");

    // D) Verify per-tool `coverage()` and `verify()`!
    server
        .registry
        .verify("fail-prod-deploy-once", Expected::Exactly(1))
        .expect("override fired once");
    server
        .registry
        .verify("ops#tool:deploy_service", Expected::Exactly(1))
        .expect("base deploy_service fired once");
    server
        .registry
        .verify("ops#tool:list_clusters", Expected::Never)
        .expect("list_clusters never called");
    let cov = server.registry.coverage();
    assert!(
        cov.served
            .iter()
            .any(|m| m.mock_id == "ops#tool:deploy_service" && m.count == 1)
    );
    assert!(
        cov.unused
            .iter()
            .any(|m| m.mock_id == "ops#tool:list_clusters")
    );

    // E) Resource URI-template override (`logs://service/{name}`) + state machine!
    let log_idle: Value = client
        .post(&mcp_url)
        .header("accept", "application/json")
        .header("mcp-session-id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "resources/read",
            "params": { "uri": "logs://service/payments" }
        }))
        .send()
        .await
        .expect("read idle log")
        .json()
        .await
        .expect("idle log json");
    assert_eq!(log_idle["result"]["contents"][0]["text"], "payments: idle");
    assert_eq!(log_idle["result"]["contents"][0]["mimeType"], "text/plain");

    // Fire machine transition via REST -> MCP resource immediately reflects `running` state!
    let fire_resp = client
        .post(format!("{}/deploy/payments/start", server.base_url))
        .send()
        .await
        .expect("fire start");
    assert_eq!(fire_resp.status(), 200);

    let log_running: Value = client
        .post(&mcp_url)
        .header("accept", "application/json")
        .header("mcp-session-id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "resources/read",
            "params": { "uri": "logs://service/payments" }
        }))
        .send()
        .await
        .expect("read running log")
        .json()
        .await
        .expect("running log json");
    assert_eq!(
        log_running["result"]["contents"][0]["text"],
        "payments: deploying..."
    );

    // F) `Criterion::Mcp` near-miss `explain()` diagnostics on a standalone MCP matcher
    let diag_reg = MockRegistry::isolated();
    diag_reg
        .load_yaml_str(
            r"
mocks:
  - id: only-prod-deploy
    match:
      url: /mcp
      mcp:
        tool: deploy_service
        arguments:
          target: prod
    response:
      mcp:
        text: ok
",
        )
        .await
        .unwrap();
    let diag_matcher = MockMatcher::new(diag_reg);
    let staging_body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "deploy_service", "arguments": { "target": "staging" } }
    }))
    .unwrap();
    let report = diag_matcher.explain(
        &http::Method::POST,
        "/mcp",
        None,
        &http::HeaderMap::new(),
        Some(&staging_body),
    );
    assert!(report.matched().is_none());
    let summary = report.summary();
    assert!(
        summary.contains("mcp expected") && summary.contains("deploy_service"),
        "expected Criterion::Mcp near-miss diagnostic, got: {summary}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_foreign_origin_is_refused_unless_it_is_known() {
    let server = start_server_from_yaml(
        r#"
mocks:
  - id: open
    match: { url: /mcp }
    serve:
      protocol: mcp
      mcp:
        allowed_origins: ["https://app.example.com"]
        sessions: { enabled: true, required: false }
        tools:
          - { name: ping_tool, description: d, inputSchema: { type: object } }
  - id: pinned
    match: { url: "https://mcp.example.com/pinned" }
    serve:
      protocol: mcp
      mcp:
        sessions: { enabled: true, required: false }
"#,
    )
    .await;
    let client = reqwest::Client::new();
    let status = async |path: &str, method: &str, host: Option<&str>, origin: Option<&str>| {
        let mut request = client
            .post(format!("{}{path}", server.base_url))
            .header("accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0", "id": 1, "method": method,
                "params": {
                    "name": "ping_tool", "arguments": {},
                    "protocolVersion": "2025-11-25", "capabilities": {},
                    "clientInfo": { "name": "t", "version": "1" }
                }
            }));
        if let Some(host) = host {
            request = request.header("host", host);
        }
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        request.send().await.expect("send").status().as_u16()
    };
    for method in ["initialize", "tools/call"] {
        for allowed in [
            None,
            Some("http://localhost:5173"),
            Some("http://127.0.0.1:9"),
            Some("http://[::1]:3000"),
            Some("https://app.example.com"),
        ] {
            assert_eq!(
                status("/mcp", method, None, allowed).await,
                200,
                "{allowed:?}"
            );
        }
        for refused in [
            "https://evil.example",
            "null",
            "http://localhost.evil.example",
            "http://127.0.0.1.evil.example",
        ] {
            assert_eq!(
                status("/mcp", method, None, Some(refused)).await,
                403,
                "{refused}"
            );
        }
        // A rebound page sends its own domain as both `Host` and `Origin`.
        let rebound = status(
            "/mcp",
            method,
            Some("evil.example"),
            Some("http://evil.example"),
        );
        assert_eq!(rebound.await, 403);
    }
    let pinned = status(
        "/pinned",
        "initialize",
        Some("mcp.example.com"),
        Some("https://shop.example"),
    );
    assert_eq!(pinned.await, 200);
}
