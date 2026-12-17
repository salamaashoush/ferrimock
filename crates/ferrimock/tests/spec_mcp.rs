#![cfg(all(feature = "spec", feature = "server", feature = "api"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
//! End-to-end integration tests for Phase R2:
//! - `.mcp.json` auto-detection in `load_from_directory` + `tools/list` +
//!   `tools/call` (CRUD + deterministic `outputSchema` synthesis) +
//!   `resources/read` (static + entity-bound RFC 6570 URI template) +
//!   `prompts/get` (rendering + required-arg `-32602`)
//! - Official MCP Registry `server.json` auto-detection, parsing & mounting
//! - Shared `World` cross-protocol test: `serve: rest` (OpenAPI) +
//!   `serve: mcp` (projected from the exact same OpenAPI spec!) on one server
//! - Strict `inputSchema` validation (`-32602` with RFC 6901 JSON Pointer
//!   `/quantity`) + `Warn` mode recording into `/__ferrimock/contract/violations`
//! - Higher-priority `match.mcp` override (`times: 1`) layering cleanly over
//!   schema-backed `serve: mcp` + per-tool `coverage()` & `verify()`

use std::sync::Arc;

use ferrimock::api::{MockApiConfig, MockApiState, create_mock_router};
use ferrimock::engine::{Expected, MockMatcher, MockRegistry};
use ferrimock::server::MockState;
use ferrimock::spec::validate::CONTRACT_WARNINGS_HEADER;
use http::StatusCode;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::{RwLock, oneshot};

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

async fn start_server_from_dir(dir: &std::path::Path) -> TestServer {
    let registry = MockRegistry::isolated();
    registry
        .load_from_directory(dir)
        .await
        .expect("load directory");
    start_server_with_registry(registry).await
}

async fn start_server_with_registry(registry: MockRegistry) -> TestServer {
    let matcher = MockMatcher::new(registry.clone());
    let api_state = MockApiState {
        mock: MockState {
            mock_registry: Arc::new(registry.clone()),
            mock_matcher: Arc::new(matcher.clone()),
            mock_recorder: Arc::new(RwLock::new(None)),
        },
        config: Arc::new(MockApiConfig {
            collections_dir: None,
            recordings_dir: None,
            recording_enabled: false,
        }),
    };

    let api_router = create_mock_router().with_state(api_state);

    let app = api_router.fallback(axum::routing::any(
        move |req: axum::extract::Request| {
            let matcher = matcher.clone();
            async move { ferrimock::services::serve::handle_request(&matcher, req).await }
        },
    ));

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

async fn mcp_initialize(client: &reqwest::Client, mcp_url: &str) -> (String, Value) {
    let resp = client
        .post(mcp_url)
        .header("accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "spec-mcp-test", "version": "1.0.0" }
            }
        }))
        .send()
        .await
        .expect("initialize request");
    assert_eq!(resp.status(), StatusCode::OK);
    let sid = resp
        .headers()
        .get("mcp-session-id")
        .expect("mcp-session-id header")
        .to_str()
        .unwrap()
        .to_string();
    let body: Value = resp.json().await.expect("initialize json");
    (sid, body)
}

async fn mcp_rpc(
    client: &reqwest::Client,
    mcp_url: &str,
    session_id: &str,
    id: u64,
    method: &str,
    params: Value,
) -> (reqwest::header::HeaderMap, Value) {
    let resp = client
        .post(mcp_url)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-session-id", session_id)
        .header("mcp-protocol-version", "2025-11-25")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .send()
        .await
        .expect("mcp rpc request");
    assert_eq!(resp.status(), StatusCode::OK);
    let headers = resp.headers().clone();
    let body: Value = resp.json().await.expect("mcp rpc json");
    (headers, body)
}

