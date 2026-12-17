#![cfg(all(feature = "server", feature = "api"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
//! Wave 4 Workstream E.2 integration tests:
//! - Declarative YAML guards (`body_json.qty <= 10`) and callback `GuardFn`s (fail-closed)
//! - HTTP 409 Conflict branching on `NoEdge` and `Refused` (never HTTP 500) + `on_conflict` override
//! - `/__ferrimock/machines` management API CRUD, fire, 409, force-set, reset, and coverage
//! - QuickJS `machine` global (`state`, `can`, `fire`, `set`, `guard`, `reset`, `coverage`)
//! - Public `ferrimock::scripting::{drain_registered_mocks, clear_registered_mocks}` embedder bridge

use axum::routing::any;
use ferrimock::api::{MockApiConfig, MockApiState, create_mock_router};
use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::server::MockState;
use serde_json::Value as JsonValue;
use std::sync::Arc;

struct TestServer {
    base_url: String,
    registry: Arc<MockRegistry>,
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
        let app = create_mock_router()
            .with_state(api_state)
            .fallback(any(move |req: axum::extract::Request| {
                let m = fallback_matcher.clone();
                async move { ferrimock::services::serve::handle_request(&m, req).await }
            }));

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
            shutdown_tx: Some(shutdown_tx),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

const GUARDED_ORDER_YAML: &str = r#"
machines:
  order:
    guards:
      has_stock: "body_json.qty <= 10"
    states:
      - name: created
        on:
          pay: { target: paid, guard: has_stock }
          cancel: cancelled
      - name: paid
        on:
          ship: shipped
          refund: created
      - name: shipped
        on:
          deliver: delivered
      - name: delivered
      - name: cancelled

mocks:
  - id: get-order
    match: { GET: "/api/orders/:id" }
    when: { machine: order, key: "{{ captures.id }}" }
    states:
      created: { status: 200, json: { state: "created" } }
      paid: { status: 200, json: { state: "paid" } }
      shipped: { status: 200, json: { state: "shipped" } }
      delivered: { status: 200, json: { state: "delivered" } }
      cancelled: { status: 200, json: { state: "cancelled" } }

  - id: pay-order
    match: { POST: "/api/orders/:id/pay" }
    fire: { machine: order, key: "{{ captures.id }}", event: pay }
    response:
      template: '{"ok": true, "state": "{{ _fired }}"}'

  - id: ship-order
    match: { POST: "/api/orders/:id/ship" }
    fire: { machine: order, key: "{{ captures.id }}", event: ship }
    response:
      template: '{"ok": true, "state": "{{ _fired }}"}'
"#;

#[tokio::test]
async fn declarative_yaml_guard_409_refusal_then_200_then_409_no_edge() {
    let server = TestServer::start_yaml(GUARDED_ORDER_YAML).await;
    let client = reqwest::Client::new();

    // 1. Invalid payload (qty=25 > 10) -> HTTP 409 Conflict with guard: "has_stock"
    let resp = client
        .post(server.url("/api/orders/o1/pay"))
        .json(&serde_json::json!({ "qty": 25 }))
        .send()
        .await
        .expect("POST pay invalid qty");
    assert_eq!(resp.status(), 409, "failing guard must return 409, not 500");
    let body: JsonValue = resp.json().await.expect("409 JSON body");
    assert_eq!(body["machine"], "order");
    assert_eq!(body["event"], "pay");
    assert_eq!(body["from"], "created");
    assert_eq!(body["reason"], "refused");
    assert_eq!(body["guard"], "has_stock");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("has_stock")),
        "error message names guard: {body}"
    );

    // Instance did NOT advance on refused guard.
    let get_resp: JsonValue = client
        .get(server.url("/api/orders/o1"))
        .send()
        .await
        .expect("GET order")
        .json()
        .await
        .expect("GET json");
    assert_eq!(get_resp["state"], "created");

    // 2. Valid payload (qty=5 <= 10) -> HTTP 200 OK, transitions to `paid`.
    let resp = client
        .post(server.url("/api/orders/o1/pay"))
        .json(&serde_json::json!({ "qty": 5 }))
        .send()
        .await
        .expect("POST pay valid qty");
    assert_eq!(resp.status(), 200);
    let body: JsonValue = resp.json().await.expect("200 JSON body");
    assert_eq!(body["ok"], true);
    assert_eq!(body["state"], "paid");

    // 3. Firing `pay` again from `paid` -> NoEdge -> HTTP 409 Conflict with `allowed` events.
    let resp = client
        .post(server.url("/api/orders/o1/pay"))
        .json(&serde_json::json!({ "qty": 2 }))
        .send()
        .await
        .expect("POST pay twice");
    assert_eq!(resp.status(), 409);
    let body: JsonValue = resp.json().await.expect("409 no_edge JSON");
    assert_eq!(body["reason"], "no_edge");
    assert_eq!(body["from"], "paid");
    assert!(body["guard"].is_null(), "no_edge has null guard: {body}");
    let allowed: Vec<&str> = body["allowed"]
        .as_array()
        .expect("allowed array")
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    assert!(allowed.contains(&"ship"), "allowed={allowed:?}");
    assert!(allowed.contains(&"refund"), "allowed={allowed:?}");
}

