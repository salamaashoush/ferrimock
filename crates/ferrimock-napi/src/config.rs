//! Config file parsing — thin NAPI wrapper over ferrimock::services::config.

use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::path::PathBuf;

/// `mocks_dir` of a file is `mocksDir` here.
fn in_code(config: &ferrimock::services::config::FerrimockConfig) -> Result<serde_json::Value> {
    let config = serde_json::to_value(config).map_err(|e| Error::from_reason(e.to_string()))?;
    Ok(ferrimock::config::to_code(config, &[]).into())
}

/// Parse a ferrimock config file (YAML or JSON). Detects format from extension.
#[napi]
pub fn parse_config_file(file_path: PathBuf) -> Result<serde_json::Value> {
    let config = ferrimock::services::config::parse_config_file(&file_path)
        .map_err(|e| Error::from_reason(e.to_string()))?;
    in_code(&config)
}

/// Parse a ferrimock config from a string with explicit format ("yaml", "json").
#[napi]
pub fn parse_config_string(content: String, format: String) -> Result<serde_json::Value> {
    let config = ferrimock::services::config::parse_config_string(&content, &format)
        .map_err(|e| Error::from_reason(e.to_string()))?;
    in_code(&config)
}

/// Auto-discover a ferrimock config file in the given directory.
/// Returns the path if found, null otherwise.
#[napi]
pub fn discover_config_file(dir: Option<String>) -> Option<String> {
    let dir = dir.unwrap_or_else(|| ".".into());
    ferrimock::services::config::discover_config_file(&dir)
}
