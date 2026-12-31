//! Export mocks to HAR format

use super::ui;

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
    let (har, count) = ferrimock_ops::export_har(path, collection_filter.as_deref()).await?;
    tokio::fs::write(output, serde_json::to_string_pretty(&har)?).await?;

    crate::say!("{}  {}", ui::success(output), ui::count(count, "mock"));
    Ok(())
}
