#![cfg(all(feature = "server", feature = "mcp"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
//! End-to-end integration tests for Phase R4:
//! - MCP `stdio` transport over `tokio::io::duplex` (including `initialize`,
//!   `notifications/initialized`, `tools/list`, `tools/call` with `notifications/progress`,
//!   live bidirectional `elicitation/create`, `structuredContent`, and higher-priority
//!   `match.mcp` `times: 1` override)
//! - Live Streamable HTTP introspection (`introspect_server`) with pagination and
//!   `McpManifest` JSON round-trip (`serde_json::to_string_pretty` -> `McpManifest::parse_str`)
//! - MCP & AI-aware recording (`MockRecorder::detect_mcp_request`, `detect_ai_request`,
//!   SSE frame extraction into `response.mcp`, `mcp-session-id` stripping)
//! - MCP-aware consolidation (`MockConsolidator::consolidate` synthesizing `serve: mcp`,
//!   generalizing `tools/call` into `{{ args.* }}`, inferring RFC 6570 URI templates
//!   for `resources/read`, dropping ephemeral `ping`/`notifications/*`/`GET`/`DELETE`,
//!   and replaying the consolidated YAML cleanly in a fresh `MockRegistry`)

use std::time::Duration;

use bytes::Bytes;
use ferrimock::config::ai::AiProtocol;
use ferrimock::config::mcp::McpMatchConfig;
use ferrimock::consolidator::MockConsolidator;
use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::mcp::introspect::{IntrospectOptions, introspect_server};
use ferrimock::mcp::manifest::McpManifest;
use ferrimock::mcp::stdio::{StdioServeOptions, serve_stdio};
use ferrimock::recorder::{MockRecorder, RecordedSseEvent};
use ferrimock::services::mcp::summarize_registry;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;

