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

// Re-export commonly used types
pub use ai::*;
pub use chaos::{ChaosConfig, DurationSpec, FaultRuleConfig, LatencyConfig};
pub use conformance::{BoundRequest, ConformanceConfig, DataRule, StateNames};
#[cfg(feature = "har")]
pub use har::{
    DomainFilter, HarLoadOptions, HarLoader, HeaderFilter, UrlMatchingMode, canonical_json,
    canonical_json_hash, parse_har,
};
pub use invariants::{
    EventuallyRule, ForbidUntilRule, InvariantConfig, InvariantScope, InvariantSeverity,
    PrecedesRule,
};
pub use matcher::{
    BodyMatcherConfig, GraphQLMatchConfig, HeaderMatchConfig, MatchConfig, RequestConfig,
};
pub use mcp::*;
pub use parser::{
    CollectionLowerContext, DEFAULT_PRIORITY, EdgeConfig, FieldOverride, MachineConfig,
    MockCollectionConfig, MockConfig, NumberRange, ServeConfig, ShapedOverride, StateConfig,
    StatesConfig, WorldConfig, machine_of,
};
pub use patches::{HeaderPatchesConfig, JsonPatchConfig, RegexReplaceConfig};
pub use patterns::{convert_express_to_regex, is_valid_http_method, parse_url_pattern};
pub use request_transform::{BodyPatchesConfig, QueryPatchesConfig, RequestTransformConfig};
pub use response::{
    BodyConfig, ResolvedResponse, ResponseConfig, ResponsePatchesConfig, parse_patches_config,
};

/// Backward-compatibility alias: `ReturnConfig` was renamed to `ResponseConfig`
pub type ReturnConfig = ResponseConfig;

/// Backward-compatibility alias: `PatchesConfig` was renamed to `ResponsePatchesConfig`
pub type PatchesConfig = ResponsePatchesConfig;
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
        let yaml = r#"
mocks:
  - id: test
    match:
      methods: ["GET"]
      url: /test
    patch:
      operations:
        - op: add
          path: /name
          value: test
    "#;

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
    match:
      methods: ["GET"]
      url: /test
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
        let yaml = r#"
mocks:
  - id: test
    match:
      methods: ["GET"]
      url: /test
    patch:
      regex:
        - pattern: Production
          replacement: Development
    "#;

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
    match:
      methods: ["GET"]
      url: /test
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
    match:
      methods: ["POST"]
      url: /test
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
