//! Collections that come as text have all that those in a file have.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use ferrimock::engine::{MockAction, MockMatcher, MockRegistry};
use http::{HeaderMap, Method};

async fn body(registry: &MockRegistry, path: &str) -> Vec<u8> {
    let matcher = MockMatcher::new(registry.clone());
    let headers = HeaderMap::new();
    match matcher
        .try_match_parts(&Method::GET, path, None, &headers, None)
        .await
    {
        Some(MockAction::FullMock(response)) => response.body().to_vec(),
        _ => panic!("{path} was not answered"),
    }
}

#[cfg(feature = "spec")]
#[tokio::test]
async fn the_world_of_each_is_filled() {
    let registry = MockRegistry::isolated();
    let yaml = |name: &str, path: &str| {
        format!(
            "world: {{ types: {{ {name}: {{ id: string }} }}, counts: {{ {name}: 2 }} }}\n\
             mocks: [{{ id: {name}, match: {{ url: {path} }}, serve: rest }}]"
        )
    };
    registry
        .load_yaml_str(&yaml("Track", "/music"))
        .await
        .unwrap();
    registry
        .load_yaml_str(&yaml("Film", "/cinema"))
        .await
        .unwrap();
    assert_eq!(
        [
            registry.world().count("Track"),
            registry.world().count("Film")
        ],
        [2, 2]
    );
    let films: serde_json::Value =
        serde_json::from_slice(&body(&registry, "/cinema/films").await).unwrap();
    assert!(films.to_string().contains("\"id\""), "{films}");
}

#[tokio::test]
async fn text_that_happens_to_be_base64_stays_as_it_is() {
    let registry = MockRegistry::isolated();
    registry
        .load_yaml_str(
            "
mocks:
  - { id: ping, match: GET /ping, response: { template: pong } }
  - { id: echo, match: 'GET /echo/:id', response: { template: '{{ captures.id }}' } }
",
        )
        .await
        .unwrap();
    assert_eq!(body(&registry, "/ping").await, b"pong");
    assert_eq!(body(&registry, "/echo/user1234").await, b"user1234");
}

#[cfg(feature = "fake-media")]
#[tokio::test]
async fn a_generated_file_is_served_as_one() {
    let registry = MockRegistry::isolated();
    registry
        .load_yaml_str(
            "
mocks:
  - { id: png, match: GET /a.png, response: { template: '{{ fake_png(width=4, height=4) }}' } }
  - { id: pdf, match: GET /a.pdf, response: { template: '{{ fake_pdf(text=\"Hi\") }}' } }
  - { id: qr, match: GET /qr.png, response: { template: '{{ fake_image_qr(size=64) }}' } }
  - { id: uri, match: GET /uri, response: { template: '{\"a\":\"{{ fake_png_data_uri(width=4, height=4) }}\"}' } }
",
        )
        .await
        .unwrap();
    assert!(body(&registry, "/a.png").await.starts_with(b"\x89PNG"));
    assert!(body(&registry, "/a.pdf").await.starts_with(b"%PDF-"));
    assert!(body(&registry, "/qr.png").await.starts_with(b"\x89PNG"));
    assert!(
        body(&registry, "/uri")
            .await
            .starts_with(b"{\"a\":\"data:image/png;base64,")
    );
}

#[cfg(feature = "fake-media")]
#[tokio::test]
async fn a_generated_file_has_its_type_unless_the_mock_names_one() {
    let registry = MockRegistry::isolated();
    registry
        .load_yaml_str(
            r#"
mocks:
  - { id: sheet, match: GET /a, response: { template: '{{ fake_file(name="a.xlsx", rows=1) }}' } }
  - { id: text, match: GET /b, response: { template: '{{ fake_file(name="b.csv", rows=1) }}' } }
  - { id: image, match: GET /c, response: { template: '{{ fake_image(kind="logo", format="svg") }}' } }
  - { id: pdf, match: GET /d, response: { template: '{{ fake_document(preset="letter") }}' } }
  - { id: named, match: GET /e, response: { headers: { Content-Type: application/x-own }, template: '{{ fake_file(name="b.csv") }}' } }
"#,
        )
        .await
        .unwrap();
    let matcher = MockMatcher::new(registry);
    for (path, media) in [
        (
            "/a",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ),
        ("/b", "text/csv"),
        ("/c", "image/svg+xml"),
        ("/d", "application/pdf"),
        ("/e", "application/x-own"),
    ] {
        let answer = matcher
            .try_match_parts(&Method::GET, path, None, &HeaderMap::new(), None)
            .await;
        let Some(MockAction::FullMock(response)) = answer else {
            panic!("{path} was not answered");
        };
        let types: Vec<_> = response.headers().get_all("content-type").iter().collect();
        assert_eq!(types, [media], "{path}");
    }
}

#[tokio::test]
async fn json_of_a_state_has_the_type_of_json() {
    let registry = MockRegistry::isolated();
    registry
        .load_yaml_str(
            r#"
machines:
  typed: { states: [{ name: draft, on: { pay: paid } }, { name: paid }] }
mocks:
  - id: status
    match: GET /order
    when: { machine: typed, key: "1" }
    states:
      draft: { json: { status: draft } }
      paid: { headers: { Content-Type: application/vnd.order+json }, json: { status: paid } }
  - id: pay
    match: POST /pay
    fire: { machine: typed, event: pay, key: "1" }
    response: { json: { status: paid } }
"#,
        )
        .await
        .unwrap();
    let matcher = MockMatcher::new(registry);
    for (method, path, media) in [
        (Method::GET, "/order", "application/json"),
        (Method::POST, "/pay", "application/json"),
        (Method::GET, "/order", "application/vnd.order+json"),
    ] {
        let answer = matcher
            .try_match_parts(&method, path, None, &HeaderMap::new(), None)
            .await;
        let Some(MockAction::FullMock(response)) = answer else {
            panic!("{path} was not answered");
        };
        assert_eq!(response.headers()["content-type"], media, "{method} {path}");
    }
}
