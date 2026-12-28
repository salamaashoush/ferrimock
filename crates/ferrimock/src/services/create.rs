//! Mock creation service — generate new mock definition files.

use crate::config::{Body, MatchConfig, MockCollectionConfig, MockConfig, ResponseConfig};
#[cfg(feature = "spec")]
use crate::config::{ServeConfig, WorldConfig};

/// Input for creating a new mock.
#[derive(Debug, Clone)]
pub struct CreateInput {
    /// URL pattern to match
    pub url: String,
    /// HTTP method
    pub method: String,
    /// Response status code
    pub status: u16,
    /// Response body (JSON string or content)
    pub body: Option<String>,
    /// Generate template with fake data
    pub template: bool,
    /// Custom mock ID (auto-generated if None)
    pub id: Option<String>,
    /// Mock priority
    pub priority: u32,
    /// Collection name
    pub collection: Option<String>,
    /// Output format: "json" or "yaml"
    pub format: String,
    /// What to begin with
    pub kind: MockKind,
}

/// What kind of mock to scaffold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MockKind {
    #[default]
    Http,
    Ws,
    Sse,
    /// Records that a client can list, make, change and delete.
    Records,
}

impl std::str::FromStr for MockKind {
    type Err = crate::FerrimockError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "http" => Ok(Self::Http),
            "ws" | "websocket" => Ok(Self::Ws),
            "sse" => Ok(Self::Sse),
            "records" => Ok(Self::Records),
            other => Err(crate::mp_err!(
                "Unknown mock kind '{other}': expected http, ws, sse or records"
            )),
        }
    }
}

impl Default for CreateInput {
    fn default() -> Self {
        Self {
            url: String::new(),
            method: "GET".into(),
            status: 200,
            body: None,
            template: false,
            id: None,
            priority: 100,
            collection: None,
            format: "yaml".into(),
            kind: MockKind::Http,
        }
    }
}

/// Result of mock creation.
#[derive(Debug, Clone)]
pub struct CreateResult {
    /// The generated mock ID
    pub mock_id: String,
    /// Serialized mock content (JSON or YAML)
    pub content: String,
}

/// Generate a mock ID from method and URL.
fn generate_mock_id(method: &str, url: &str) -> String {
    let slug = url
        .trim_start_matches('/')
        .replace('/', "-")
        .replace(':', "")
        .to_lowercase();
    format!("{}-{slug}", method.to_lowercase())
}

/// Create a new mock definition.
pub fn create(input: CreateInput) -> Result<CreateResult, crate::FerrimockError> {
    let format = input.format.clone();
    let collection = scaffold(input)?;
    let mock_id = collection
        .mocks
        .first()
        .map_or_else(String::new, |mock| mock.id.to_string());
    let content = write(&collection, &format)?;
    Ok(CreateResult { mock_id, content })
}

/// A collection as a file has it.
pub fn write(collection: &MockCollectionConfig, format: &str) -> crate::Result<String> {
    if format == "json" {
        Ok(serde_json::to_string_pretty(collection)?)
    } else {
        Ok(crate::yaml::to_string(collection)?)
    }
}

/// What [`create`] writes, for whoever has more to say about it first.
pub fn scaffold(input: CreateInput) -> crate::Result<MockCollectionConfig> {
    let mut collection = MockCollectionConfig {
        name: input.collection,
        ..MockCollectionConfig::default()
    };
    let named = |method: &str| {
        let id = input.id.clone();
        id.unwrap_or_else(|| generate_mock_id(method, &input.url))
    };
    if input.kind == MockKind::Records {
        #[cfg(feature = "spec")]
        {
            let (name, world) = records_at(&input.url);
            collection.world = Some(world);
            collection.mocks.push(MockConfig {
                id: named("serve").trim_start_matches("serve-").into(),
                serve: Some(Box::new(ServeConfig {
                    what: name,
                    at: input.url,
                    ..ServeConfig::default()
                })),
                ..MockConfig::default()
            });
            return Ok(collection);
        }
        #[cfg(not(feature = "spec"))]
        return Err(crate::mp_err!("records need the `spec` feature"));
    }

    let (method, response) = match input.kind {
        MockKind::Http => {
            // An explicit body always wins (e.g. the wizard supplies an
            // edited template); otherwise generate a template body or
            // fall back to a default.
            let body = match (input.template, input.body) {
                (true, body) => {
                    let text =
                        body.unwrap_or_else(|| generate_template_body(&input.method, &input.url));
                    Body::Template(text)
                }
                (false, None) => Body::Json(serde_json::json!({ "message": "Mock response" })),
                (false, Some(text)) if text.is_empty() => Body::Unsaid,
                (false, Some(text)) => match serde_json::from_str(&text) {
                    Ok(value) => Body::Json(value),
                    Err(_) => Body::Text(text),
                },
            };
            let mut response = ResponseConfig::of(body);
            response.status = (input.status != 200).then_some(input.status);
            if input.template {
                let kind = ("content-type".to_string(), "application/json".to_string());
                response.headers.extend([kind]);
            }
            (input.method.to_uppercase(), response)
        }
        MockKind::Ws => (
            "WS".to_string(),
            serde_json::from_value(serde_json::json!({ "ws": {
                "on_connect": [{ "send": "welcome" }],
                "on_message": [
                    { "match": { "exact": "ping" }, "actions": [{ "send": "pong" }] },
                    { "match": { "any": true }, "actions": ["echo"] },
                ],
            }}))?,
        ),
        MockKind::Sse | MockKind::Records => (
            "SSE".to_string(),
            serde_json::from_value(serde_json::json!({ "sse": {
                "retry": 3000,
                "events": [
                    { "data": "hello" },
                    { "delay": "1s", "event": "tick", "id": "1", "data": { "count": 1 } },
                    { "delay": "1s", "event": "done", "data": "bye" },
                ],
            }}))?,
        ),
    };
    collection.mocks.push(MockConfig {
        id: named(&method).into(),
        priority: input.priority,
        match_config: Some(MatchConfig {
            methods: vec![if input.kind == MockKind::Http {
                method
            } else {
                "GET".into()
            }],
            urls: vec![input.url.clone()],
            ..MatchConfig::default()
        }),
        response_config: Some(response),
        ..MockConfig::default()
    });
    Ok(collection)
}

