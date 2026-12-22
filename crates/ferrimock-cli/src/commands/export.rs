//! Export mocks to HAR format

use super::ui;
use anyhow::Context;
use ferrimock::engine::MockRegistry;

pub async fn export_to_har(
    dir: Option<String>,
    output: String,
    collection_filter: Option<String>,
) -> anyhow::Result<()> {
    let path = dir.unwrap_or_else(crate::config::mocks_dir);
    export_to_har_from(std::path::Path::new(&path), &output, collection_filter).await
}

/// Write the mocks of a file or directory as a HAR file.
pub async fn export_to_har_from(
    path: &std::path::Path,
    output: &str,
    collection_filter: Option<String>,
) -> anyhow::Result<()> {
    use ferrimock::engine::export_mocks_to_har;

    let registry = MockRegistry::new();
    super::load_path(&registry, path)
        .await
        .context("Failed to load mocks")?;

    // Get mocks and optionally filter by collection
    let mocks = registry.get_all_mocks();
    let filtered_mocks: Vec<_> = if let Some(ref filter) = collection_filter {
        mocks
            .into_iter()
            .filter(|m| m.id.contains(filter))
            .collect()
    } else {
        mocks
    };

    anyhow::ensure!(!filtered_mocks.is_empty(), "there is no mock to export");
    let har = export_mocks_to_har(&filtered_mocks).context("Failed to export to HAR")?;

    // Write to file
    let content = serde_json::to_string_pretty(&har)?;
    tokio::fs::write(output, content).await?;

    crate::say!(
        "{}  {}",
        ui::success(output),
        ui::count(filtered_mocks.len(), "mock")
    );
    Ok(())
}