// ---------------------------------------------------------------------------
// 1. `.mcp.json` auto-detection in `load_from_directory` + full capability
//    lifecycle (`tools/list`, `tools/call` CRUD + deterministic synthesis,
//    `resources/read` static & entity-bound template, `prompts/get`)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn mcp_json_autodetect_tools_resources_and_prompts() {
    let tmp = TempDir::new().unwrap();

    // Drop `ops.mcp.json` directly into the mocks directory (no `world.schemas` needed!).
    let ops_manifest = json!({
        "protocolVersion": "2025-11-25",
        "serverInfo": { "name": "ops-mcp-server", "version": "2.1.0" },
        "instructions": "Operations MCP server",
        "tools": [
            {
                "name": "list_users",
                "description": "List all users",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer", "minimum": 1 }
                    }
                },
                "outputSchema": {
                    "type": "object",
                    "required": ["users", "total"],
                    "properties": {
                        "users": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "title": "User",
                                "required": ["id", "name", "email"],
                                "properties": {
                                    "id": { "type": "string", "format": "uuid" },
                                    "name": { "type": "string" },
                                    "email": { "type": "string", "format": "email" },
                                    "role": { "type": "string", "enum": ["admin", "engineer", "viewer"] }
                                }
                            }
                        },
                        "total": { "type": "integer" }
                    }
                }
            },
            {
                "name": "create_user",
                "description": "Create a user",
                "inputSchema": {
                    "type": "object",
                    "required": ["name", "email"],
                    "properties": {
                        "name": { "type": "string" },
                        "email": { "type": "string", "format": "email" },
                        "role": { "type": "string", "enum": ["admin", "engineer", "viewer"] }
                    }
                },
                "outputSchema": {
                    "type": "object",
                    "title": "User",
                    "required": ["id", "name", "email"],
                    "properties": {
                        "id": { "type": "string" },
                        "name": { "type": "string" },
                        "email": { "type": "string" },
                        "role": { "type": "string" }
                    }
                }
            },
            {
                "name": "get_user",
                "description": "Get one user by id",
                "inputSchema": {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                "outputSchema": {
                    "type": "object",
                    "title": "User",
                    "required": ["id", "name", "email"],
                    "properties": {
                        "id": { "type": "string" },
                        "name": { "type": "string" },
                        "email": { "type": "string" }
                    }
                }
            },
            {
                "name": "calculate_quote",
                "description": "Deterministic non-CRUD pricing tool",
                "inputSchema": {
                    "type": "object",
                    "required": ["sku"],
                    "properties": {
                        "sku": { "type": "string" },
                        "quantity": { "type": "integer" }
                    }
                },
                "outputSchema": {
                    "type": "object",
                    "required": ["quote_id", "currency", "amount"],
                    "properties": {
                        "quote_id": { "type": "string", "format": "uuid" },
                        "currency": { "type": "string", "enum": ["USD", "EUR", "GBP"] },
                        "amount": { "type": "number", "minimum": 10, "maximum": 5000 }
                    }
                }
            }
        ],
        "resources": [
            {
                "uri": "config://cluster/info",
                "name": "cluster_info",
                "description": "Cluster configuration snapshot",
                "mimeType": "application/json"
            }
        ],
        "resourceTemplates": [
            {
                "uriTemplate": "users://{id}",
                "name": "user_record",
                "description": "Live user entity record",
                "mimeType": "application/json"
            },
            {
                "uriTemplate": "logs://service/{name}",
                "name": "service_logs",
                "description": "Recent service logs",
                "mimeType": "text/plain"
            }
        ],
        "prompts": [
            {
                "name": "incident_brief",
                "description": "Summarize an active production incident",
                "arguments": [
                    { "name": "service", "description": "Service name", "required": true },
                    { "name": "severity", "description": "Incident severity", "required": false }
                ]
            }
        ]
    });

    std::fs::write(
        tmp.path().join("ops.mcp.json"),
        serde_json::to_string_pretty(&ops_manifest).unwrap(),
    )
    .unwrap();

    std::fs::write(
        tmp.path().join("mocks.yaml"),
        r"
world:
  seed: 42
  counts:
    User: 4

mocks:
  - id: ops-mcp
    match:
      url: /mcp
    serve:
      protocol: mcp
",
    )
    .unwrap();

    let server = start_server_from_dir(tmp.path()).await;
    let client = reqwest::Client::new();
    let mcp_url = format!("{}/mcp", server.base_url);

    // Initialize and verify serverInfo came from `ops.mcp.json`
    let (sid, init) = mcp_initialize(&client, &mcp_url).await;
    assert_eq!(init["result"]["serverInfo"]["name"], "ops-mcp-server");
    assert_eq!(init["result"]["serverInfo"]["version"], "2.1.0");

    // tools/list returns all 4 tools
    let (_, list_res) = mcp_rpc(&client, &mcp_url, &sid, 2, "tools/list", json!({})).await;
    let tools = list_res["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 4);

    // tools/call list_users returns seeded World users with BOTH structuredContent & text content
    let (_, users_res) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        3,
        "tools/call",
        json!({ "name": "list_users", "arguments": {} }),
    )
    .await;
    let sc = &users_res["result"]["structuredContent"];
    assert_eq!(sc["total"], 4);
    assert_eq!(sc["users"].as_array().unwrap().len(), 4);
    let text_block = users_res["result"]["content"][0]["text"].as_str().unwrap();
    let reparsed: Value = serde_json::from_str(text_block).unwrap();
    assert_eq!(reparsed, *sc);

    // tools/call create_user writes to World -> resources/read users://{id} reads the EXACT created user!
    let (_, created_res) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        4,
        "tools/call",
        json!({
            "name": "create_user",
            "arguments": { "name": "Ada Lovelace", "email": "ada@example.test", "role": "admin" }
        }),
    )
    .await;
    let created_id = created_res["result"]["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        created_res["result"]["structuredContent"]["name"],
        "Ada Lovelace"
    );

    // resources/read static resource
    let (_, static_res) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        5,
        "resources/read",
        json!({ "uri": "config://cluster/info" }),
    )
    .await;
    assert_eq!(
        static_res["result"]["contents"][0]["uri"],
        "config://cluster/info"
    );
    assert_eq!(
        static_res["result"]["contents"][0]["mimeType"],
        "application/json"
    );

    // resources/read entity-bound RFC 6570 template (`users://{id}`)
    let (_, user_res) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        6,
        "resources/read",
        json!({ "uri": format!("users://{created_id}") }),
    )
    .await;
    let user_text = user_res["result"]["contents"][0]["text"].as_str().unwrap();
    let user_json: Value = serde_json::from_str(user_text).unwrap();
    assert_eq!(user_json["id"], created_id);
    assert_eq!(user_json["name"], "Ada Lovelace");
    assert_eq!(user_json["email"], "ada@example.test");

    // resources/read non-entity RFC 6570 template (`logs://service/{name}`)
    let (_, log_res) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        7,
        "resources/read",
        json!({ "uri": "logs://service/payments" }),
    )
    .await;
    let log_text = log_res["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(
        log_text.contains("payments"),
        "template capture should render in resource text: {log_text}"
    );

    // Unclassified tool (`calculate_quote`) synthesizes deterministically for identical args
    let (_, q1) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        8,
        "tools/call",
        json!({ "name": "calculate_quote", "arguments": { "sku": "SKU-99", "quantity": 3 } }),
    )
    .await;
    let (_, q2) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        9,
        "tools/call",
        json!({ "name": "calculate_quote", "arguments": { "quantity": 3, "sku": "SKU-99" } }),
    )
    .await;
    let (_, q3) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        10,
        "tools/call",
        json!({ "name": "calculate_quote", "arguments": { "sku": "SKU-DIFFERENT", "quantity": 3 } }),
    )
    .await;
    assert_eq!(
        q1["result"]["structuredContent"],
        q2["result"]["structuredContent"],
        "canonical args hash must make synthesis deterministic regardless of key order"
    );
    assert_ne!(
        q1["result"]["structuredContent"],
        q3["result"]["structuredContent"],
        "different arguments must synthesize distinct outputs"
    );
    assert!(q1["result"]["structuredContent"]["amount"].is_number());

    // prompts/get: missing required argument returns JSON-RPC -32602
    let (_, missing_prompt) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        11,
        "prompts/get",
        json!({ "name": "incident_brief", "arguments": {} }),
    )
    .await;
    assert_eq!(missing_prompt["error"]["code"], -32602);
    assert_eq!(missing_prompt["error"]["data"]["missing"][0], "service");

    // prompts/get: valid arguments render prompt message
    let (_, ok_prompt) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        12,
        "prompts/get",
        json!({
            "name": "incident_brief",
            "arguments": { "service": "checkout", "severity": "sev1" }
        }),
    )
    .await;
    let msg_text = ok_prompt["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(msg_text.contains("checkout"));
    assert!(msg_text.contains("sev1"));
}