#[tokio::test]
async fn unregistered_guard_fails_closed_until_callback_guard_registered() {
    let yaml = r#"
machines:
  vault:
    states:
      - name: locked
        on:
          unlock: { target: open, guard: has_clearance }
      - name: open

mocks:
  - id: unlock-vault
    match: { POST: "/api/vault/:id/unlock" }
    fire: { machine: vault, key: "{{ captures.id }}", event: unlock }
    response:
      template: '{"state": "{{ _fired }}"}'
"#;
    let server = TestServer::start_yaml(yaml).await;
    let client = reqwest::Client::new();

    // Unregistered guard MUST fail closed (409 Conflict).
    let resp = client
        .post(server.url("/api/vault/v1/unlock"))
        .header("x-role", "admin")
        .send()
        .await
        .expect("POST unlock before guard registered");
    assert_eq!(resp.status(), 409);
    let body: JsonValue = resp.json().await.expect("409 json");
    assert_eq!(body["reason"], "refused");
    assert_eq!(body["guard"], "has_clearance");

    // Register a Rust callback GuardFn inspecting both key and live request header.
    server.registry.machines().register_guard(
        "vault",
        "has_clearance",
        Arc::new(|key, ctx| {
            let role_ok = ctx.is_some_and(|req| {
                req.headers
                    .get("x-role")
                    .is_some_and(|role| role == "admin")
            });
            key == "v1" && role_ok
        }),
    );

    // Wrong header -> still refused.
    let resp = client
        .post(server.url("/api/vault/v1/unlock"))
        .header("x-role", "guest")
        .send()
        .await
        .expect("POST unlock guest");
    assert_eq!(resp.status(), 409);

    // Correct header + key -> allowed!
    let resp = client
        .post(server.url("/api/vault/v1/unlock"))
        .header("x-role", "admin")
        .send()
        .await
        .expect("POST unlock admin");
    assert_eq!(resp.status(), 200);
    let body: JsonValue = resp.json().await.expect("200 json");
    assert_eq!(body["state"], "open");
}