struct TestHttpServer {
    base_url: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl Drop for TestHttpServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn start_http_server(registry: MockRegistry) -> TestHttpServer {
    let matcher = MockMatcher::new(registry);
    let app =
        axum::Router::new().fallback(axum::routing::any(move |req: axum::extract::Request| {
            let matcher = matcher.clone();
            async move { ferrimock::services::serve::handle_request(&matcher, req).await }
        }));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener local addr");
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    TestHttpServer {
        base_url: format!("http://{addr}"),
        shutdown_tx: Some(shutdown_tx),
    }
}

async fn send_ndjson(writer: &mut tokio::io::DuplexStream, payload: &Value) {
    let mut line = serde_json::to_string(payload).expect("serialize JSON-RPC line");
    line.push('\n');
    writer.write_all(line.as_bytes()).await.expect("write line");
    writer.flush().await.expect("flush line");
}

async fn read_ndjson(lines: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>) -> Value {
    let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await
        .expect("timed out waiting for stdio JSON-RPC line")
        .expect("read error from stdio")
        .expect("unexpected EOF on stdio stdout");
    serde_json::from_str(&line).expect("valid JSON-RPC NDJSON output line")
}

// ---------------------------------------------------------------------------
// 1. MCP stdio transport over `tokio::io::duplex`:
//    initialize -> notifications/initialized -> tools/list -> tools/call with
//    progress + bidirectional elicitation/create -> structuredContent +
//    higher-priority `match.mcp` `times: 1` override!
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn mcp_stdio_duplex_full_lifecycle_elicitation_and_times_override() {
    let yaml = r#"
mocks:
  - id: ops-stdio
    match:
      url: /mcp
    serve:
      protocol: mcp
      behaviour:
        validate: strict
      mcp:
        server_name: ops-stdio-mcp
        server_version: "1.4.0"
        instructions: "Operations MCP server over stdio."
        tools:
          - name: deploy_service
            title: Deploy Service
            description: Deploy a service with operator confirmation
            input_schema:
              type: object
              required: [target]
              properties:
                target: { type: string }
            logs:
              - level: info
                logger: deployer
                data: "Starting deploy for {{ args.target }}"
            progress_steps:
              - progress: 1
                total: 2
                message: "Building {{ args.target }}"
              - progress: 2
                total: 2
                message: "Awaiting operator approval"
            elicitation:
              message: "Confirm deploy to {{ args.target }}?"
              requested_schema:
                type: object
                properties:
                  approved: { type: string }
              timeout: "5s"
            result: "Deployed {{ args.target }} (approved={{ vars.elicitation.content.approved }})"
            structured_content:
              target: "{{ args.target }}"
              approved: "{{ vars.elicitation.content.approved }}"
              status: deployed

  - id: lock-prod-once
    times: 1
    priority: 100
    match:
      url: /mcp
      mcp:
        tool: deploy_service
        arguments:
          target: prod
    response:
      mcp:
        is_error: true
        text: "Cluster {{ args.target }} is temporarily locked"
"#;

    let registry = MockRegistry::isolated();
    registry.load_yaml_str(yaml).await.expect("load MCP YAML");
    let matcher = MockMatcher::new(registry.clone());

    let (mut client_in, server_in) = tokio::io::duplex(64 * 1024);
    let (server_out, client_out) = tokio::io::duplex(64 * 1024);

    let server_task = tokio::spawn(async move {
        serve_stdio(
            matcher,
            BufReader::new(server_in),
            server_out,
            StdioServeOptions {
                endpoint_path: "/mcp".to_string(),
                host: None,
                session_id: String::new(),
            },
        )
        .await
    });

    let mut stdout_lines = BufReader::new(client_out).lines();

    // 1. initialize
    send_ndjson(
        &mut client_in,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": { "elicitation": {} },
                "clientInfo": { "name": "stdio-test-client", "version": "1.0.0" }
            }
        }),
    )
    .await;
    let init_resp = read_ndjson(&mut stdout_lines).await;
    assert_eq!(init_resp["id"], 1);
    assert_eq!(init_resp["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "ops-stdio-mcp");

    // 2. notifications/initialized (must produce NO stdout line)
    send_ndjson(
        &mut client_in,
        &json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
    )
    .await;

    // 3. tools/list
    send_ndjson(
        &mut client_in,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }),
    )
    .await;
    let list_resp = read_ndjson(&mut stdout_lines).await;
    assert_eq!(list_resp["id"], 2);
    let tools = list_resp["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "deploy_service");

    // 4. First `tools/call` for target=prod hits higher-priority `times: 1` override!
    send_ndjson(
        &mut client_in,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "deploy_service",
                "arguments": { "target": "prod" }
            }
        }),
    )
    .await;
    let override_resp = read_ndjson(&mut stdout_lines).await;
    assert_eq!(override_resp["id"], 3);
    assert_eq!(override_resp["result"]["isError"], true);
    assert_eq!(
        override_resp["result"]["content"][0]["text"],
        "Cluster prod is temporarily locked"
    );

    // 5. Second `tools/call` for target=prod falls through to base `serve: mcp`
    //    with progress notifications + live bidirectional `elicitation/create`!
    send_ndjson(
        &mut client_in,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "deploy_service",
                "arguments": { "target": "prod" },
                "_meta": { "progressToken": "tok-42" }
            }
        }),
    )
    .await;

    let mut saw_log = false;
    let mut progress_messages = Vec::new();
    let mut saw_elicitation = false;
    let final_call_resp = loop {
        let msg = read_ndjson(&mut stdout_lines).await;
        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            match method {
                "notifications/message" => {
                    assert_eq!(msg["params"]["level"], "info");
                    assert_eq!(msg["params"]["data"], "Starting deploy for prod");
                    saw_log = true;
                }
                "notifications/progress" => {
                    assert_eq!(msg["params"]["progressToken"], "tok-42");
                    if let Some(m) = msg["params"]["message"].as_str() {
                        progress_messages.push(m.to_string());
                    }
                }
                "elicitation/create" => {
                    assert_eq!(msg["params"]["message"], "Confirm deploy to prod?");
                    saw_elicitation = true;
                    let srv_id = msg["id"].clone();
                    // Client replies directly on stdin!
                    send_ndjson(
                        &mut client_in,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": srv_id,
                            "result": {
                                "action": "accept",
                                "content": { "approved": "yes-operator" }
                            }
                        }),
                    )
                    .await;
                }
                other => panic!("unexpected server notification/request: {other}"),
            }
        } else {
            break msg;
        }
    };

    assert!(saw_log, "expected notifications/message over stdio");
    assert_eq!(
        progress_messages,
        vec!["Building prod", "Awaiting operator approval"]
    );
    assert!(saw_elicitation, "expected elicitation/create over stdio");
    assert_eq!(final_call_resp["id"], 4);
    assert_eq!(
        final_call_resp["result"]["content"][0]["text"],
        "Deployed prod (approved=yes-operator)"
    );
    assert_eq!(
        final_call_resp["result"]["structuredContent"],
        json!({
            "target": "prod",
            "approved": "yes-operator",
            "status": "deployed",
        })
    );

    // Close stdin and ensure server shuts down cleanly.
    drop(client_in);
    server_task
        .await
        .expect("server join")
        .expect("serve_stdio exit cleanly");
}