// ---------------------------------------------------------------------------
// 2. Official MCP Registry `server.json` parsing & auto-mounting
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn official_mcp_registry_server_json_autodetects_and_mounts() {
    let tmp = TempDir::new().unwrap();

    let server_json = json!({
        "server": {
            "name": "io.github.ferrimock/registry-demo",
            "version": "0.9.1",
            "description": "Official MCP Registry server.json fixture",
            "remotes": [
                { "type": "streamable-http", "url": "https://mcp.demo.test/mcp" }
            ],
            "tools": [
                {
                    "name": "check_health",
                    "description": "Inspect cluster health",
                    "inputSchema": {
                        "type": "object",
                        "properties": { "region": { "type": "string" } }
                    },
                    "outputSchema": {
                        "type": "object",
                        "required": ["status", "region_code"],
                        "properties": {
                            "status": { "type": "string", "enum": ["healthy", "degraded"] },
                            "region_code": { "type": "string" }
                        }
                    }
                }
            ]
        }
    });

    std::fs::write(
        tmp.path().join("server.json"),
        serde_json::to_string_pretty(&server_json).unwrap(),
    )
    .unwrap();

    std::fs::write(
        tmp.path().join("mocks.yaml"),
        r"
mocks:
  - id: registry-mcp
    match:
      url: /mcp
    serve:
      protocol: mcp
",
    )
    .unwrap();

    let server = start_server_from_dir(tmp.path()).await;
    let client = reqwest::Client::new();
    let mcp_url = format!("{}/mcp", server.base_url);

    let (sid, init) = mcp_initialize(&client, &mcp_url).await;
    assert_eq!(
        init["result"]["serverInfo"]["name"],
        "io.github.ferrimock/registry-demo"
    );
    assert_eq!(init["result"]["serverInfo"]["version"], "0.9.1");

    let (_, tools_list) = mcp_rpc(&client, &mcp_url, &sid, 2, "tools/list", json!({})).await;
    assert_eq!(tools_list["result"]["tools"][0]["name"], "check_health");

    let (_, call) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        3,
        "tools/call",
        json!({ "name": "check_health", "arguments": { "region": "us-east-1" } }),
    )
    .await;
    let status = call["result"]["structuredContent"]["status"]
        .as_str()
        .unwrap();
    assert!(matches!(status, "healthy" | "degraded"));
}