/// The type that the records at a path are of, and a world with some of them.
#[cfg(feature = "spec")]
fn records_at(url: &str) -> (String, WorldConfig) {
    let path = url.split_once("://").map_or(url, |(_, rest)| rest);
    let mut parts = path
        .split('/')
        .filter(|part| !part.is_empty() && !part.starts_with([':', '{']));
    let name =
        crate::spec::infer::openapi::entities::type_name(parts.next_back().unwrap_or("record"));
    let fields = serde_json::json!({
        "id": "integer",
        "name": "string",
        "status": ["open", "closed"],
        "created_at": "datetime",
    });
    let world = WorldConfig {
        types: [(name.clone(), fields)].into(),
        counts: Some([(name.clone(), 25)].into()),
        ..WorldConfig::default()
    };
    (name, world)
}

/// Generate a template body with fake data based on endpoint heuristics.
pub fn generate_template_body(method: &str, url: &str) -> String {
    let is_list = url.ends_with('s')
        && !url.contains("/:") // e.g. /users but not /users/:id
        || url.contains("/list")
        || url.contains("/search");

    if is_list && method.eq_ignore_ascii_case("GET") {
        // List endpoint
        r#"{
  "data": [
    {% for i in range(end=5) %}
    {
      "id": {{ fake_uuid() | json_encode }},
      "name": {{ fake_name() | json_encode }},
      "email": {{ fake_email() | json_encode }},
      "createdAt": {{ fake_timestamp() | json_encode }}
    }{% if not loop.last %},{% endif %}
    {% endfor %}
  ],
  "total": 5
}"#
        .into()
    } else if method.eq_ignore_ascii_case("POST") {
        // Create endpoint
        r#"{
  "id": {{ fake_uuid() | json_encode }},
  "createdAt": {{ now() | json_encode }},
  "message": "Created successfully"
}"#
        .into()
    } else {
        // Single resource GET or other
        r#"{
  "id": {{ fake_uuid() | json_encode }},
  "name": {{ fake_name() | json_encode }},
  "email": {{ fake_email() | json_encode }},
  "createdAt": {{ fake_timestamp() | json_encode }}
}"#
        .into()
    }
}

#[cfg(all(test, feature = "spec"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A scaffold that does not load is worse than none.
    #[tokio::test]
    async fn everything_that_is_written_loads_and_answers() {
        for format in ["yaml", "json"] {
            for (kind, url) in [
                ("http", "/api/users/:id"),
                ("sse", "/events"),
                ("ws", "/chat"),
                ("records", "/api/v1/order-lines"),
            ] {
                let input = CreateInput {
                    url: url.into(),
                    kind: kind.parse().unwrap(),
                    format: format.into(),
                    ..CreateInput::default()
                };
                let made = create(input).unwrap();
                let registry = crate::engine::MockRegistry::isolated();
                let loaded = if format == "json" {
                    registry.load_json_str(&made.content).await
                } else {
                    registry.load_yaml_str(&made.content).await
                };
                assert!(loaded.is_ok(), "{kind}: {loaded:?}\n{}", made.content);
                if kind == "records" {
                    assert_eq!(registry.world().count("OrderLine"), 25, "{}", made.content);
                    assert_eq!(made.mock_id, "api-v1-order-lines");
                }
            }
        }
    }

    #[test]
    fn a_body_is_json_if_it_is_that_and_text_otherwise() {
        let written = |body: &str| {
            let input = CreateInput {
                url: "/a".into(),
                body: Some(body.into()),
                status: 201,
                ..CreateInput::default()
            };
            create(input).unwrap().content
        };
        assert!(written(r#"{"a":1}"#).contains("json:"));
        assert!(written("plain").contains("text: plain"));
        assert!(written("plain").contains("status: 201"));
    }
}

#[cfg(test)]
mod template_body_tests {
    use super::generate_template_body;
    use crate::template::render_template;
    use crate::types::RequestContext;

    /// Every body `--template` writes has to render, or the mock it was
    /// written into fails to load. A function name that is not registered
    /// (`fake_iso_datetime` once was) shows up here, not at the user's shell.
    #[test]
    fn every_generated_template_renders_to_json() {
        let cases = [
            ("GET", "/api/users"),
            ("GET", "/api/users/:id"),
            ("GET", "/api/search"),
            ("POST", "/api/users"),
            ("DELETE", "/api/users/:id"),
        ];
        let mut failures = Vec::new();
        for (method, url) in cases {
            let body = generate_template_body(method, url);
            let rendered = match render_template(&body, &RequestContext::default()) {
                Ok(rendered) => rendered,
                Err(e) => {
                    failures.push(format!("{method} {url} does not render: {e}"));
                    continue;
                }
            };
            match serde_json::from_str::<serde_json::Value>(&rendered) {
                Ok(json) if json.get("id").is_some() || json.get("data").is_some() => {}
                Ok(json) => {
                    failures.push(format!("{method} {url} has neither id nor data: {json}"));
                }
                Err(e) => {
                    failures.push(format!("{method} {url} is not JSON: {e}\n{rendered}"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
