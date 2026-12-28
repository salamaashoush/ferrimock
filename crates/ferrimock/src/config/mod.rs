// schemars(with) attributes reference std::collections::HashMap which clippy disallows
#![cfg_attr(feature = "schema", allow(clippy::disallowed_types))]
//! Configuration parsing for mock definitions
//!
//! This module provides JSON/YAML configuration parsing for defining mock HTTP responses.
//! It's organized into several submodules:
//!
//! - `parser`: Top-level mock collection and mock configuration parsing
//! - `matcher`: Request matching configuration (methods, URLs, headers, body, query)
//! - `response`: Response configuration (status, body, headers, delays, patches)
//! - `patches`: Patch operations for modifying upstream responses
//! - `patterns`: URL pattern parsing utilities (Express-style, glob, regex)
//! - `har`: HAR file loading and conversion to mock configurations
//! - `json_yaml`: Emitting a `serde_json::Value` as YAML

pub mod ai;
pub mod chaos;
pub mod conformance;
pub mod duration;
#[cfg(feature = "har")]
pub mod har;
#[cfg(feature = "har")]
pub(crate) mod har_archive;
pub mod invariants;
pub mod mcp;
#[cfg(feature = "har")]
pub mod request_body_match;

#[cfg(feature = "har")]
pub use request_body_match::discriminate_by_request_body;
pub mod json_yaml;
pub mod matcher;
pub mod parser;
pub mod patches;
pub mod patterns;
pub mod request_transform;
pub mod response;
#[cfg(feature = "schema")]
pub mod schema;
pub mod serve;
pub mod streaming;
pub mod template_formatter;
#[cfg(feature = "spec")]
pub mod typescript;

// Re-export commonly used types
pub use ai::*;
pub use chaos::{ChaosConfig, FaultRuleConfig, LatencyConfig};
pub use conformance::{BoundRequest, ConformanceConfig, DataRule, StateNames};
pub use duration::{DurationSpec, parse_duration};
#[cfg(feature = "har")]
pub use har::{
    DomainFilter, HarLoadOptions, HarLoader, HeaderFilter, UrlMatchingMode, canonical_json,
    canonical_json_hash, parse_har,
};
pub use invariants::{
    EventuallyRule, ForbidUntilRule, InvariantConfig, InvariantScope, InvariantSeverity,
    PrecedesRule,
};
pub use matcher::{GraphQLMatchConfig, HeaderMatchConfig, MatchConfig};
pub use mcp::*;
pub(crate) use parser::read_whole;
pub use parser::{
    CollectionLowerContext, DEFAULT_PRIORITY, EdgeConfig, FieldOverride, MachineConfig, MachineUse,
    MockCollectionConfig, MockConfig, NumberRange, ShapedOverride, StateConfig, States,
    StatesConfig, WorldConfig, machine_from_code, machine_of,
};
pub use patches::{HeaderPatchesConfig, JsonPatchConfig, RegexReplaceConfig};
pub use patterns::{convert_express_to_regex, is_valid_http_method, parse_url, parse_url_pattern};
pub use request_transform::{BodyPatchesConfig, QueryPatchesConfig, RequestTransformConfig};
pub use response::{
    Body, BodyConfig, ErrorConfig, PieceConfig, ResolvedResponse, ResponseConfig,
    ResponsePatchesConfig, parse_patches_config,
};

pub use serve::{Behaviour, Does, OperationOptions, RouteOptions, ServeConfig};
pub use template_formatter::format_body;

/// What loading a recording says in a build without the `har` feature.
#[cfg(not(feature = "har"))]
pub(crate) fn har_is_off(path: &std::path::Path) -> crate::FerrimockError {
    crate::mp_err!(
        "{} is a HAR file, and ferrimock was built without the `har` feature",
        path.display()
    )
}

/// Names that mark the records of a world, which `world.records` points at.
pub const RECORDS_SUFFIXES: [&str; 3] = [".records.json", ".records.yaml", ".records.yml"];

/// Whether `path` names the records of a world rather than mocks.
#[must_use]
pub fn is_records_path(path: &std::path::Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|name| RECORDS_SUFFIXES.iter().any(|suffix| name.ends_with(suffix)))
}