// ---------------------------------------------------------------------------
// 3. Shared `World` cross-protocol test: `serve: rest` (OpenAPI) +
//    `serve: mcp` (projected from the EXACT SAME OpenAPI spec!) on one server
// ---------------------------------------------------------------------------

const ORDERS_OPENAPI: &str = r#"
openapi: 3.0.3
info:
  title: Orders API
  version: "1.0.0"
paths:
  /v1/orders:
    get:
      operationId: listOrders
      summary: List all orders
      parameters:
        - name: limit
          in: query
          schema: { type: integer, minimum: 1, maximum: 100 }
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                type: array
                items:
                  $ref: '#/components/schemas/Order'
    post:
      operationId: createOrder
      summary: Create an order
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: '#/components/schemas/Order'
      responses:
        "201":
          description: created
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Order'
  /v1/orders/{order_id}:
    parameters:
      - name: order_id
        in: path
        required: true
        schema: { type: string }
    get:
      operationId: getOrder
      summary: Fetch one order by id
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Order'
    patch:
      operationId: updateOrder
      summary: Update an order
      requestBody:
        required: true
        content:
          application/json:
            schema:
              type: object
              properties:
                status:
                  type: string
                  enum: [pending, paid, shipped]
                quantity:
                  type: integer
                  minimum: 1
      responses:
        "200":
          description: updated
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Order'
    delete:
      operationId: deleteOrder
      summary: Delete an order
      responses:
        "204":
          description: deleted