// ---------------------------------------------------------------------------
// 2. Live HTTP Introspection Round-Trip Test:
//    MockServer (`serve: mcp` with pagination + bearer auth) ->
//    `introspect_server(...)` -> JSON serialize -> `McpManifest::parse_str` ->
//    assert exact tools, inputSchema, resources, resourceTemplates, prompts!
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn mcp_live_http_introspection_round_trip() {
    let yaml = r#"
mocks:
  - id: ops-http
    match:
      url: /mcp
    serve:
      protocol: mcp
      mcp:
        server_name: acme-ops-mcp
        server_version: "3.1.4"
        instructions: "Read-only diagnostics and safe deploys."
        page_size: 1
        auth:
          authorization_servers: ["https://auth.acme.test"]
          require_bearer: true
          valid_tokens: ["introspect-secret"]
        tools:
          - name: deploy_service
            title: Deploy Service
            description: Deploy a service
            input_schema:
              type: object
              required: [service, env]
              properties:
                service: { type: string }
                env: { type: string, enum: [staging, prod] }
            result: "deployed"
          - name: rollback_service
            description: Roll back a deployment
            input_schema:
              type: object
              required: [service]
              properties:
                service: { type: string }
            result: "rolled back"
        resources:
          - uri: "config://cluster/prod"
            name: Prod Cluster Config
            description: Current cluster topology
            mime_type: application/json
            text: '{"region":"us-east-1"}'
        resource_templates:
          - uri_template: "logs://service/{name}"
            name: Service Logs
            description: Tail service logs
            mime_type: text/plain
        prompts:
          - name: incident_brief
            description: Draft an incident brief
            arguments:
              - name: service
                description: Affected service name
                required: true
            messages:
              - role: user
                content:
                  type: text
                  text: "Summarize incident for {{ args.service }}"
"#;

    let registry = MockRegistry::isolated();
    registry.load_yaml_str(yaml).await.expect("load YAML");

    // Also verify `services::mcp::summarize_registry` reports the endpoint accurately
    let summary = summarize_registry(&registry, None);
    assert_eq!(summary.endpoints.len(), 1);
    assert_eq!(summary.endpoints[0].server_name, "acme-ops-mcp");
    assert_eq!(summary.endpoints[0].tools.len(), 2);

    let server = start_http_server(registry).await;

    let opts = IntrospectOptions {
        url: format!("{}/mcp", server.base_url),
        bearer_token: Some("introspect-secret".to_string()),
        headers: vec![("X-Client".to_string(), "ferrimock-test".to_string())],
        protocol_version: "2025-11-25".to_string(),
        timeout: Duration::from_secs(10),
    };

    let manifest = introspect_server(&opts)
        .await
        .expect("introspect live MCP server");

    // Serialize to JSON and re-parse with `McpManifest::parse_str`
    let json_text = serde_json::to_string_pretty(&manifest).expect("serialize manifest JSON");
    let reparsed = McpManifest::parse_str(&json_text).expect("re-parse manifest JSON");

    assert_eq!(reparsed, manifest);
    assert_eq!(reparsed.server_name.as_deref(), Some("acme-ops-mcp"));
    assert_eq!(reparsed.server_version.as_deref(), Some("3.1.4"));
    assert_eq!(reparsed.protocol_version.as_deref(), Some("2025-11-25"));
    assert_eq!(
        reparsed.instructions.as_deref(),
        Some("Read-only diagnostics and safe deploys.")
    );

    // Paginated `tools/list` (`page_size: 1`) must have collected BOTH tools!
    assert_eq!(reparsed.tools.len(), 2);
    assert_eq!(reparsed.tools[0].name, "deploy_service");
    assert_eq!(reparsed.tools[0].title.as_deref(), Some("Deploy Service"));
    assert_eq!(
        reparsed.tools[0].input_schema,
        json!({
            "type": "object",
            "required": ["service", "env"],
            "properties": {
                "service": { "type": "string" },
                "env": { "type": "string", "enum": ["staging", "prod"] }
            }
        })
    );
    assert_eq!(reparsed.tools[1].name, "rollback_service");

    assert_eq!(reparsed.resources.len(), 1);
    assert_eq!(reparsed.resources[0].uri, "config://cluster/prod");
    assert_eq!(
        reparsed.resources[0].mime_type.as_deref(),
        Some("application/json")
    );

    assert_eq!(reparsed.resource_templates.len(), 1);
    assert_eq!(
        reparsed.resource_templates[0].uri_template,
        "logs://service/{name}"
    );

    assert_eq!(reparsed.prompts.len(), 1);
    assert_eq!(reparsed.prompts[0].name, "incident_brief");
    assert_eq!(reparsed.prompts[0].arguments.len(), 1);
    assert_eq!(reparsed.prompts[0].arguments[0].name, "service");
    assert!(reparsed.prompts[0].arguments[0].required);
}

