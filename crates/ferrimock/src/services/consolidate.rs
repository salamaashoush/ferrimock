//! Mock consolidation service — optimize mock collections by merging patterns.

use crate::consolidator::{ConsolidatorOptions, MockConsolidator};
pub use crate::profile::DeclarativeProfile;
use std::path::PathBuf;

/// Input for mock consolidation.
#[derive(Debug, Clone)]
pub struct ConsolidateInput {
    /// Input mock collection file path
    pub input: String,
    /// Output format: "json" or "yaml"
    pub format: String,
    /// Minimum similar requests to form a pattern
    pub min_pattern: usize,
    /// Enable template extraction (convert static to dynamic responses)
    pub enable_templates: bool,
}

impl Default for ConsolidateInput {
    fn default() -> Self {
        Self {
            input: String::new(),
            format: "json".into(),
            min_pattern: 3,
            enable_templates: true,
        }
    }
}

/// Extended consolidation request supporting declarative profiles and generalization.
#[derive(Debug, Clone)]
pub struct ConsolidateRequest {
    /// Input mock collection file path
    pub input: String,
    /// Output format: "json" or "yaml"
    pub format: String,
    /// Minimum similar requests to form a pattern
    pub min_pattern: usize,
    /// Enable template extraction (convert static to dynamic responses)
    pub enable_templates: bool,
    /// Generalize lone recordings instead of reproducing them verbatim
    pub generalize: bool,
    /// Optional inline declarative profile (takes precedence over `profile_path`)
    pub profile: Option<DeclarativeProfile>,
    /// Optional path to a JSON or YAML declarative profile file
    pub profile_path: Option<PathBuf>,
}

impl Default for ConsolidateRequest {
    fn default() -> Self {
        Self {
            input: String::new(),
            format: "json".into(),
            min_pattern: 3,
            enable_templates: true,
            generalize: false,
            profile: None,
            profile_path: None,
        }
    }
}

impl From<ConsolidateInput> for ConsolidateRequest {
    fn from(input: ConsolidateInput) -> Self {
        Self {
            input: input.input,
            format: input.format,
            min_pattern: input.min_pattern,
            enable_templates: input.enable_templates,
            ..Self::default()
        }
    }
}

/// Result of mock consolidation.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ConsolidateResult {
    /// Consolidated output content (JSON or YAML)
    pub content: String,
    /// Number of mocks before consolidation
    pub mocks_before: usize,
    /// Number of mocks after consolidation
    pub mocks_after: usize,
    /// Input file size in bytes
    pub input_size: u64,
    /// Output content size in bytes
    pub output_size: u64,
}

/// Consolidate a mock collection file using default profile settings.
pub async fn consolidate(
    input: ConsolidateInput,
) -> Result<ConsolidateResult, crate::FerrimockError> {
    consolidate_with_request(input.into()).await
}

/// Consolidate a mock collection file with an optional inline declarative profile
/// or profile file path.
pub async fn consolidate_with_profile(
    input: ConsolidateInput,
    profile: Option<DeclarativeProfile>,
    profile_path: Option<PathBuf>,
) -> Result<ConsolidateResult, crate::FerrimockError> {
    consolidate_with_request(ConsolidateRequest {
        profile,
        profile_path,
        ..ConsolidateRequest::from(input)
    })
    .await
}

/// Consolidate a mock collection file from a full [`ConsolidateRequest`].
pub async fn consolidate_with_request(
    request: ConsolidateRequest,
) -> Result<ConsolidateResult, crate::FerrimockError> {
    let profile = if let Some(inline) = request.profile {
        inline.validate()?;
        inline.into_profile()
    } else if let Some(ref path) = request.profile_path {
        DeclarativeProfile::from_file(path).await?.into_profile()
    } else {
        crate::profile::default_profile()
    };

    let options = ConsolidatorOptions {
        enable_consolidation: true,
        enable_templates: request.enable_templates,
        min_pattern_threshold: request.min_pattern,
        generalize: request.generalize,
        enable_stateful_pagination: true,
        profile,
        ..ConsolidatorOptions::default()
    };

    let mut consolidator = MockConsolidator::with_options(options);

    let input_size = tokio::fs::metadata(&request.input)
        .await
        .map_or(0, |m| m.len());

    let collection = consolidator
        .consolidate_file(&request.input)
        .await
        .map_err(|e| crate::mp_err!(e))?;

    let stats = consolidator.stats();
    let mocks_before = stats.original_count;
    let mocks_after = stats.consolidated_count;

    let content = match request.format.as_str() {
        "json" => serde_json::to_string_pretty(&collection)?,
        _ => serde_yaml_ng::to_string(&collection)?,
    };

    let output_size = content.len() as u64;

    Ok(ConsolidateResult {
        content,
        mocks_before,
        mocks_after,
        input_size,
        output_size,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn consolidate_with_declarative_profile_applies_literals_placeholders_overrides_and_redaction()
     {
        let dir = tempfile::tempdir().expect("tempdir");
        let input_path = dir.path().join("recordings.json");
        let profile_path = dir.path().join("profile.yaml");

        let collection = serde_json::json!({
            "name": "recorded",
            "enabled": true,
            "mocks": [
                {
                    "id": "m1",
                    "match": { "methods": ["GET"], "urls": ["exact:/2.0/files/10001"] },
                    "response": {
                        "status": 200,
                        "body": r#"{"doc_ref":"alpha","api_secret":"sk_live_111","title":"First"}"#
                    }
                },
                {
                    "id": "m2",
                    "match": { "methods": ["GET"], "urls": ["exact:/2.0/files/10002"] },
                    "response": {
                        "status": 200,
                        "body": r#"{"doc_ref":"beta","api_secret":"sk_live_222","title":"Second"}"#
                    }
                },
                {
                    "id": "m3",
                    "match": { "methods": ["GET"], "urls": ["exact:/2.0/files/10003"] },
                    "response": {
                        "status": 200,
                        "body": r#"{"doc_ref":"gamma","api_secret":"sk_live_333","title":"Third"}"#
                    }
                }
            ]
        });
        tokio::fs::write(
            &input_path,
            serde_json::to_string_pretty(&collection).expect("json"),
        )
        .await
        .expect("write input");

        let profile_yaml = r#"
name: docs-profile
literal_segments:
  - "2.0"
placeholder_rules:
  - after_segment: files
    placeholder_name: file_id
    id_pattern: "^[0-9]{5}$"
field_type_overrides:
  doc_ref: uuid
redact_fields:
  - api_secret
"#;
        tokio::fs::write(&profile_path, profile_yaml)
            .await
            .expect("write profile");

        let res = consolidate_with_request(ConsolidateRequest {
            input: input_path.to_string_lossy().into_owned(),
            format: "json".into(),
            min_pattern: 3,
            enable_templates: true,
            generalize: false,
            profile: None,
            profile_path: Some(profile_path),
        })
        .await
        .expect("consolidate with profile");

        assert_eq!(res.mocks_before, 3);
        assert_eq!(res.mocks_after, 1);
        assert!(
            res.content.contains("/2.0/files/{file_id}"),
            "expected literal 2.0 and named {{file_id}} placeholder, got:\n{}",
            res.content
        );
        assert!(
            res.content.contains("uuid()"),
            "expected field_type_override doc_ref -> uuid to emit uuid(), got:\n{}",
            res.content
        );
        assert!(
            !res.content.contains("sk_live_"),
            "redacted secret must never appear in consolidated output:\n{}",
            res.content
        );
        assert!(
            res.content.contains("[REDACTED]"),
            "redacted replacement should appear in consolidated output:\n{}",
            res.content
        );
    }
}