components:
  schemas:
    Order:
      type: object
      required: [id, item, quantity]
      properties:
        id:
          type: string
          readOnly: true
        item:
          type: string
          minLength: 1
        quantity:
          type: integer
          minimum: 1
          maximum: 100
        status:
          type: string
          enum: [pending, paid, shipped]
"#;

#[tokio::test(flavor = "multi_thread")]
async fn shared_world_rest_and_projected_mcp_from_same_openapi_spec() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("orders.openapi.yaml"), ORDERS_OPENAPI).unwrap();
    std::fs::write(
        tmp.path().join("mocks.yaml"),
        r"
world:
  seed: 101
  counts:
    Order: 3

mocks:
  - id: orders-rest
    match:
      url: /
    serve:
      protocol: rest
      schema: orders.openapi.yaml

  - id: orders-mcp
    match:
      url: /mcp
    serve:
      protocol: mcp
      schema: orders.openapi.yaml
      behaviour:
        validate: strict
",
    )
    .unwrap();

    let server = start_server_from_dir(tmp.path()).await;
    let client = reqwest::Client::new();
    let mcp_url = format!("{}/mcp", server.base_url);

    // 1. Initialize MCP session and inspect projected tools
    let (sid, _) = mcp_initialize(&client, &mcp_url).await;
    let (_, tools_res) = mcp_rpc(&client, &mcp_url, &sid, 2, "tools/list", json!({})).await;
    let tool_names: Vec<&str> = tools_res["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tool_names.contains(&"create_order"));
    assert!(tool_names.contains(&"get_order"));
    assert!(tool_names.contains(&"list_orders"));
    assert!(tool_names.contains(&"update_order"));
    assert!(tool_names.contains(&"delete_order"));

    // 2. POST /v1/orders via REST
    let create_resp = client
        .post(format!("{}/v1/orders", server.base_url))
        .json(&json!({ "item": "Espresso Machine", "quantity": 2, "status": "pending" }))
        .send()
        .await
        .expect("POST /v1/orders");
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created_order: Value = create_resp.json().await.unwrap();
    let order_id = created_order["id"].as_str().unwrap().to_string();
    assert_eq!(created_order["item"], "Espresso Machine");
    assert_eq!(created_order["quantity"], 2);

    // 3. tools/call `get_order` via MCP IMMEDIATELY sees the exact created order!
    let (_, get_res) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        3,
        "tools/call",
        json!({
            "name": "get_order",
            "arguments": { "order_id": order_id }
        }),
    )
    .await;
    assert_eq!(get_res["result"]["structuredContent"]["id"], order_id);
    assert_eq!(
        get_res["result"]["structuredContent"]["item"],
        "Espresso Machine"
    );
    assert_eq!(get_res["result"]["structuredContent"]["quantity"], 2);

    // 4. tools/call `delete_order` via MCP removes it from the shared World
    let (_, del_res) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        4,
        "tools/call",
        json!({
            "name": "delete_order",
            "arguments": { "order_id": order_id }
        }),
    )
    .await;
    assert_eq!(del_res["result"]["structuredContent"]["deleted"], true);

    // 5. GET /v1/orders/:id via REST now returns 404!
    let after_del = client
        .get(format!("{}/v1/orders/{order_id}", server.base_url))
        .send()
        .await
        .expect("GET deleted order");
    assert_eq!(after_del.status(), StatusCode::NOT_FOUND);

    // 6. Reverse direction: tools/call `create_order` via MCP -> GET /v1/orders/:id via REST!
    let (_, mcp_created) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        5,
        "tools/call",
        json!({
            "name": "create_order",
            "arguments": { "item": "Grinder", "quantity": 5, "status": "paid" }
        }),
    )
    .await;
    let mcp_order_id = mcp_created["result"]["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let rest_get = client
        .get(format!("{}/v1/orders/{mcp_order_id}", server.base_url))
        .send()
        .await
        .expect("GET order created via MCP");
    assert_eq!(rest_get.status(), StatusCode::OK);
    let rest_order: Value = rest_get.json().await.unwrap();
    assert_eq!(rest_order["item"], "Grinder");
    assert_eq!(rest_order["quantity"], 5);
}