// ---------------------------------------------------------------------------
// 3. MCP Recording -> Consolidation -> Replay Test:
//    Record initialize, tools/list, ping/notifications/GET/DELETE, 4 parameterized
//    tools/call interactions, and 3 parameterized resources/read interactions ->
//    run MockConsolidator::consolidate -> assert synthesized `serve: mcp` +
//    templated `{{ args.* }}` + inferred `logs://service/{name}` URI template ->
//    serialize consolidated YAML -> load into fresh MockRegistry -> replay cleanly!
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn mcp_record_consolidate_and_replay_cleanly() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let recorder = MockRecorder::new("mcp-session", tmp.path());

    let mut req_headers = HeaderMap::new();
    req_headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    req_headers.insert(
        HeaderName::from_static("mcp-session-id"),
        HeaderValue::from_static("ephemeral-sid-999"),
    );

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp_headers.insert(
        HeaderName::from_static("mcp-session-id"),
        HeaderValue::from_static("ephemeral-sid-999"),
    );

    // 1. initialize
    let init_req = Bytes::from(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-11-25" }
        })
        .to_string(),
    );
    let init_resp = Bytes::from(
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "protocolVersion": "2025-11-25",
                "serverInfo": { "name": "recorded-ops", "version": "0.9.0" },
                "instructions": "Recorded ops MCP server"
            }
        })
        .to_string(),
    );
    recorder
        .record(
            &Method::POST,
            "/mcp",
            None,
            &req_headers,
            Some(&init_req),
            StatusCode::OK,
            &resp_headers,
            &init_resp,
            Duration::from_millis(5),
        )
        .await
        .expect("record initialize");

    // 2. Ephemeral `notifications/initialized`, `ping`, `GET`, `DELETE` (must be dropped!)
    let notif_req =
        Bytes::from(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string());
    recorder
        .record(
            &Method::POST,
            "/mcp",
            None,
            &req_headers,
            Some(&notif_req),
            StatusCode::ACCEPTED,
            &resp_headers,
            &Bytes::new(),
            Duration::from_millis(1),
        )
        .await
        .expect("record notification");

    let ping_req = Bytes::from(json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }).to_string());
    let ping_resp = Bytes::from(json!({ "jsonrpc": "2.0", "id": 2, "result": {} }).to_string());
    recorder
        .record(
            &Method::POST,
            "/mcp",
            None,
            &req_headers,
            Some(&ping_req),
            StatusCode::OK,
            &resp_headers,
            &ping_resp,
            Duration::from_millis(1),
        )
        .await
        .expect("record ping");

    recorder
        .record(
            &Method::DELETE,
            "/mcp",
            None,
            &req_headers,
            None,
            StatusCode::OK,
            &resp_headers,
            &Bytes::new(),
            Duration::from_millis(1),
        )
        .await
        .expect("record delete");

    // 3. tools/list
    let list_req =
        Bytes::from(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }).to_string());
    let list_resp = Bytes::from(
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "result": {
                "tools": [{
                    "name": "deploy_service",
                    "description": "Deploy a service version",
                    "inputSchema": {
                        "type": "object",
                        "required": ["service", "version"],
                        "properties": {
                            "service": { "type": "string" },
                            "version": { "type": "string" }
                        }
                    }
                }]
            }
        })
        .to_string(),
    );
    recorder
        .record(
            &Method::POST,
            "/mcp",
            None,
            &req_headers,
            Some(&list_req),
            StatusCode::OK,
            &resp_headers,
            &list_resp,
            Duration::from_millis(4),
        )
        .await
        .expect("record tools/list");

    // 4. Four parameterized `tools/call` interactions (recorded with SSE log + progress + result!)
    let deployments = [
        ("payments", "1.0.1"),
        ("billing", "1.0.2"),
        ("checkout", "1.0.3"),
        ("search", "1.0.4"),
    ];
    for (idx, (service, version)) in deployments.iter().enumerate() {
        let req_id = 10 + idx;
        let call_req = Bytes::from(
            json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "tools/call",
                "params": {
                    "name": "deploy_service",
                    "arguments": {
                        "service": service,
                        "version": version
                    }
                }
            })
            .to_string(),
        );
        let sse_events = vec![
            RecordedSseEvent {
                delay_ms: 0,
                event: Some("message".to_string()),
                id: Some("1".to_string()),
                retry: None,
                data: json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/message",
                    "params": {
                        "level": "info",
                        "logger": "ops",
                        "data": format!("Deploying {service} {version}")
                    }
                })
                .to_string(),
            },
            RecordedSseEvent {
                delay_ms: 0,
                event: Some("message".to_string()),
                id: Some("2".to_string()),
                retry: None,
                data: json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/progress",
                    "params": {
                        "progressToken": "p1",
                        "progress": 1.0,
                        "total": 1.0,
                        "message": format!("Finished {service}")
                    }
                })
                .to_string(),
            },
            RecordedSseEvent {
                delay_ms: 0,
                event: Some("message".to_string()),
                id: Some("3".to_string()),
                retry: None,
                data: json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{ "type": "text", "text": format!("Deployed {service} v{version}") }],
                        "structuredContent": {
                            "service": service,
                            "version": version,
                            "status": "ok"
                        }
                    }
                })
                .to_string(),
            },
        ];
        recorder
            .record_sse(
                &Method::POST,
                "/mcp",
                None,
                &req_headers,
                Some(&call_req),
                StatusCode::OK,
                &resp_headers,
                &Bytes::new(),
                sse_events,
                Duration::from_millis(12),
            )
            .await
            .expect("record SSE tools/call");
    }

    // 5. Three parameterized `resources/read` interactions -> infer `logs://service/{name}`
    for (idx, svc) in ["payments", "billing", "auth"].iter().enumerate() {
        let req_id = 30 + idx;
        let read_req = Bytes::from(
            json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "resources/read",
                "params": { "uri": format!("logs://service/{svc}") }
            })
            .to_string(),
        );
        let read_resp = Bytes::from(
            json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "contents": [{
                        "uri": format!("logs://service/{svc}"),
                        "mimeType": "text/plain",
                        "text": format!("service={svc} state=healthy")
                    }]
                }
            })
            .to_string(),
        );
        recorder
            .record(
                &Method::POST,
                "/mcp",
                None,
                &req_headers,
                Some(&read_req),
                StatusCode::OK,
                &resp_headers,
                &read_resp,
                Duration::from_millis(3),
            )
            .await
            .expect("record resources/read");
    }

    // Inspect recorded MockCollectionConfig before consolidation:
    let recorded = recorder.to_mock_collection();
    assert_eq!(recorded.mocks.len(), 12);

    // Verify recorder stripped `mcp-session-id` and extracted SSE into `response.mcp`
    let first_tool_mock = recorded
        .mocks
        .iter()
        .find(|m| {
            matches!(
                m.match_config.as_ref().and_then(|mc| mc.mcp.as_ref()),
                Some(McpMatchConfig::Structured(s)) if s.tool.as_deref() == Some("deploy_service")
            )
        })
        .expect("recorded deploy_service mock");
    assert!(
        first_tool_mock.sse.is_none(),
        "SSE frames lifted into response.mcp"
    );
    let first_resp_headers = first_tool_mock
        .response_config
        .as_ref()
        .and_then(|r| r.headers());
    assert!(
        first_resp_headers
            .is_none_or(|h| !h.keys().any(|k| k.eq_ignore_ascii_case("mcp-session-id"))),
        "volatile mcp-session-id header must be stripped"
    );

    // Run consolidation!
    let mut consolidator = MockConsolidator::new();
    let consolidated = consolidator
        .consolidate(recorded)
        .expect("consolidate MCP recording");

    // Expect 2 mocks: 1 synthesized `serve: mcp` + 1 inferred `logs://service/{name}` resource template mock
    assert_eq!(
        consolidated.mocks.len(),
        2,
        "expected synthesized serve:mcp + inferred resource template mock, got: {:?}",
        consolidated.mocks.iter().map(|m| &m.id).collect::<Vec<_>>()
    );

    let serve_mock = consolidated
        .mocks
        .iter()
        .find(|m| m.serve.as_ref().is_some_and(|s| s.protocol() == "mcp"))
        .expect("synthesized serve: mcp mock");
    let mcp_opts = serve_mock
        .serve
        .as_ref()
        .and_then(|s| s.mcp())
        .expect("serve.mcp options");
    assert_eq!(mcp_opts.server_name, "recorded-ops");
    assert_eq!(mcp_opts.server_version, "0.9.0");
    assert_eq!(mcp_opts.tools.len(), 1);

    let tool = &mcp_opts.tools[0];
    assert_eq!(tool.name, "deploy_service");
    assert_eq!(
        tool.result.as_deref(),
        Some("Deployed {{ args.service }} v{{ args.version }}")
    );
    assert_eq!(
        tool.structured_content,
        Some(json!({
            "service": "{{ args.service }}",
            "version": "{{ args.version }}",
            "status": "ok"
        }))
    );
    assert_eq!(tool.logs.len(), 1);
    assert_eq!(
        tool.logs[0].data,
        json!("Deploying {{ args.service }} {{ args.version }}")
    );
    assert_eq!(tool.progress_steps.len(), 1);
    assert_eq!(
        tool.progress_steps[0].message.as_deref(),
        Some("Finished {{ args.service }}")
    );
    assert_eq!(mcp_opts.resource_templates.len(), 1);
    assert_eq!(
        mcp_opts.resource_templates[0].uri_template,
        "logs://service/{name}"
    );

    // Serialize consolidated collection to YAML and load into a brand-new MockRegistry!
    let consolidated_yaml =
        ferrimock::yaml::to_string(&consolidated).expect("serialize consolidated YAML");
    let replay_registry = MockRegistry::isolated();
    replay_registry
        .load_yaml_str(&consolidated_yaml)
        .await
        .expect("load consolidated MCP YAML into fresh registry");

    // Replay against the fresh registry over real HTTP with brand-new unseen arguments!
    let replay_server = start_http_server(replay_registry).await;
    let client = reqwest::Client::new();
    let mcp_url = format!("{}/mcp", replay_server.base_url);

    let init_http = client
        .post(&mcp_url)
        .header("accept", "application/json")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-11-25" }
        }))
        .send()
        .await
        .expect("replay initialize");
    assert_eq!(init_http.status(), 200);
    let sid = init_http
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .expect("replay session id")
        .to_string();
    let init_body: Value = init_http.json().await.expect("init json");
    assert_eq!(init_body["result"]["serverInfo"]["name"], "recorded-ops");

    // Call `deploy_service` with brand-new arguments never seen during recording!
    let call_body: Value = client
        .post(&mcp_url)
        .header("accept", "application/json")
        .header("mcp-session-id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "deploy_service",
                "arguments": { "service": "notifications", "version": "2.5.0" }
            }
        }))
        .send()
        .await
        .expect("replay tools/call")
        .json()
        .await
        .expect("tools/call json");
    assert_eq!(
        call_body["result"]["content"][0]["text"],
        "Deployed notifications v2.5.0"
    );
    assert_eq!(
        call_body["result"]["structuredContent"],
        json!({
            "service": "notifications",
            "version": "2.5.0",
            "status": "ok"
        })
    );

    // Call `resources/read` with a brand-new unseen service name via inferred URI template!
    let res_body: Value = client
        .post(&mcp_url)
        .header("accept", "application/json")
        .header("mcp-session-id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "resources/read",
            "params": { "uri": "logs://service/gateway" }
        }))
        .send()
        .await
        .expect("replay resources/read")
        .json()
        .await
        .expect("resources/read json");
    assert_eq!(
        res_body["result"]["contents"][0]["text"],
        "service=gateway state=healthy"
    );
}

