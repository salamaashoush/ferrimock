//! The commands behind the `ferrimock` binary. [`crate::cli`] puts them together.

use std::path::Path;

pub mod check;
pub(crate) mod consolidate;
pub(crate) mod convert;
pub(crate) mod create;
pub mod diff;
pub(crate) mod export;
pub mod fake;
pub(crate) mod format;
pub mod learn;
pub(crate) mod list;
pub mod mcp;
pub mod mocks;
pub mod proxy;
pub(crate) mod recordings;
pub(crate) mod reload;
pub(crate) mod serve;
pub(crate) mod show;
pub(crate) mod test;
pub mod ui;
pub(crate) mod validate;
pub(crate) mod wizard;
pub mod world;

/// The address of a host, IPv4 if it has one: what `localhost` in a URL ends
/// up at may be either, and clients try both only when nothing listens.
pub(crate) async fn address_of(host: &str, port: u16) -> anyhow::Result<std::net::SocketAddr> {
    let mut found: Vec<_> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| anyhow::anyhow!("cannot listen on {host}:{port}: {e}"))?
        .collect();
    found.sort_by_key(std::net::SocketAddr::is_ipv6);
    found
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("{host} has no address"))
}

/// Listen on a host name or address, for the loopback on both of its addresses.
pub(crate) async fn listen(host: &str, port: u16) -> anyhow::Result<ferrimock::server::Listeners> {
    ferrimock::server::Listeners::bind(host, port)
        .await
        .map_err(|e| anyhow::anyhow!("cannot listen on {host}:{port}: {e}"))
}

/// Wait for Ctrl-C, or for the signal a supervisor stops programs with.
pub(crate) async fn shutdown_signal() {
    let interrupted = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminated) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = interrupted => {}
                _ = terminated.recv() => {}
            }
            return;
        }
    }
    drop(interrupted.await);
}

/// Load a mock file, an API description, or everything in a directory.
pub(crate) async fn load_path(
    registry: &ferrimock::engine::MockRegistry,
    path: &Path,
) -> anyhow::Result<usize> {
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
pub(crate) fn described_api(path: &Path) -> Option<ferrimock::config::MockCollectionConfig> {
    if !path.is_file() {
        return None;
    }
    let extension = path.extension()?.to_str()?;
    let mount = if matches!(extension, "graphql" | "gql") {
        serde_json::json!({ "id": "graphql", "match": { "POST": "/graphql" }, "serve": "graphql" })
    } else {
        let text = std::fs::read_to_string(path).ok()?;
        let content: serde_json::Value = match extension {
            "yaml" | "yml" => ferrimock::yaml::from_str(&text).ok()?,
            "json" => serde_json::from_str(&text).ok()?,
            _ => return None,
        };
        content.get("openapi")?;
        serde_json::json!({ "id": "api", "match": { "url": "/" }, "serve": "rest" })
    };
    let schema = std::fs::canonicalize(path).ok()?;
    serde_json::from_value(serde_json::json!({
        "world": { "schemas": [schema] },
        "mocks": [mount],
    }))
    .ok()
}
