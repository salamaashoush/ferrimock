use std::path::Path;

use ferrimock::config::MockCollectionConfig;
use ferrimock::engine::MockRegistry;

/// Where mocks are, unless a caller knows better: the `MOCKS_DIR` variable, then
/// `mocks/collections` if there is one, then `mocks`.
#[must_use]
pub fn mocks_dir() -> String {
    std::env::var("MOCKS_DIR")
        .ok()
        .filter(|dir| !dir.trim().is_empty())
        .unwrap_or_else(|| {
            let nested = "mocks/collections";
            let found = Path::new(nested).is_dir();
            (if found { nested } else { "mocks" }).to_string()
        })
}

/// Load a mock file, an API description, or everything in a directory.
///
/// # Errors
/// When a file cannot be read, is wrong, or needs a feature that is off.
pub async fn load_path(registry: &MockRegistry, path: &Path) -> anyhow::Result<usize> {
    ferrimock::config::ensure_supported(path)?;
    let loaded = if let Some(collection) = described_api(path) {
        registry.load_collection(collection, path).await
    } else if path.is_file() {
        registry.load_collection_file(path).await
    } else {
        registry.load_from_directory(path).await
    };
    loaded.map_err(|e| anyhow::anyhow!("{e}"))
}

/// The mocks that serve `path`, if it describes an API rather than mocks.
#[must_use]
pub fn described_api(path: &Path) -> Option<MockCollectionConfig> {
    if !path.is_file() {
        return None;
    }
    let extension = path.extension()?.to_str()?;
    let mount = if matches!(extension, "graphql" | "gql") {
        serde_json::json!({ "id": "graphql", "serve": "graphql", "at": "/graphql" })
    } else {
        let text = std::fs::read_to_string(path).ok()?;
        let content: serde_json::Value = match extension {
            "yaml" | "yml" => ferrimock::yaml::from_str(&text).ok()?,
            "json" => serde_json::from_str(&text).ok()?,
            _ => return None,
        };
        content.get("openapi")?;
        serde_json::json!({ "id": "api", "serve": "rest", "at": "/" })
    };
    let schema = std::fs::canonicalize(path).ok()?;
    let collection = serde_json::json!({
        "world": { "schemas": [schema] },
        "mocks": [mount],
    });
    MockCollectionConfig::from_json(&collection.to_string()).ok()
}
