//! Records that a world is given, and the pages and errors of what serves them.

#![cfg(feature = "spec")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use ferrimock::core::EntityQuery;
use ferrimock::engine::{MockAction, MockMatcher, MockRegistry};
use ferrimock::types::MockRequest;
use http::{HeaderMap, Method};
use serde_json::{Value as JsonValue, json};
use std::path::Path;

const DOCUMENT: &str = r#"
openapi: 3.1.0
info: { title: Shop, version: "1" }
paths:
  /orders:
    get:
      parameters:
        - { name: limit, in: query, schema: { type: integer, default: 2 } }
        - { name: cursor, in: query, schema: { type: string } }
        - { name: page, in: query, schema: { type: integer } }
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                type: object
                properties:
                  data: { type: array, items: { $ref: '#/components/schemas/Order' } }
                  has_more: { type: boolean }
                  next_cursor: { type: string }
                  next: { type: string }
                  meta:
                    type: object
                    properties:
                      page: { type: integer }
                      total_pages: { type: integer }
                      total: { type: integer }
    post:
      requestBody: { content: { application/json: { schema: { type: object } } } }
      responses:
        "201":
          description: made
          content: { application/json: { schema: { $ref: '#/components/schemas/Order' } } }
  /orders/{id}:
    parameters: [{ name: id, in: path, required: true, schema: { type: integer } }]
    get:
      responses:
        "200":
          description: ok
          content: { application/json: { schema: { $ref: '#/components/schemas/Order' } } }
        "404":
          description: none
          content:
            application/json:
              schema:
                type: object
                required: [code, message]
                properties: { code: { type: integer }, message: { type: string } }
    delete:
      responses:
        "204": { description: gone }
        "404":
          description: none
          content: { application/json: { schema: { type: object, example: { oops: none } } } }
  /customers/{id}/orders:
    parameters: [{ name: id, in: path, required: true, schema: { type: integer } }]
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema: { type: array, items: { $ref: '#/components/schemas/Order' } }
  /customers/{id}:
    parameters: [{ name: id, in: path, required: true, schema: { type: integer } }]
    get:
      responses:
        "200":
          description: ok
          content: { application/json: { schema: { $ref: '#/components/schemas/Customer' } } }
components:
  schemas:
    Order:
      type: object
      required: [id, status]
      properties:
        id: { type: integer }
        status: { type: string }
        note: { type: string }
        customer_id: { type: integer }
    Customer:
      type: object
      properties: { id: { type: integer }, name: { type: string } }
"#;

const RECORDS: &str = r#"{
  "Customer": [{ "id": 7, "name": "Ada" }, { "id": 8, "name": "Alan" }],
  "Order": [
    { "id": 1041, "status": "paid", "customer_id": 7 },
    { "id": 1042, "status": "open", "customer_id": 8, "note": "gift" },
    { "id": 1043, "status": "open", "customer_id": 7 },
    { "id": 1044, "customer_id": 7 },
    { "id": 1045, "status": "open", "customer_id": 8 }
  ]
}"#;

const MOCKS: &str = "world: { schemas: [shop.openapi.yaml], records: shop.records.json }\nmocks:\n  - id: shop\n    serve: rest\n    at: https://api.example.com\n";

fn write(dir: &Path, mocks: &str) {
    std::fs::write(dir.join("shop.openapi.yaml"), DOCUMENT).unwrap();
    std::fs::write(dir.join("shop.records.json"), RECORDS).unwrap();
    std::fs::write(dir.join("shop.yaml"), mocks).unwrap();
}

async fn shop(mocks: &str) -> (tempfile::TempDir, MockRegistry) {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), mocks);
    let registry = MockRegistry::isolated();
    registry.load_from_directory(dir.path()).await.unwrap();
    assert!(
        registry.load_issues().is_empty(),
        "{:?}",
        registry.load_issues()
    );
    (dir, registry)
}