/// The mocks of `serve(what, options)`, whose options are those of a `serve` mock
/// in a file.
///
/// # Errors
///
/// Returns an error where the options are wrong, or there is nothing of that name.
pub fn served_from_code(
    what: &str,
    mut options: serde_json::Value,
    world: &std::sync::Arc<crate::core::World>,
) -> crate::Result<Vec<crate::types::MockDefinition>> {
    use futures_util::FutureExt as _;

    if let Some(options) = options.as_object_mut() {
        let at = options.get("at").and_then(serde_json::Value::as_str);
        let id = format!("serve {what} {}", at.unwrap_or_default());
        options.entry("id").or_insert_with(|| id.trim_end().into());
        options.insert("serve".to_string(), what.into());
    }
    let collection = MockCollectionConfig {
        mocks: vec![from_code(options, &["behaviour", "uploads"])?],
        ..MockCollectionConfig::default()
    };
    collection
        .into_mock_definitions_with_context(CollectionLowerContext {
            world: Some(world),
            ..CollectionLowerContext::default()
        })
        .now_or_never()
        .ok_or_else(|| crate::mp_err!("`serve()` cannot wait for a file"))?
}

/// A mock that code has written, as an entry of `mocks:` in a file is.
///
/// # Errors
///
/// Returns an error where it is no mock, or says something that no mock has.
pub fn mock_from_code(written: serde_json::Value) -> crate::Result<MockConfig> {
    from_code(
        written,
        &[
            "match",
            "request",
            "response",
            "refused",
            "behaviour",
            "uploads",
        ],
    )
}

/// `Name` as code has it: `max_size` is `maxSize`.
fn camel(name: &str) -> String {
    let mut parts = name.split('_');
    let first = parts.next().unwrap_or_default().to_string();
    parts.fold(first, |mut written, part| {
        let mut rest = part.chars();
        written.extend(rest.next().map(|c| c.to_ascii_uppercase()));
        written + rest.as_str()
    })
}

/// The other way round than [`from_code`]: what a file has, for code to read.
#[must_use]
pub fn to_code(
    value: serde_json::Value,
    within: &[&str],
) -> serde_json::Map<String, serde_json::Value> {
    let serde_json::Value::Object(fields) = value else {
        return serde_json::Map::new();
    };
    fields
        .into_iter()
        .map(|(name, held)| {
            let held = if within.contains(&name.as_str()) {
                to_code(held, &[]).into()
            } else {
                held
            };
            (camel(&name), held)
        })
        .collect()
}

/// Read options that code has written.
///
/// Their names are `camelCase` there and `snake_case` in a file. Only names of
/// ours are changed: those of `written` itself, and of the objects in it that
/// are called one of `within`.
pub fn from_code<T: serde::de::DeserializeOwned>(
    written: serde_json::Value,
    within: &[&str],
) -> crate::Result<T> {
    use serde_json::Value;

    fn snake(name: &str) -> String {
        let mut snake = String::with_capacity(name.len() + 4);
        for c in name.chars() {
            if c.is_ascii_uppercase() {
                snake.push('_');
            }
            snake.push(c.to_ascii_lowercase());
        }
        snake
    }

    fn renamed(fields: serde_json::Map<String, Value>, within: &[&str]) -> Value {
        let fields = fields.into_iter().map(|(name, held)| {
            let held = match held {
                Value::Object(inner) if within.contains(&name.as_str()) => renamed(inner, within),
                Value::Array(list) if within.contains(&name.as_str()) => list
                    .into_iter()
                    .map(|item| match item {
                        Value::Object(inner) => renamed(inner, within),
                        item => item,
                    })
                    .collect(),
                held => held,
            };
            (snake(&name), held)
        });
        fields.collect::<serde_json::Map<_, _>>().into()
    }

    let Value::Object(fields) = written else {
        return Err(crate::mp_err!("expected an object of options"));
    };
    let fields = renamed(fields, within);
    let mut unknown = None;
    let read = serde_ignored::deserialize(fields, |path| {
        unknown.get_or_insert_with(|| parser::written_at(&path));
    })?;
    match unknown {
        Some(name) => Err(crate::mp_err!("there is no option `{name}`")),
        None => Ok(read),
    }
}

