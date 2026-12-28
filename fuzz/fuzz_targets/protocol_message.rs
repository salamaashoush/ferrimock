//! Any body at all can be sent to the MCP and GraphQL endpoints.
#![no_main]

use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::types::MockRequest;
use http::{HeaderMap, HeaderValue, Method};
use libfuzzer_sys::fuzz_target;

const MOCKS: &str = r#"
world:
  types:
    User: { id: string, name: string, age: integer }
  count: 3
mocks:
  - id: tool
    match: { url: /mcp, mcp: { tool: add } }
    response: { mcp: { text: "{{ mcp.arguments | json_encode }}" } }
  - id: any-operation
    match: { url: /graphql, graphql: { query: "~.*" } }
    response: { template: "{{ graphql | json_encode }}" }
  - id: chat
    match: { url: /v1/chat/completions, ai: { model: "gpt-*" } }
    response: { ai: { content: "hello there", stream: true } }
  - id: body
    match: { url: /body, body: { "$.a.b": 1 } }
    response: { template: "{{ body_json | json_encode }}" }
"#;

fuzz_target!(|body: &[u8]| {
    if body.len() > 4096 {
        return;
    }
    ferrimock_fuzz::run(async {
        let registry = MockRegistry::isolated();
        registry.load_yaml_str(MOCKS).await.expect("the mocks load");
        let matcher = MockMatcher::new(registry);
        for kind in [
            "application/json",
            "multipart/form-data; boundary=x",
            "application/x-www-form-urlencoded",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert("content-type", HeaderValue::from_static(kind));
            headers.insert(
                "accept",
                HeaderValue::from_static("application/json, text/event-stream"),
            );
            for path in ["/mcp", "/graphql", "/v1/chat/completions", "/body"] {
                ferrimock_fuzz::briefly(matcher.try_match_request(&MockRequest::new(
                    &Method::POST,
                    path,
                    None,
                    &headers,
                    Some(body),
                )))
                .await;
            }
        }
    });
});