// ---------------------------------------------------------------------------
// 4. Strict `inputSchema` validation (-32602 with JSON Pointer `/quantity`)
//    AND `Warn` mode recording into `/__ferrimock/contract/violations`
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn strict_input_schema_validation_and_warn_mode_contract_violations() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("orders.openapi.yaml"), ORDERS_OPENAPI).unwrap();
    std::fs::write(
        tmp.path().join("mocks.yaml"),
        r"
world:
  seed: 7

mocks:
  - id: orders-mcp-strict
    match:
      url: /mcp-strict
    serve:
      protocol: mcp
      schema: orders.openapi.yaml
      behaviour:
        validate: strict

  - id: orders-mcp-warn
    match:
      url: /mcp-warn
    serve:
      protocol: mcp
      schema: orders.openapi.yaml
      behaviour:
        validate: warn
",
    )
    .unwrap();

    let server = start_server_from_dir(tmp.path()).await;
    let client = reqwest::Client::new();

    // A. Strict mode: quantity = 0 violates `minimum: 1` -> JSON-RPC -32602 with pointer `/quantity`
    let strict_url = format!("{}/mcp-strict", server.base_url);
    let (strict_sid, _) = mcp_initialize(&client, &strict_url).await;
    let (_, bad_strict) = mcp_rpc(
        &client,
        &strict_url,
        &strict_sid,
        2,
        "tools/call",
        json!({
            "name": "create_order",
            "arguments": { "item": "Mug", "quantity": 0 }
        }),
    )
    .await;
    assert_eq!(bad_strict["error"]["code"], -32602);
    let violations = bad_strict["error"]["data"]["violations"]
        .as_array()
        .expect("violations array");
    assert!(
        violations
            .iter()
            .any(|v| v["pointer"] == "/quantity" && v["keyword"] == "minimum"),
        "expected /quantity minimum violation, got: {violations:?}"
    );

    // Clear recorded violations before testing Warn mode
    let violations_url = format!("{}/__ferrimock/contract/violations", server.base_url);
    let del_resp = client.delete(&violations_url).send().await.unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);

    // B. Warn mode: invalid `quantity: -5` still executes, attaches warning header, AND records to `/__ferrimock/contract/violations`!
    let warn_url = format!("{}/mcp-warn", server.base_url);
    let (warn_sid, _) = mcp_initialize(&client, &warn_url).await;
    let (warn_headers, warn_body) = mcp_rpc(
        &client,
        &warn_url,
        &warn_sid,
        3,
        "tools/call",
        json!({
            "name": "create_order",
            "arguments": { "item": "Kettle", "quantity": -5 }
        }),
    )
    .await;
    assert!(
        warn_body.get("result").is_some(),
        "warn mode should allow execution to proceed: {warn_body}"
    );
    let warn_hdr = warn_headers
        .get(CONTRACT_WARNINGS_HEADER)
        .expect("X-Ferrimock-Contract-Warnings header")
        .to_str()
        .unwrap();
    assert!(
        warn_hdr.contains("/quantity"),
        "warning header should name /quantity: {warn_hdr}"
    );

    let recorded: Value = client
        .get(&violations_url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(recorded["total"].as_u64().unwrap() >= 1);
    let entry = &recorded["violations"][0];
    assert_eq!(entry["operationId"], "create_order");
    assert_eq!(entry["direction"], "request");
    assert_eq!(entry["errors"][0]["pointer"], "/quantity");
}