/// Whether a path names a script with handlers.
#[must_use]
pub fn is_script_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension, "js" | "mjs" | "ts" | "mts"))
}

/// Return `true` when `path` names a HAR file or compressed HAR archive
/// (`.har`, `.har.gz`, or `.har.zip`, matched ASCII case-insensitively).
pub fn is_har_path(path: &std::path::Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    std::path::Path::new(&lower)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("har"))
        || lower.ends_with(".har.gz")
        || lower.ends_with(".har.zip")
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::needless_collect
)]
mod patch_tests {
    use super::*;

    #[test]
    fn test_parse_json_patch() {
        let yaml = r"
mocks:
  - id: test
    match: GET /test
    patch:
      operations:
        - op: add
          path: /name
          value: test
    ";

        let collection =
            MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        assert_eq!(collection.mocks.len(), 1);

        let mock = &collection.mocks[0];
        let patch = mock.patch.as_ref().expect("patch should exist");

        assert_eq!(patch.operations.len(), 1);
        assert_eq!(patch.operations[0].op, "add");
        assert_eq!(patch.operations[0].path, "/name");
    }

    #[test]
    fn test_parse_jsonpath_patches() {
        let yaml = r#"
mocks:
  - id: test
    match: GET /test
    patch:
      jsonpath:
        "$.count": 42
        "$.enabled": true
    "#;

        let collection =
            MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        let patch = collection.mocks[0]
            .patch
            .as_ref()
            .expect("patch should exist");

        assert_eq!(patch.jsonpath.len(), 2);
        assert_eq!(
            patch
                .jsonpath
                .get("$.count")
                .expect("count field should exist"),
            &serde_json::Value::Number(42.into())
        );
        assert_eq!(
            patch
                .jsonpath
                .get("$.enabled")
                .expect("enabled field should exist"),
            &serde_json::Value::Bool(true)
        );
    }

    #[test]
    fn test_parse_regex_patches() {
        let yaml = r"
mocks:
  - id: test
    match: GET /test
    patch:
      regex:
        - pattern: Production
          replacement: Development
    ";

        let collection =
            MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        let patch = collection.mocks[0]
            .patch
            .as_ref()
            .expect("patch should exist");

        assert_eq!(patch.regex.len(), 1);
        assert_eq!(patch.regex[0].pattern, "Production");
        assert_eq!(patch.regex[0].replacement, "Development");
    }

    #[test]
    fn test_parse_header_patches() {
        let yaml = r#"
mocks:
  - id: test
    match: GET /test
    patch:
      headers:
        add:
          x-mock: "true"
          x-custom: value
        remove:
          - x-old-header
    "#;

        let collection =
            MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        let patch = collection.mocks[0]
            .patch
            .as_ref()
            .expect("patch should exist");

        assert_eq!(patch.headers.add.len(), 2);
        assert_eq!(
            patch
                .headers
                .add
                .get("x-mock")
                .expect("x-mock header should exist"),
            "true"
        );
        assert_eq!(patch.headers.remove.len(), 1);
        assert_eq!(patch.headers.remove[0], "x-old-header");
    }

    #[test]
    fn test_parse_combined_patches() {
        let yaml = r#"
mocks:
  - id: test
    match: POST /test
    patch:
      operations:
        - op: replace
          path: /status
          value: active
      jsonpath:
        "$.verified": true
      regex:
        - pattern: test
          replacement: prod
      headers:
        add:
          location: /resource/1
    "#;

        let collection =
            MockCollectionConfig::from_yaml(yaml).expect("Failed to parse YAML config");
        let patch = collection.mocks[0]
            .patch
            .as_ref()
            .expect("patch should exist");

        assert_eq!(patch.operations.len(), 1);
        assert_eq!(patch.jsonpath.len(), 1);
        assert_eq!(patch.regex.len(), 1);
        assert_eq!(patch.headers.add.len(), 1);
    }
}
