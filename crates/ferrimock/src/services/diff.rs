//! Semantic HAR and mock collection diff service — pure execution logic with no CLI coupling.

use crate::config::{MockCollectionConfig, MockConfig, parse_har};
use crate::engine::har_diff::{DiffOptions, DiffReport, DiffSource, diff_sources};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Input for comparing two HAR files, mock collection files, or mock directories.
#[derive(Debug, Clone)]
pub struct DiffInput {
    /// Baseline (left) HAR file, mock collection file, or directory of mock collections.
    pub left: String,
    /// Candidate (right) HAR file, mock collection file, or directory of mock collections.
    pub right: String,
    /// Options controlling header filtering, volatile suppression, and latency thresholds.
    pub options: DiffOptions,
}

/// Result of a semantic diff operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffOutput {
    /// Baseline (left) path.
    pub left: String,
    /// Candidate (right) path.
    pub right: String,
    /// Detailed semantic diff report.
    pub report: DiffReport,
}

/// Compare two HAR archives, mock collection files, or directories of mock files.
pub async fn diff(input: DiffInput) -> Result<DiffOutput, crate::FerrimockError> {
    let left_path = PathBuf::from(&input.left);
    let right_path = PathBuf::from(&input.right);

    let left_source = load_diff_source(&left_path).await?;
    let right_source = load_diff_source(&right_path).await?;

    let report = diff_sources(&left_source, &right_source, &input.options)?;

    Ok(DiffOutput {
        left: input.left,
        right: input.right,
        report,
    })
}

async fn load_diff_source(path: &Path) -> Result<DiffSource, crate::FerrimockError> {
    crate::mp_ensure!(path.exists(), "Path does not exist: {}", path.display());

    if path.is_dir() {
        let mocks = load_mocks_from_directory(path).await?;
        return Ok(DiffSource::Mocks(mocks));
    }

    crate::mp_ensure!(
        path.is_file(),
        "Path is neither a file nor a directory: {}",
        path.display()
    );

    let content = tokio::fs::read_to_string(path).await?;
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);

    match ext.as_deref() {
        Some("har") => {
            let har = parse_har(&content)?;
            Ok(DiffSource::Har(har))
        }
        Some("yaml" | "yml") => {
            let col = MockCollectionConfig::from_yaml(&content)?;
            Ok(DiffSource::Mocks(col.mocks))
        }
        Some("json") => {
            if looks_like_har_json(&content) {
                let har = parse_har(&content)?;
                Ok(DiffSource::Har(har))
            } else {
                let col = MockCollectionConfig::from_json(&content)?;
                Ok(DiffSource::Mocks(col.mocks))
            }
        }
        _ => {
            if looks_like_har_json(&content)
                && let Ok(har) = parse_har(&content)
            {
                return Ok(DiffSource::Har(har));
            }
            if let Ok(col) = MockCollectionConfig::from_json(&content) {
                return Ok(DiffSource::Mocks(col.mocks));
            }
            if let Ok(col) = MockCollectionConfig::from_yaml(&content) {
                return Ok(DiffSource::Mocks(col.mocks));
            }
            Err(crate::mp_err!(
                "Could not parse '{}' as a HAR archive or mock collection (JSON/YAML)",
                path.display()
            ))
        }
    }
}

fn looks_like_har_json(content: &str) -> bool {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(content) else {
        return false;
    };
    val.get("log")
        .and_then(|log| log.get("entries"))
        .is_some_and(serde_json::Value::is_array)
}

