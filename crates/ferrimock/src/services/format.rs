//! Mock file formatting service.
//!
//! Canonical, domain-aware formatter (key ordering + body expansion) shared by
//! the CLI `mock format` command and the NAPI `services.format` binding.

use crate::config::{Body, MockCollectionConfig, format_body};
use rustc_hash::FxHashMap;
use std::path::{Path, PathBuf};

/// Input for formatting mock files.
#[derive(Debug, Clone)]
pub struct FormatInput {
    /// Path to a file or directory
    pub path: String,
    /// Check-only mode (don't write, just report)
    pub check: bool,
}

/// Input for formatting content from a string.
#[derive(Debug, Clone)]
pub struct FormatContentInput {
    /// Mock configuration content
    pub content: String,
    /// File format: "json", "yaml", or "yml"
    pub file_format: String,
}

/// Result of formatting a single file.
#[derive(Debug, Clone, serde::Serialize)]
pub struct FormatFileResult {
    /// File path
    pub path: String,
    /// Whether the file was changed (or would be changed in check mode)
    pub changed: bool,
    /// Error message if formatting failed
    pub error: Option<String>,
}

/// Result of formatting.
#[derive(Debug, Clone, serde::Serialize)]
pub struct FormatOutput {
    /// Results per file
    pub files: Vec<FormatFileResult>,
    /// Number of files formatted/changed
    pub formatted_count: usize,
    /// Number of files with errors
    pub error_count: usize,
    /// Number of files already formatted
    pub unchanged_count: usize,
}

/// Format mock files at a path.
#[allow(clippy::needless_pass_by_value)] // owned input is the service API boundary
pub fn format_path(input: FormatInput) -> Result<FormatOutput, crate::FerrimockError> {
    let path = PathBuf::from(&input.path);
    crate::mp_ensure!(path.exists(), "Path does not exist: {}", input.path);

    let files = if path.is_file() {
        vec![path]
    } else {
        collect_mock_files(&path)?
    };

    let mut results = Vec::new();
    let mut formatted = 0;
    let mut errors = 0;
    let mut unchanged = 0;

    for file in files {
        match format_single_file(&file, input.check) {
            Ok(changed) => {
                if changed {
                    formatted += 1;
                } else {
                    unchanged += 1;
                }
                results.push(FormatFileResult {
                    path: file.display().to_string(),
                    changed,
                    error: None,
                });
            }
            Err(e) => {
                errors += 1;
                results.push(FormatFileResult {
                    path: file.display().to_string(),
                    changed: false,
                    error: Some(e.to_string()),
                });
            }
        }
    }

    Ok(FormatOutput {
        files: results,
        formatted_count: formatted,
        error_count: errors,
        unchanged_count: unchanged,
    })
}

/// Format content from a string.
#[allow(clippy::needless_pass_by_value)] // owned input is the service API boundary
pub fn format_content(input: FormatContentInput) -> Result<String, crate::FerrimockError> {
    match input.file_format.as_str() {
        "json" => format_json(&input.content),
        "yaml" | "yml" => format_yaml(&input.content),
        other => crate::mp_bail!("Unsupported format: {other}"),
    }
}

fn collect_mock_files(dir: &Path) -> Result<Vec<PathBuf>, crate::FerrimockError> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && matches!(ext, "json" | "yaml" | "yml")
            && !crate::config::is_records_path(&path)
        {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

fn format_single_file(path: &Path, check: bool) -> Result<bool, crate::FerrimockError> {
    let original = std::fs::read_to_string(path)?;

    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("yaml");

    let formatted = match ext {
        "json" => format_json(&original)?,
        "yaml" | "yml" => format_yaml(&original)?,
        _ => return Ok(false),
    };

    if formatted == original {
        return Ok(false);
    }

    if !check {
        std::fs::write(path, &formatted)?;
    }

    Ok(true)
}

/// Format a JSON mock file.
fn format_json(content: &str) -> Result<String, crate::FerrimockError> {
    let config: MockCollectionConfig =
        serde_json::from_str(content).map_err(|e| crate::mp_err!("JSON parse error: {e}"))?;
    let mut output = serde_json::to_string_pretty(&in_order(config)?)?;
    output.push('\n');
    Ok(output)
}

/// Format a YAML mock file. Its comments are lost.
fn format_yaml(content: &str) -> Result<String, crate::FerrimockError> {
    let config: MockCollectionConfig =
        crate::yaml::from_str(content).map_err(|e| crate::mp_err!("YAML parse error: {e}"))?;
    crate::config::json_yaml::to_yaml(&in_order(config)?)
}

/// A collection as one writes it: its fields in their order, templates laid out,
/// and JSON as JSON.
fn in_order(mut config: MockCollectionConfig) -> crate::Result<serde_json::Value> {
    for mock in &mut config.mocks {
        let responses = mock.responses.iter_mut().flat_map(|all| all.values_mut());
        let all = mock.response_config.iter_mut().chain(responses);
        for response in all.chain(&mut mock.refused) {
            match &mut response.body {
                Body::Template(text) => *text = format_body(text),
                Body::Text(text) => {
                    if let Some(value) = json_in(text, &response.headers) {
                        response.body = Body::Json(value);
                    }
                }
                _ => {}
            }
        }
    }
    let mut value = serde_json::to_value(&config)?;
    if let Some(mocks) = value.get_mut("mocks").and_then(|held| held.as_array_mut()) {
        mocks.iter_mut().for_each(sort_names);
    }
    Ok(value)
}

/// The JSON that a text says it is.
fn json_in(text: &str, headers: &FxHashMap<String, String>) -> Option<serde_json::Value> {
    let is_json = |(name, value): (&String, &String)| {
        name.eq_ignore_ascii_case("content-type") && value.contains("json")
    };
    if !headers.iter().any(is_json) {
        return None;
    }
    serde_json::from_str(text)
        .ok()
        .filter(|value: &serde_json::Value| value.is_object() || value.is_array())
}

/// Sort what has no order of its own, which is names of headers and the like.
fn sort_names(value: &mut serde_json::Value) {
    const UNORDERED: [&str; 5] = ["headers", "query", "body", "add", "jsonpath"];

    let Some(fields) = value.as_object_mut() else {
        return;
    };
    for (name, held) in fields {
        // What a client is sent is in the order it was written in.
        if name == "json" || name == "vars" {
            continue;
        }
        if UNORDERED.contains(&name.as_str())
            && let Some(names) = held.as_object_mut()
        {
            names.sort_keys();
        }
        sort_names(held);
    }
}
