use std::path::Path;
use std::sync::Arc;

use anyhow::Context as _;
use ferrimock::config::{
    DomainFilter, HarLoadOptions, HarLoader, MockCollectionConfig, MockConfig,
};
use ferrimock::engine::{MockRegistry, export_mocks_to_har};

use crate::load_path;

/// How to turn a HAR recording into mocks.
#[derive(Debug, Clone)]
pub struct ImportHar {
    pub input: String,
    pub output: String,
    /// `json` or `yaml`; see [`format_for`].
    pub format: String,
    pub exclude_preflight: bool,
    pub exclude_redirects: bool,
    pub strip_browser_headers: bool,
    pub normalize_urls: bool,
    pub allowed_domains: Vec<String>,
    pub exclude_static_assets: bool,
    pub strip_sensitive_headers: bool,
    pub strip_infrastructure_headers: bool,
    /// Put bodies over the threshold in files beside the output.
    pub extract_bodies: bool,
    pub body_threshold_kb: usize,
    pub sequence_repeated_requests: bool,
    pub preserve_latency: bool,
}

impl Default for ImportHar {
    fn default() -> Self {
        Self {
            input: String::new(),
            output: String::new(),
            format: "yaml".to_string(),
            exclude_preflight: true,
            exclude_redirects: true,
            strip_browser_headers: true,
            normalize_urls: true,
            allowed_domains: Vec::new(),
            exclude_static_assets: true,
            strip_sensitive_headers: true,
            strip_infrastructure_headers: true,
            extract_bodies: false,
            body_threshold_kb: 100,
            sequence_repeated_requests: true,
            preserve_latency: true,
        }
    }
}

/// The serialisation format an output path asks for.
///
/// YAML unless the caller named a JSON file. Writing YAML into `mocks.json`
/// produced a file the loader refused to read back, which is a confusing way to
/// find out the format was never inferred.
#[must_use]
pub fn format_for(output: &str) -> String {
    let is_json = Path::new(output)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
    (if is_json { "json" } else { "yaml" }).to_string()
}

/// The mocks of a recording. Writes nothing but the bodies it extracts.
///
/// # Errors
/// When the recording cannot be read.
pub async fn read_har(options: &ImportHar) -> anyhow::Result<Vec<MockConfig>> {
    let folder = Path::new(&options.output).parent();
    let domains: Vec<String> = options
        .allowed_domains
        .iter()
        .map(|domain| domain.to_lowercase())
        .collect();
    let domain_filter = (!domains.is_empty()).then(|| {
        Arc::new(move |host: &str| {
            let host = host.to_lowercase();
            domains
                .iter()
                .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
        }) as Arc<dyn DomainFilter>
    });
    let loader = HarLoader::with_options(HarLoadOptions {
        exclude_preflight: options.exclude_preflight,
        exclude_redirects: options.exclude_redirects,
        strip_browser_headers: options.strip_browser_headers,
        normalize_urls: options.normalize_urls,
        url_matching: None,
        domain_filter,
        exclude_static_assets: options.exclude_static_assets,
        strip_sensitive_headers: options.strip_sensitive_headers,
        strip_infrastructure_headers: options.strip_infrastructure_headers,
        extra_infrastructure_headers: None,
        strip_sensitive_query_params: options.strip_sensitive_headers,
        sequence_repeated_requests: options.sequence_repeated_requests,
        preserve_latency: options.preserve_latency,
        body_output_dir: folder
            .filter(|_| options.extract_bodies)
            .map(Path::to_path_buf),
        body_size_threshold: options.body_threshold_kb * 1024,
    });
    if let Some(folder) = folder {
        tokio::fs::create_dir_all(folder)
            .await
            .with_context(|| format!("Failed to create {}", folder.display()))?;
    }
    loader
        .load_from_file(&options.input)
        .await
        .with_context(|| format!("Failed to import {}", options.input))
}

/// Write the `mocks` that came out of a recording to the output of `options`.
///
/// # Errors
/// When the format is neither `json` nor `yaml`, or the file cannot be written.
pub async fn write_collection(
    options: &ImportHar,
    mocks: Vec<MockConfig>,
) -> anyhow::Result<MockCollectionConfig> {
    let name = Path::new(&options.input)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("HAR file");
    let collection = MockCollectionConfig {
        name: Some(format!("Converted from {name}")),
        description: Some(format!(
            "Auto-converted from HAR file on {}. Static mocks with exact URL matching.",
            jiff::Timestamp::now().strftime("%Y-%m-%d %H:%M:%S UTC")
        )),
        enabled: true,
        vars: None,
        mocks,
        world: None,
        machines: None,
        chaos: None,
        invariants: Vec::new(),
        conformance: std::collections::BTreeMap::new(),
    };
    let content = serialized(&collection, &options.format)?;
    tokio::fs::write(&options.output, content).await?;
    Ok(collection)
}

pub fn serialized(collection: &MockCollectionConfig, format: &str) -> anyhow::Result<String> {
    match format.to_lowercase().as_str() {
        "json" => Ok(serde_json::to_string_pretty(collection)?),
        "yaml" | "yml" => {
            ferrimock::yaml::to_string(collection).context("YAML serialization error")
        }
        _ => anyhow::bail!("Invalid format: {format}. Use 'json' or 'yaml'"),
    }
}

/// Turn a HAR recording into a mock file.
///
/// # Errors
/// When the recording cannot be read, or nothing in it is left to import.
pub async fn import_har(options: &ImportHar) -> anyhow::Result<MockCollectionConfig> {
    let mocks = read_har(options).await?;
    anyhow::ensure!(
        !mocks.is_empty(),
        "{} has no request to import, or all of them were left out",
        options.input
    );
    write_collection(options, mocks).await
}

/// The mocks of a file or directory as a HAR file, those with `filter` in their
/// id if there is one, and how many they are.
///
/// # Errors
/// When the mocks do not load, or there is none.
pub async fn export_har(path: &Path, filter: Option<&str>) -> anyhow::Result<(har::Har, usize)> {
    let registry = MockRegistry::new();
    load_path(&registry, path)
        .await
        .context("Failed to load mocks")?;
    let mut mocks = registry.get_all_mocks();
    mocks.retain(|mock| filter.is_none_or(|text| mock.id.contains(text)));
    anyhow::ensure!(!mocks.is_empty(), "there is no mock to export");
    let har = export_mocks_to_har(&mocks).context("Failed to export to HAR")?;
    Ok((har, mocks.len()))
}

#[cfg(test)]
mod tests {
    use super::format_for;

    #[test]
    fn the_output_extension_decides_the_format() {
        // Writing YAML into a file called `.json` produced something the mock
        // loader refused to read back, which is a confusing way to discover the
        // format was never inferred.
        assert_eq!(format_for("mocks.json"), "json");
        assert_eq!(format_for("mocks.JSON"), "json");
        assert_eq!(format_for("mocks.yaml"), "yaml");
        assert_eq!(format_for("mocks.yml"), "yaml");
        assert_eq!(format_for("mocks"), "yaml");
        assert_eq!(format_for("/tmp/a.b/mocks.json"), "json");
    }
}