#[tokio::test]
async fn custom_on_conflict_response_override() {
    let yaml = r#"
machines:
  cart:
    guards:
      non_empty: "body_json.items | length > 0"
    states:
      - name: browsing
        on:
          checkout: { target: checked_out, guard: non_empty }
      - name: checked_out

mocks:
  - id: checkout-custom-status
    match: { POST: "/api/cart/:id/checkout" }
    fire: { machine: cart, key: "{{ captures.id }}", event: checkout }
    response:
      status: 201
      template: '{"status": "{{ _fired }}"}'
    on_conflict:
      status: 422
      headers:
        x-conflict-source: custom-handler
      template: '{"code": "CHECKOUT_DENIED", "from": "{{ _fired.from }}", "why": "{{ _fired.status }}"}'

  - id: checkout-default-409-status
    match: { POST: "/api/cart-default/:id/checkout" }
    fire: { machine: cart, key: "{{ captures.id }}", event: checkout }
    response:
      json: { ok: true }
    on_conflict:
      json: { customConflict: true }
"#;
    let server = TestServer::start_yaml(yaml).await;
    let client = reqwest::Client::new();

    // Custom status 422 + custom headers + template accessing `_fired`.
    let resp = client
        .post(server.url("/api/cart/c1/checkout"))
        .json(&serde_json::json!({ "items": [] }))
        .send()
        .await
        .expect("POST checkout empty");
    assert_eq!(resp.status(), 422);
    assert_eq!(
        resp.headers()
            .get("x-conflict-source")
            .and_then(|v| v.to_str().ok()),
        Some("custom-handler")
    );
    let body: JsonValue = resp.json().await.expect("422 json");
    assert_eq!(body["code"], "CHECKOUT_DENIED");
    assert_eq!(body["from"], "browsing");
    assert_eq!(body["why"], "refused");

    // `on_conflict` without explicit `status:` defaults to HTTP 409.
    let resp = client
        .post(server.url("/api/cart-default/c2/checkout"))
        .json(&serde_json::json!({ "items": [] }))
        .send()
        .await
        .expect("POST checkout default status");
    assert_eq!(resp.status(), 409);
    let body: JsonValue = resp.json().await.expect("409 json");
    assert_eq!(body["customConflict"], true);

    // Valid checkout succeeds with 201.
    let resp = client
        .post(server.url("/api/cart/c1/checkout"))
        .json(&serde_json::json!({ "items": ["widget"] }))
        .send()
        .await
        .expect("POST checkout valid");
    assert_eq!(resp.status(), 201);
    let body: JsonValue = resp.json().await.expect("201 json");
    assert_eq!(body["status"], "checked_out");
}

