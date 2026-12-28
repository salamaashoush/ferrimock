//! The format of a mock: one way to say each thing.

#![cfg(all(feature = "server", feature = "spec"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::time::{Duration, Instant};

use axum::body::Body as HttpBody;
use ferrimock::config::{Body, MockCollectionConfig, MockConfig};
use ferrimock::engine::{MockMatcher, MockRegistry};
use futures_util::StreamExt as _;
use http::Request;

fn mock(yaml: &str) -> MockConfig {
    let mut read = MockCollectionConfig::from_yaml(&format!("mocks: [{yaml}]")).unwrap();
    read.mocks.pop().unwrap()
}

fn mistake(yaml: &str) -> String {
    let read = MockCollectionConfig::from_yaml(&format!("mocks: [{yaml}]"));
    read.expect_err(yaml).to_string()
}

async fn load(yaml: &str) -> MockMatcher {
    let registry = MockRegistry::isolated();
    registry.load_yaml_str(yaml).await.unwrap();
    MockMatcher::new(registry)
}

async fn ask(api: &MockMatcher, method: &str, url: &str, body: &str) -> (u16, String) {
    let request = Request::builder().method(method).uri(url);
    let request = request.header("content-type", "application/json");
    let request = request.body(HttpBody::from(body.to_string())).unwrap();
    let answer = ferrimock::services::serve::handle_request(api, request).await;
    let status = answer.status().as_u16();
    let body = axum::body::to_bytes(answer.into_body(), 100_000)
        .await
        .unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

#[test]
fn a_match_is_a_line_or_a_mapping() {
    let line = mock("{ id: a, match: 'GET /users/:id', response: { text: x } }");
    let whole = mock("{ id: a, match: { method: GET, url: '/users/:id' }, response: { text: x } }");
    let any = mock("{ id: a, match: /users, response: { text: x } }");
    let many =
        mock("{ id: a, match: { method: [GET, HEAD], url: [/a, /b] }, response: { text: x } }");
    let of = |mock: &MockConfig| {
        let held = mock.match_config.clone().unwrap();
        (held.methods, held.urls)
    };
    assert_eq!(of(&line), of(&whole));
    assert_eq!(of(&any), (vec![], vec!["/users".to_string()]));
    assert_eq!(of(&many).0, ["GET", "HEAD"]);
    assert_eq!(of(&many).1, ["/a", "/b"]);
    assert!(mistake("{ id: a, match: users }").contains("is no request"));
    // It is written the short way where that says it all.
    let written = ferrimock::yaml::to_string(&whole).unwrap();
    assert!(written.contains("match: GET /users/:id"), "{written}");
}

#[test]
fn a_response_has_one_body() {
    let said = mistake("{ id: a, match: GET /a, response: { text: x, json: { b: 1 } } }");
    assert!(said.contains("text and json"), "{said}");
    let nothing = mock("{ id: a, match: GET /a, response: { json: null } }");
    let body = nothing.response_config.unwrap().body;
    assert!(matches!(body, Body::Json(value) if value.is_null()));
}

#[test]
fn what_is_read_is_written_the_same() {
    let examples = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../mocks/examples");
    let mut folders = vec![examples];
    let mut seen = 0;
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "yaml")
            {
                let text = std::fs::read_to_string(&path).unwrap();
                let Ok(read) = MockCollectionConfig::from_yaml(&text) else {
                    continue;
                };
                let once = serde_json::to_value(&read).unwrap();
                let yaml = ferrimock::yaml::to_string(&read).unwrap();
                let again = MockCollectionConfig::from_yaml(&yaml).unwrap();
                assert_eq!(
                    serde_json::to_value(&again).unwrap(),
                    once,
                    "{}",
                    path.display()
                );
                seen += read.mocks.len();
            }
        }
    }
    assert!(seen > 40, "{seen}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_is_sent_piece_by_piece() {
    let api = load(
        "
mocks:
  - id: rows
    match: GET /rows/:id
    response:
      status: 202
      headers: { content-type: application/x-ndjson }
      stream:
        - json: { row: 1 }
        - { delay: 120ms, template: '{{ captures.id }};' }
        - delay: 60ms
        - { delay: 60ms, text: end }
        - base64: IQ==
",
    )
    .await;
    let began = Instant::now();
    let request = Request::get("/rows/7").body(HttpBody::empty()).unwrap();
    let answer = ferrimock::services::serve::handle_request(&api, request).await;
    assert_eq!(answer.status(), 202);
    assert_eq!(answer.headers()["content-type"], "application/x-ndjson");
    let mut pieces = answer.into_body().into_data_stream();
    assert_eq!(pieces.next().await.unwrap().unwrap(), "{\"row\":1}\n");
    assert!(
        began.elapsed() < Duration::from_millis(100),
        "{:?}",
        began.elapsed()
    );
    let mut rest = Vec::new();
    while let Some(piece) = pieces.next().await {
        rest.extend(piece.unwrap());
    }
    assert_eq!(rest, b"7;end!");
    assert!(began.elapsed() >= Duration::from_millis(240));

    for (piece, why) in [
        ("{ text: a, json: 1 }", "is one of"),
        ("{ base64: '***' }", "base64"),
        ("{}", "empty"),
    ] {
        let mock = mock(&format!(
            "{{ id: a, match: GET /a, response: {{ stream: [{piece}] }} }}"
        ));
        let said = mock.into_mock_definition().await.unwrap_err().to_string();
        assert!(said.contains(why), "{piece}: {said}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_chooses_the_answer() {
    let api = load(
        "
machines:
  order:
    states: [{ name: open, on: { pay: paid } }, { name: paid }]
mocks:
  - id: show
    match: GET /orders/:id
    machine: { name: order, key: '{{ captures.id }}' }
    responses:
      open: { json: { status: open } }
      paid: { status: 203, text: paid }
  - id: pay
    match: POST /orders/:id/pay
    machine: { name: order, key: '{{ captures.id }}', fire: pay }
    response: { json: { ok: true } }
    refused: { status: 422, json: { error: twice } }
",
    )
    .await;
    assert_eq!(
        ask(&api, "GET", "/orders/1", "").await.1,
        r#"{"status":"open"}"#
    );
    assert_eq!(ask(&api, "POST", "/orders/1/pay", "").await.0, 200);
    assert_eq!(
        ask(&api, "GET", "/orders/1", "").await,
        (203, "paid".to_string())
    );
    let refused = ask(&api, "POST", "/orders/1/pay", "").await;
    assert_eq!(refused, (422, r#"{"error":"twice"}"#.to_string()));
    assert_eq!(
        ask(&api, "GET", "/orders/2", "").await.0,
        200,
        "another order"
    );

    for (yaml, why) in [
        (
            "{ id: a, match: GET /a, responses: { open: { text: x } } }",
            "say which",
        ),
        (
            "{ id: a, match: GET /a, machine: { name: order } }",
            "changes nothing",
        ),
        (
            "{ id: a, match: GET /a, machine: { name: order }, responses: { open: { text: x } }, refused: { text: y } }",
            "none is fired",
        ),
    ] {
        let collection = MockCollectionConfig {
            mocks: vec![mock(yaml)],
            ..MockCollectionConfig::default()
        };
        let said = collection
            .into_mock_definitions()
            .await
            .unwrap_err()
            .to_string();
        assert!(said.contains(why), "{yaml}: {said}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_type_is_served_in_a_file_as_in_a_script() {
    let api = load(
        "
world:
  types:
    Customer: { id: integer, name: string }
    Order: { id: integer, status: [open, paid], customer: 'Customer(id, name)', approved_by: 'string?' }
  relations: { Order.approved_by: Customer }
  records:
    Customer: [{ id: 7, name: Ada }]
    Order: [{ id: 1, status: open, customer: 7, approved_by: 7 }]
  states: { Order.status: { open: { pay: paid }, paid: {} } }
mocks:
  - id: orders
    serve: Order
    at: /v1/orders
    only: [list, get, update]
    list: { answer: { data: 'Order(id, status)[]', total: integer }, query: { status: string } }
    errors: { 404: { error: not_found } }
  - id: mine
    match: GET /v1/orders/2
    response: { text: mine }
",
    )
    .await;
    let list = r#"{"data":[{"id":1,"status":"open"}],"total":1}"#;
    assert_eq!(
        ask(&api, "GET", "/v1/orders", "").await,
        (200, list.to_string())
    );
    let (_, one) = ask(&api, "GET", "/v1/orders/1", "").await;
    assert!(one.contains(r#""customer":{"id":7,"name":"Ada"}"#), "{one}");
    assert_eq!(ask(&api, "GET", "/v1/orders/2", "").await.1, "mine");
    let missing = ask(&api, "GET", "/v1/orders/9", "").await;
    assert_eq!(missing, (404, r#"{"error":"not_found"}"#.to_string()));
    let paid = r#"{ "status": "paid" }"#;
    assert_eq!(ask(&api, "PATCH", "/v1/orders/1", paid).await.0, 200);
    let open = r#"{ "status": "open" }"#;
    assert_eq!(ask(&api, "PATCH", "/v1/orders/1", open).await.0, 409);
    assert_eq!(ask(&api, "DELETE", "/v1/orders/1", "").await.0, 404);

    assert!(mistake("{ id: a, serve: Order }").contains("add `at:"));
    assert!(mistake("{ id: a, at: /orders, response: { text: x } }").contains("add `serve`"));
}
