//! The commands behind the `ferrimock` binary. [`crate::cli`] puts them together.

#[cfg(feature = "verify")]
pub mod check;
pub(crate) mod consolidate;
pub(crate) mod convert;
pub mod diff;
pub(crate) mod export;
pub mod fake;
pub(crate) mod format;
#[cfg(feature = "spec")]
pub mod learn;
pub(crate) mod list;
pub mod mcp;
pub mod mocks;
#[cfg(feature = "proxy")]
pub mod proxy;
pub(crate) mod recordings;
pub(crate) mod reload;
pub(crate) mod serve;
pub(crate) mod show;
pub(crate) mod test;
pub mod ui;
pub(crate) mod validate;
pub(crate) mod wizard;
#[cfg(feature = "spec")]
pub mod world;

#[cfg(feature = "proxy")]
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