#[tokio::test]
async fn management_api_machines_crud_fire_force_set_reset_and_coverage() {
    let yaml = r"
machines:
  order:
    states:
      - name: created
        on: { pay: paid, cancel: cancelled }
      - name: paid
        on: { ship: shipped }
      - name: shipped
        on: { deliver: delivered }
      - name: delivered
      - name: cancelled
";
    let server = TestServer::start_yaml(yaml).await;
    let client = reqwest::Client::new();

    // 1. GET /__ferrimock/machines
    let list_resp = client
        .get(server.url("/__ferrimock/machines"))
        .send()
        .await
        .expect("GET /__ferrimock/machines");
    assert_eq!(list_resp.status(), 200);
    let list_json: JsonValue = list_resp.json().await.expect("list json");
    assert_eq!(list_json["machines"].as_array().unwrap().len(), 1);
    assert_eq!(list_json["machines"][0]["name"], "order");
    assert_eq!(list_json["machines"][0]["initial"], "created");
    assert!(
        list_json["coverage"]["unreachedStates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "order.paid")
    );

    // 2. GET /__ferrimock/machines/{name} (found and 404)
    let detail_resp = client
        .get(server.url("/__ferrimock/machines/order"))
        .send()
        .await
        .expect("GET machine detail");
    assert_eq!(detail_resp.status(), 200);
    let detail_json: JsonValue = detail_resp.json().await.expect("detail json");
    assert_eq!(detail_json["name"], "order");
    assert_eq!(detail_json["states"].as_array().unwrap().len(), 5);

    let missing_resp = client
        .get(server.url("/__ferrimock/machines/does-not-exist"))
        .send()
        .await
        .expect("GET unknown machine");
    assert_eq!(missing_resp.status(), 404);

    // 3. GET /__ferrimock/machines/{name}/{key}
    let inst_resp = client
        .get(server.url("/__ferrimock/machines/order/ord-42"))
        .send()
        .await
        .expect("GET instance");
    assert_eq!(inst_resp.status(), 200);
    let inst_json: JsonValue = inst_resp.json().await.expect("instance json");
    assert_eq!(inst_json["machine"], "order");
    assert_eq!(inst_json["key"], "ord-42");
    assert_eq!(inst_json["state"], "created");
    assert!(inst_json["sinceMs"].as_u64().unwrap_or(0) > 0);
    let allowed: Vec<&str> = inst_json["allowedEvents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    assert!(allowed.contains(&"pay"));
    assert!(allowed.contains(&"cancel"));

    // 4. POST /__ferrimock/machines/{name}/{key}/fire — invalid transition -> 409
    let conflict_resp = client
        .post(server.url("/__ferrimock/machines/order/ord-42/fire"))
        .json(&serde_json::json!({ "event": "deliver" }))
        .send()
        .await
        .expect("POST invalid fire");
    assert_eq!(conflict_resp.status(), 409);
    let conflict_json: JsonValue = conflict_resp.json().await.expect("conflict json");
    assert_eq!(conflict_json["from"], "created");
    assert_eq!(conflict_json["reason"], "no_edge");
    assert!(conflict_json["guard"].is_null());
    assert!(
        conflict_json["allowed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "pay")
    );

    // 5. POST /__ferrimock/machines/{name}/{key}/fire — valid transition -> 200
    let ok_fire = client
        .post(server.url("/__ferrimock/machines/order/ord-42/fire"))
        .json(&serde_json::json!({ "event": "pay" }))
        .send()
        .await
        .expect("POST valid fire");
    assert_eq!(ok_fire.status(), 200);
    let ok_json: JsonValue = ok_fire.json().await.expect("fire ok json");
    assert_eq!(ok_json["from"], "created");
    assert_eq!(ok_json["to"], "paid");

    // 6. PUT /__ferrimock/machines/{name}/{key} — force-set valid (200) and invalid (400)
    let force_ok = client
        .put(server.url("/__ferrimock/machines/order/ord-42"))
        .json(&serde_json::json!({ "state": "shipped" }))
        .send()
        .await
        .expect("PUT force valid");
    assert_eq!(force_ok.status(), 200);
    let force_json: JsonValue = force_ok.json().await.expect("force json");
    assert_eq!(force_json["state"], "shipped");
    assert_eq!(force_json["allowedEvents"], serde_json::json!(["deliver"]));

    let force_bad = client
        .put(server.url("/__ferrimock/machines/order/ord-42"))
        .json(&serde_json::json!({ "state": "nonexistent_state" }))
        .send()
        .await
        .expect("PUT force invalid");
    assert_eq!(force_bad.status(), 400);

    // Coverage reflects reached states and taken edges.
    let mid_list: JsonValue = client
        .get(server.url("/__ferrimock/machines"))
        .send()
        .await
        .expect("GET machines after transitions")
        .json()
        .await
        .expect("mid list json");
    assert_eq!(mid_list["machines"][0]["instanceCount"], 1);
    assert!(
        mid_list["coverage"]["reachedStates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "order.shipped")
    );
    assert!(
        mid_list["coverage"]["takenEdges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "order.created --pay->")
    );

    // 7. POST /__ferrimock/machines/reset -> resets all instances and coverage
    let reset_resp = client
        .post(server.url("/__ferrimock/machines/reset"))
        .send()
        .await
        .expect("POST reset");
    assert_eq!(reset_resp.status(), 200);

    let after_reset: JsonValue = client
        .get(server.url("/__ferrimock/machines"))
        .send()
        .await
        .expect("GET machines after reset")
        .json()
        .await
        .expect("after reset json");
    assert_eq!(after_reset["machines"][0]["instanceCount"], 0);
    assert!(
        after_reset["coverage"]["takenEdges"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let inst_after: JsonValue = client
        .get(server.url("/__ferrimock/machines/order/ord-42"))
        .send()
        .await
        .expect("GET instance after reset")
        .json()
        .await
        .expect("inst after json");
    assert_eq!(inst_after["state"], "created");
}

#[cfg(feature = "scripting")]
#[tokio::test]
async fn quickjs_machine_global_exercises_state_can_fire_set_guard_reset_coverage() {
    use ferrijs::{Permissions, Runtime, vm_with};
    use ferrimock::scripting::{FerrimockExtension, bind_machines};

    let registry = Arc::new(MockRegistry::isolated());
    registry
        .load_yaml_str(
            r"
machines:
  gate:
    states:
      - name: shut
        on:
          open: { target: wide, guard: key_allowed }
      - name: wide
        on:
          close: shut
",
        )
        .await
        .expect("load machine yaml");

    let rt = Runtime::builder()
        .permissions(Permissions::none())
        .without_fetch()
        .extension(FerrimockExtension)
        .build()
        .await
        .expect("build ferrijs runtime");

    let vm = rt.handle();
    let machines = Arc::clone(registry.machines());

    let summary: String = vm_with!(vm => |ctx| {
        bind_machines(&ctx, machines);
        let res: String = ctx
            .eval(
                r#"
                (function () {
                    const before = machine.state("gate", "g1");
                    // Unregistered guard fails closed
                    const refused = machine.fire("gate", "open", "g1");
                    if (refused.ok || refused.status !== "refused" || refused.guard !== "key_allowed") {
                        throw new Error("expected fail-closed refusal: " + JSON.stringify(refused));
                    }

                    // Register a JS callback guard (executes synchronously with closure state)
                    let allow = false;
                    machine.guard("gate", "key_allowed", (key) => allow && key === "g1");
                    if (machine.can("gate", "open", "g1")) {
                        throw new Error("expected can() to be false when allow=false");
                    }

                    allow = true;
                    if (!machine.can("gate", "open", "g1")) {
                        throw new Error("expected can() to be true when allow=true");
                    }

                    const moved = machine.fire("gate", "open", "g1");
                    if (!moved.ok || moved.from !== "shut" || moved.to !== "wide") {
                        throw new Error("expected moved: " + JSON.stringify(moved));
                    }

                    // Register declarative expression guard and test on another key
                    machine.guard("gate", "key_allowed", "key == 'vip'");
                    const exprRefused = machine.fire("gate", "open", "regular");
                    const exprMoved = machine.fire("gate", "open", "vip");
                    if (exprRefused.ok || !exprMoved.ok) {
                        throw new Error("expr guard mismatch");
                    }

                    // Force-set + coverage + reset
                    machine.set("gate", "g1", "shut");
                    const afterSet = machine.state("gate", "g1");
                    const cov = machine.coverage();
                    machine.reset();
                    const afterReset = machine.state("gate", "vip");

                    return JSON.stringify({
                        before,
                        afterSet,
                        afterReset,
                        takenCount: cov.takenEdges.length,
                        unknownState: machine.state("no_such_machine") === undefined,
                    });
                })()
                "#,
            )
            .expect("eval QuickJS machine test");
        res
    })
    .await
    .expect("vm_with");

    let parsed: JsonValue = serde_json::from_str(&summary).expect("parse JS result");
    assert_eq!(parsed["before"], "shut");
    assert_eq!(parsed["afterSet"], "shut");
    assert_eq!(parsed["afterReset"], "shut");
    assert!(parsed["takenCount"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(parsed["unknownState"], true);
}

#[cfg(feature = "scripting")]
#[tokio::test]
async fn embedder_bridge_drain_and_clear_registered_mocks_in_standalone_ferrijs_runtime() {
    use ferrijs::{Permissions, Runtime, vm_with};
    use ferrimock::scripting::{
        FerrimockExtension, clear_registered_mocks, drain_registered_mocks,
    };

    let registry = Arc::new(MockRegistry::isolated());
    registry
        .load_yaml_str(
            r"
machines:
  order:
    states:
      - name: created
        on: { pay: paid }
      - name: paid
",
        )
        .await
        .expect("load machine yaml");

    let rt = Runtime::builder()
        .permissions(Permissions::none())
        .without_fetch()
        .extension(FerrimockExtension)
        .build()
        .await
        .expect("build standalone ferrijs runtime");

    let vm = rt.handle();
    let drain_vm = vm.clone();
    let drain_registry = Arc::clone(&registry);

    let drained_count: usize = vm_with!(vm => |ctx| {
        ctx.eval::<(), _>(
            r"
            http.get('/api/embed/orders/:id', ({ params }) => {
                return HttpResponse.json({
                    id: params.id,
                    state: machine.state('order', params.id),
                });
            });

            http.post('/api/embed/orders/:id/pay', ({ params }) => {
                const res = machine.fire('order', 'pay', params.id);
                return HttpResponse.json(res, { status: res.ok ? 200 : 409 });
            });

            graphql.query('GetEmbeddedOrder', ({ variables }) => {
                return HttpResponse.json({
                    data: {
                        order: {
                            id: variables.id,
                            state: machine.state('order', variables.id),
                        }
                    }
                });
            });
            ",
        )
        .expect("register MSW handlers in standalone runtime");

        drain_registered_mocks(&ctx, drain_vm, &drain_registry).expect("drain mocks")
    })
    .await
    .expect("vm_with drain");

    assert_eq!(drained_count, 3, "drained 2 http + 1 graphql handler");

    // Mount the live MockRegistry on a real HTTP server and exercise every drained mock!
    let server = TestServer::start_with_registry(Arc::clone(&registry)).await;
    let client = reqwest::Client::new();

    // 1. GET /api/embed/orders/99 -> state: "created"
    let get_resp: JsonValue = client
        .get(server.url("/api/embed/orders/99"))
        .send()
        .await
        .expect("GET embedded order")
        .json()
        .await
        .expect("GET json");
    assert_eq!(get_resp["id"], "99");
    assert_eq!(get_resp["state"], "created");

    // 2. POST /api/embed/orders/99/pay -> 200 moved created -> paid
    let pay_resp = client
        .post(server.url("/api/embed/orders/99/pay"))
        .send()
        .await
        .expect("POST pay embedded order");
    assert_eq!(pay_resp.status(), 200);
    let pay_json: JsonValue = pay_resp.json().await.expect("pay json");
    assert_eq!(pay_json["ok"], true);
    assert_eq!(pay_json["to"], "paid");

    // 3. POST /api/embed/orders/99/pay again -> 409 no_edge
    let pay_again = client
        .post(server.url("/api/embed/orders/99/pay"))
        .send()
        .await
        .expect("POST pay again");
    assert_eq!(pay_again.status(), 409);

    // 4. GraphQL query GetEmbeddedOrder sees the updated machine state ("paid")!
    let gql_resp: JsonValue = client
        .post(server.url("/graphql"))
        .json(&serde_json::json!({
            "operationName": "GetEmbeddedOrder",
            "query": "query GetEmbeddedOrder($id: ID!) { order(id: $id) { id state } }",
            "variables": { "id": "99" }
        }))
        .send()
        .await
        .expect("POST graphql")
        .json()
        .await
        .expect("gql json");
    assert_eq!(gql_resp["data"]["order"]["id"], "99");
    assert_eq!(gql_resp["data"]["order"]["state"], "paid");

    // 5. Register another handler, clear_registered_mocks, then verify drain returns 0.
    let clear_vm = rt.handle();
    let clear_reg = Arc::clone(&registry);
    let drained_after_clear: usize = vm_with!(vm => |ctx| {
        ctx.eval::<(), _>(
            r"
            http.get('/api/embed/discarded', () => HttpResponse.json({ discarded: true }));
            ",
        )
        .expect("register discarded handler");
        clear_registered_mocks(&ctx).expect("clear mocks");
        drain_registered_mocks(&ctx, clear_vm, &clear_reg).expect("drain after clear")
    })
    .await
    .expect("vm_with clear");
    assert_eq!(drained_after_clear, 0);
}
