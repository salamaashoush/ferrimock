//! HTTP server with graceful shutdown

use axum::Router;
use axum::serve::ListenerExt;
use futures_util::FutureExt;
use std::net::SocketAddr;
use tokio::task::JoinHandle;

use super::Listeners;

/// Serve an Axum router with graceful shutdown
///
/// Starts an HTTP server on the given listeners and shuts down gracefully
/// when the shutdown signal resolves.
pub fn serve_with_graceful_shutdown(
    listeners: impl Into<Listeners>,
    app: Router,
    shutdown_signal: impl std::future::Future<Output = ()> + Send + 'static,
) -> crate::Result<JoinHandle<()>> {
    let shutdown_signal = shutdown_signal.boxed().shared();
    let servers = listeners.into().into_iter().map(move |listener| {
        // Enable TCP_NODELAY on every accepted connection to disable Nagle's
        // algorithm and eliminate latency on the final TCP segment.
        let listener = listener.tap_io(|tcp_stream: &mut tokio::net::TcpStream| {
            let _ = tcp_stream.set_nodelay(true);
        });
        let server = axum::serve(
            listener,
            app.clone()
                .into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown_signal.clone());
        async move {
            if let Err(e) = server.await {
                tracing::error!("Server error: {e}");
            }
        }
    });
    let servers = futures_util::future::join_all(servers);

    Ok(tokio::spawn(servers.map(drop)))
}