// ---------------------------------------------------------------------------
// 5. Higher-priority `match.mcp` override (`times: 1`) layering over
//    schema-backed `serve: mcp` + per-tool `coverage()` & `verify()`
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn match_mcp_override_times_one_falls_through_to_live_world_and_tracks_coverage() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("orders.openapi.yaml"), ORDERS_OPENAPI).unwrap();
    std::fs::write(
        tmp.path().join("mocks.yaml"),
        r#"
world:
  seed: 55
  counts:
    Order: 2

mocks:
  - id: orders-mcp
    match:
      url: /mcp
    serve:
      protocol: mcp
      schema: orders.openapi.yaml

  - id: fail-create-order-once
    times: 1
    match:
      url: /mcp
      mcp:
        tool: create_order
    response:
      mcp:
        is_error: true
        text: "Temporary inventory lock for {{ args.item }}"
"#,
    )
    .unwrap();

    let server = start_server_from_dir(tmp.path()).await;
    let client = reqwest::Client::new();
    let mcp_url = format!("{}/mcp", server.base_url);

    let (sid, _) = mcp_initialize(&client, &mcp_url).await;

    // Call #1 hits the priority-100 `times: 1` override
    let (_, call1) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        2,
        "tools/call",
        json!({
            "name": "create_order",
            "arguments": { "item": "Chemex", "quantity": 1 }
        }),
    )
    .await;
    assert_eq!(call1["result"]["isError"], true);
    assert_eq!(
        call1["result"]["content"][0]["text"],
        "Temporary inventory lock for Chemex"
    );

    // Call #2 falls through to schema-backed `orders-mcp#tool:create_order` on the live World!
    let (_, call2) = mcp_rpc(
        &client,
        &mcp_url,
        &sid,
        3,
        "tools/call",
        json!({
            "name": "create_order",
            "arguments": { "item": "Chemex", "quantity": 1 }
        }),
    )
    .await;
    assert!(call2["result"].get("isError").is_none());
    assert_eq!(call2["result"]["structuredContent"]["item"], "Chemex");
    let created_id = call2["result"]["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(server.registry.world().get("Order", &created_id).is_some());

    // Per-tool verify() and coverage()
    server
        .registry
        .verify("fail-create-order-once", Expected::Exactly(1))
        .expect("override fired once");
    server
        .registry
        .verify("orders-mcp#tool:create_order", Expected::Exactly(1))
        .expect("base schema tool fired once");
    server
        .registry
        .verify("orders-mcp#tool:delete_order", Expected::Never)
        .expect("unused tool never fired");

    let cov = server.registry.coverage();
    assert!(
        cov.served
            .iter()
            .any(|m| m.mock_id == "orders-mcp#tool:create_order" && m.count == 1)
    );
    assert!(
        cov.unused
            .iter()
            .any(|m| m.mock_id == "orders-mcp#tool:delete_order")
    );
}