// ---------------------------------------------------------------------------
// 4. AI-Aware Recording Detection (`MockRecorder::detect_ai_request`)
// ---------------------------------------------------------------------------

#[test]
fn recorder_detects_openai_anthropic_and_gemini_requests() {
    let openai_chat = MockRecorder::detect_ai_request(
        "/v1/chat/completions",
        None,
        "POST",
        Some(r#"{"model":"gpt-4o","stream":true,"messages":[{"role":"user","content":"Hello world"}]}"#),
    )
    .expect("detect OpenAI Chat");
    assert_eq!(openai_chat.protocol, Some(AiProtocol::OpenaiChat));
    assert_eq!(openai_chat.model.as_deref(), Some("gpt-4o"));
    assert_eq!(openai_chat.prompt.as_deref(), Some("Hello world"));
    assert_eq!(openai_chat.stream, Some(true));

    let anthropic = MockRecorder::detect_ai_request(
        "/v1/messages",
        None,
        "POST",
        Some(r#"{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"Triage alert"}]}"#),
    )
    .expect("detect Anthropic");
    assert_eq!(anthropic.protocol, Some(AiProtocol::Anthropic));
    assert_eq!(anthropic.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(anthropic.prompt.as_deref(), Some("Triage alert"));

    let gemini = MockRecorder::detect_ai_request(
        "/v1beta/models/gemini-2.5-flash:streamGenerateContent",
        Some("alt=sse"),
        "POST",
        Some(r#"{"contents":[{"role":"user","parts":[{"text":"Explain MCP"}]}]}"#),
    )
    .expect("detect Gemini");
    assert_eq!(gemini.protocol, Some(AiProtocol::Gemini));
    assert_eq!(gemini.model.as_deref(), Some("gemini-2.5-flash"));
    assert_eq!(gemini.prompt.as_deref(), Some("Explain MCP"));
    assert_eq!(gemini.stream, Some(true));
}