async fn ask(
    registry: &MockRegistry,
    method: Method,
    url: &str,
    body: Option<&JsonValue>,
) -> (u16, JsonValue) {
    let matcher = MockMatcher::new(registry.clone());
    let (path, query) = match url.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (url, None),
    };
    let headers = HeaderMap::new();
    let body = body.map(|body| body.to_string().into_bytes());
    let asked = MockRequest::new(&method, path, query, &headers, body.as_deref())
        .with_scheme("https")
        .with_host("api.example.com");
    let Some(MockAction::FullMock(answer)) = matcher.try_match_request(&asked).await else {
        panic!("nothing answers {method} {url}");
    };
    let status = answer.status().as_u16();
    (
        status,
        serde_json::from_slice(answer.body()).unwrap_or(JsonValue::Null),
    )
}

async fn get(registry: &MockRegistry, url: &str) -> (u16, JsonValue) {
    ask(registry, Method::GET, url, None).await
}

#[tokio::test]
async fn a_given_record_is_answered_as_it_was_written() {
    let (_dir, shop) = shop(MOCKS).await;
    assert_eq!(
        get(&shop, "/orders/1041").await,
        (
            200,
            json!({ "id": 1041, "status": "paid", "customer_id": 7 })
        ),
        "a field that was not written down is not made up"
    );
    let (_, incomplete) = get(&shop, "/orders/1044").await;
    assert!(
        incomplete["status"].is_string() && incomplete.get("note").is_none(),
        "one that the schema requires is: {incomplete}"
    );
    let (_, theirs) = get(&shop, "/customers/7/orders").await;
    let ids: Vec<i64> = theirs
        .as_array()
        .unwrap()
        .iter()
        .map(|order| order["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids.len(), 3, "{ids:?}");
    assert!([1041, 1043, 1044].iter().all(|id| ids.contains(id)));
}

#[tokio::test]
async fn a_count_is_of_the_given_records_and_more() {
    let (_dir, registry) = shop(&MOCKS.replace("records:", "counts: { Order: 9 }, records:")).await;
    let world = registry.world();
    assert_eq!(world.store().count("Order"), 9);
    assert_eq!(world.store().count("Customer"), 2);
    let all = world.list("Order", &EntityQuery::default()).unwrap();
    let mut ids: Vec<String> = all.records.iter().map(|r| r["id"].to_string()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 9);
}

#[tokio::test]
async fn a_reset_brings_the_given_records_back() {
    let (_dir, registry) = shop(MOCKS).await;
    let world = registry.world();
    let before = world
        .list("Order", &EntityQuery::default())
        .unwrap()
        .records;
    assert_eq!(world.store().writes(), 0, "they are not writes");
    assert!(world.store().export_delta().is_empty());

    assert_eq!(
        ask(&registry, Method::DELETE, "/orders/1041", None).await.0,
        204
    );
    world
        .update("Order", "1042", json!({ "status": "void" }))
        .unwrap();
    let made = ask(
        &registry,
        Method::POST,
        "/orders",
        Some(&json!({ "status": "new" })),
    )
    .await;
    assert_eq!(made.0, 201);
    assert_eq!(world.store().count("Order"), 5);
    assert_eq!(world.store().export_delta().len(), 3);

    world.rebuild().unwrap();
    assert_eq!(
        world.store().count("Order"),
        5,
        "a rebuild carries the writes"
    );
    assert_eq!(get(&registry, "/orders/1042").await.1["status"], "void");
    assert_eq!(get(&registry, "/orders/1041").await.0, 404);

    world.reset();
    let after = world
        .list("Order", &EntityQuery::default())
        .unwrap()
        .records;
    assert_eq!(before, after);
}

#[tokio::test]
async fn an_edited_records_file_is_read_again() {
    let (dir, registry) = shop(MOCKS).await;
    let file = dir.path().join("shop.records.json");
    let world = registry.world();
    world
        .update("Order", "1042", json!({ "status": "void" }))
        .unwrap();
    std::fs::write(&file, RECORDS.replace("\"paid\"", "\"refunded\"")).unwrap();
    registry.reload_file(&file).await.unwrap();
    assert_eq!(get(&registry, "/orders/1041").await.1["status"], "refunded");
    assert_eq!(get(&registry, "/orders/1042").await.1["status"], "void");

    std::fs::write(&file, r#"{ "Order": [{ "id": 1, "status": "x" }] }"#).unwrap();
    registry.reload_file(&file).await.unwrap();
    assert_eq!(world.store().keys("Order").len(), 1);
    assert_eq!(get(&registry, "/orders/1042").await.0, 404);
}

#[tokio::test]
async fn following_the_pages_of_a_list_shows_each_record_once_and_ends() {
    let (_dir, registry) = shop(MOCKS).await;
    for by in ["next_cursor", "next"] {
        let mut url = "/orders".to_string();
        let mut seen = Vec::new();
        for turn in 0..10 {
            assert!(turn < 9, "`{by}` never ends");
            let (_, page) = get(&registry, &url).await;
            assert!(page["data"].as_array().unwrap().len() <= 2, "{page}");
            assert_eq!(page["meta"]["total"], 5);
            assert_eq!(page["meta"]["total_pages"], 3);
            assert_eq!(page["meta"]["page"], json!(turn + 1));
            seen.extend(
                page["data"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r["id"].clone()),
            );
            assert_eq!(page["has_more"], json!(!page[by].is_null()));
            let Some(next) = page[by].as_str() else { break };
            url = match by {
                "next" => next.to_string(),
                _ => format!("/orders?cursor={next}"),
            };
        }
        assert_eq!(seen, [1041, 1042, 1043, 1044, 1045].map(JsonValue::from));
    }
    let (_, after) = get(&registry, "/orders?cursor=1043").await;
    assert_eq!(
        after["data"][0]["id"], 1044,
        "the key of a record is a cursor"
    );
}

#[tokio::test]
async fn an_error_looks_as_the_document_says() {
    let (_dir, registry) = shop(MOCKS).await;
    let (status, error) = get(&registry, "/orders/1").await;
    assert_eq!(status, 404);
    assert_eq!(error["code"], 404);
    assert_eq!(error["message"], "no Order with key `1`");
    assert_eq!(
        ask(&registry, Method::DELETE, "/orders/1", None).await,
        (404, json!({ "oops": "none" })),
        "an example is given back as it is"
    );
}

const PARTS: &str = r#"
openapi: 3.1.0
info: { title: Parts, version: "1" }
paths:
  /orders:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema: { type: array, items: { $ref: '#/components/schemas/OrderSummary' } }
  /orders/{id}:
    parameters: [{ name: id, in: path, required: true, schema: { type: integer } }]
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              schema:
                type: object
                properties:
                  data: { $ref: '#/components/schemas/Order' }
                  version: { type: string, enum: [v2] }
  /orders/{id}/ship:
    parameters: [{ name: id, in: path, required: true, schema: { type: integer } }]
    post:
      x-sets: { status: shipped }
      responses:
        "200":
          description: ok
          content: { application/json: { schema: { $ref: '#/components/schemas/Order' } } }
  /people/{id}:
    parameters: [{ name: id, in: path, required: true, schema: { type: integer } }]
    get:
      responses:
        "200":
          description: ok
          content: { application/json: { schema: { $ref: '#/components/schemas/Person' } } }
components:
  schemas:
    OrderSummary:
      x-relation: Order
      type: object
      properties: { id: { type: integer }, status: { type: string } }
    Order:
      type: object
      properties:
        id: { type: integer }
        status: { type: string }
        carrier: { type: string }
        seller: { type: integer, x-relation: Person }
        buyer:
          x-relation: Person
          type: object
          properties: { id: { type: integer }, name: { type: string } }
    Person:
      type: object
      properties: { id: { type: integer }, name: { type: string }, email: { type: string } }
"#;

const PARTS_MOCKS: &str = r"
world:
  schemas: [shop.openapi.yaml]
  records:
    Person:
      - { id: 7, name: Ada, email: ada@example.com }
      - { id: 8, name: Alan, email: alan@example.com }
    Order:
      - { id: 1, status: open, seller: 8, buyer: { id: 7 } }
mocks:
  - id: shop
    serve: rest
    at: 'https://api.example.com'
";

#[tokio::test]
async fn a_part_of_a_record_is_the_record_with_fewer_fields() {
    let (dir, _) = shop(MOCKS).await;
    write(dir.path(), PARTS_MOCKS);
    std::fs::write(dir.path().join("shop.openapi.yaml"), PARTS).unwrap();
    let registry = MockRegistry::isolated();
    registry.load_from_directory(dir.path()).await.unwrap();

    let whole = |status: &str| {
        json!({
            "id": 1, "status": status, "seller": 8, "buyer": { "id": 7, "name": "Ada" }
        })
    };
    assert_eq!(
        get(&registry, "/orders").await.1,
        json!([{ "id": 1, "status": "open" }])
    );
    assert_eq!(
        get(&registry, "/orders/1").await.1,
        json!({ "data": whole("open"), "version": "v2" }),
        "a wrapped record keeps its wrapper"
    );

    let sent = json!({ "carrier": "post", "unheard_of": 1 });
    let mut shipped = whole("shipped");
    shipped["carrier"] = "post".into();
    assert_eq!(
        ask(&registry, Method::POST, "/orders/1/ship", Some(&sent)).await,
        (200, shipped),
        "an action changes what the document says"
    );
    assert_eq!(get(&registry, "/orders").await.1[0]["status"], "shipped");
    assert_eq!(
        ask(&registry, Method::POST, "/orders/2/ship", None).await.0,
        404
    );

    registry
        .world()
        .update("Person", "7", json!({ "name": "Ada L." }))
        .unwrap();
    assert_eq!(
        get(&registry, "/orders/1").await.1["data"]["buyer"]["name"],
        "Ada L."
    );
}

#[tokio::test]
async fn who_loses_a_link_that_may_be_missing_stays() {
    let people = PARTS_MOCKS.replace("world:", "world:\n  cascade_delete: required");
    for (mocks, left) in [(people.as_str(), 1), (PARTS_MOCKS, 0)] {
        let (dir, _) = shop(MOCKS).await;
        write(dir.path(), mocks);
        std::fs::write(dir.path().join("shop.openapi.yaml"), PARTS).unwrap();
        let registry = MockRegistry::isolated();
        registry.load_from_directory(dir.path()).await.unwrap();
        let world = registry.world();
        world.delete("Person", "8").unwrap();
        assert_eq!(world.store().count("Order"), left);
        if left == 1 {
            let order = get(&registry, "/orders/1").await.1["data"].clone();
            assert!(order.get("seller").is_none(), "{order}");
            assert_eq!(order["buyer"]["name"], "Ada");
        }
    }
}

/// A mock file says where a state leads as a script does.
#[tokio::test]
async fn states_are_written_in_short_in_a_file_too() {
    let registry = ferrimock::engine::MockRegistry::isolated();
    let yaml = "
world:
  types: { Order: { id: integer, status: [open, paid] } }
  records: { Order: [{ id: 1, status: open }, { id: 2, status: paid }] }
  states: { Order.status: { open: { pay: paid }, paid: {} } }
mocks: []
";
    registry.load_yaml_str(yaml).await.unwrap();
    let world = registry.world();
    let become_ = |key: &str, status: &str| {
        world.update("Order", key, serde_json::json!({ "status": status }))
    };
    assert!(become_("1", "paid").is_ok());
    assert!(become_("2", "open").is_err());
}