async fn load_mocks_from_directory(dir: &Path) -> Result<Vec<MockConfig>, crate::FerrimockError> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];

    while let Some(current) = stack.pop() {
        let mut entries = tokio::fs::read_dir(&current).await?;
        while let Some(entry) = entries.next_entry().await? {
            let entry_path = entry.path();
            let file_type = entry.file_type().await?;
            if file_type.is_dir() {
                stack.push(entry_path);
            } else if file_type.is_file() {
                let is_mock_file =
                    entry_path
                        .extension()
                        .and_then(|s| s.to_str())
                        .is_some_and(|e| {
                            matches!(e.to_ascii_lowercase().as_str(), "yaml" | "yml" | "json")
                        });
                if is_mock_file {
                    files.push(entry_path);
                }
            }
        }
    }

    files.sort();

    let mut mocks = Vec::new();
    for file in files {
        let content = tokio::fs::read_to_string(&file).await?;
        let ext = file
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        let collection = match ext.as_deref() {
            Some("yaml" | "yml") => MockCollectionConfig::from_yaml(&content)?,
            Some("json") => {
                if looks_like_har_json(&content) {
                    MockCollectionConfig::from_har(&content).await?
                } else {
                    MockCollectionConfig::from_json(&content)?
                }
            }
            _ => continue,
        };
        if collection.enabled {
            mocks.extend(collection.mocks);
        }
    }

    Ok(mocks)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod tests {
    use super::*;
    use crate::engine::har_diff::SchemaChangeKind;

    fn sample_har(body: &str, status: i64) -> String {
        serde_json::json!({
            "log": {
                "version": "1.2",
                "creator": { "name": "test", "version": "1.0" },
                "entries": [{
                    "startedDateTime": "2026-01-01T00:00:00Z",
                    "time": 25.0,
                    "request": {
                        "method": "GET",
                        "url": "https://api.example.com/v1/items",
                        "httpVersion": "HTTP/1.1",
                        "cookies": [],
                        "headers": [],
                        "queryString": [],
                        "headersSize": -1,
                        "bodySize": 0
                    },
                    "response": {
                        "status": status,
                        "statusText": "OK",
                        "httpVersion": "HTTP/1.1",
                        "cookies": [],
                        "headers": [{ "name": "content-type", "value": "application/json" }],
                        "content": {
                            "size": body.len(),
                            "mimeType": "application/json",
                            "text": body
                        },
                        "redirectURL": "",
                        "headersSize": -1,
                        "bodySize": body.len()
                    },
                    "cache": {},
                    "timings": { "send": 0.0, "wait": 25.0, "receive": 0.0 }
                }]
            }
        })
        .to_string()
    }

    #[tokio::test]
    async fn diff_service_compares_har_files_and_detects_breaking_change() {
        let dir = tempfile::tempdir().expect("tempdir");
        let left_path = dir.path().join("left.har");
        let right_path = dir.path().join("right.har");

        tokio::fs::write(
            &left_path,
            sample_har(
                r#"{"id":"550e8400-e29b-41d4-a716-446655440000","total":10}"#,
                200,
            ),
        )
        .await
        .expect("write left");
        tokio::fs::write(
            &right_path,
            sample_har(
                r#"{"id":"6ba7b810-9dad-11d1-80b4-00c04fd430c8","total":"10"}"#,
                200,
            ),
        )
        .await
        .expect("write right");

        let out = diff(DiffInput {
            left: left_path.to_string_lossy().into_owned(),
            right: right_path.to_string_lossy().into_owned(),
            options: DiffOptions {
                ignore_volatile_values: true,
                ..DiffOptions::default()
            },
        })
        .await
        .expect("diff should succeed");

        assert_eq!(out.report.breaking_count, 1);
        assert_eq!(out.report.changed.len(), 1);
        assert!(out.report.changed[0].value_diffs.is_empty());
        assert_eq!(
            out.report.changed[0].schema_changes[0].kind,
            SchemaChangeKind::TypeChanged {
                from: "number".to_string(),
                to: "string".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn diff_service_compares_har_against_yaml_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let har_path = dir.path().join("baseline.har");
        let mocks_dir = dir.path().join("mocks");
        tokio::fs::create_dir_all(&mocks_dir).await.expect("mkdir");

        tokio::fs::write(
            &har_path,
            sample_har(r#"{"name":"Widget","price":9.5}"#, 200),
        )
        .await
        .expect("write har");

        let mock_yaml = r#"
mocks:
  - id: items
    match:
      methods: ["GET"]
      url: "exact:/v1/items"
    response:
      status: 200
      headers:
        content-type: application/json
      json:
        name: Widget
        price: 9.5
        in_stock: true
"#;
        tokio::fs::write(mocks_dir.join("items.yaml"), mock_yaml)
            .await
            .expect("write yaml");

        let out = diff(DiffInput {
            left: har_path.to_string_lossy().into_owned(),
            right: mocks_dir.to_string_lossy().into_owned(),
            options: DiffOptions::default(),
        })
        .await
        .expect("diff HAR vs dir");

        assert_eq!(out.report.breaking_count, 0);
        assert_eq!(out.report.changed.len(), 1);
        assert_eq!(
            out.report.changed[0].schema_changes[0].kind,
            SchemaChangeKind::AddedField
        );
        assert_eq!(out.report.changed[0].schema_changes[0].pointer, "/in_stock");
    }

    #[tokio::test]
    async fn diff_service_errors_on_missing_path() {
        let err = diff(DiffInput {
            left: "/nonexistent/left.har".to_string(),
            right: "/nonexistent/right.har".to_string(),
            options: DiffOptions::default(),
        })
        .await;
        assert!(err.is_err());
    }
}
