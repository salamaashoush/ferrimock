//! Fake data HTTP server

use crate::commands::ui;

/// Start a fake data HTTP server
pub async fn serve_fake_data(
    port: u16,
    host: &str,
    cors: bool,
    open_browser: bool,
    verbose: bool,
) -> anyhow::Result<()> {
    let app = ferrimock_ops::fake::router(cors, verbose);
    let listener = ferrimock::server::Listeners::bind(host, port)
        .await
        .map_err(|e| anyhow::anyhow!("cannot listen on {host}:{port}: {e}"))?;
    let address = format!("http://{}", listener.local_addr()?);
    crate::say!("{}", ui::success(&address));
    for (route, does) in [
        ("GET  /fake/:generator", "values"),
        #[cfg(feature = "fake-media")]
        ("GET  /fake/image/:kind", "images"),
        #[cfg(feature = "fake-media")]
        ("GET  /fake/pdf", "PDFs"),
        ("POST /render", "templates"),
    ] {
        crate::say!("  {route:<24}{}", ui::dim(does));
    }
    if open_browser {
        let _ = open::that(&address);
    }
    ferrimock::server::serve_with_graceful_shutdown(listener, app, std::future::pending())?
        .await
        .map_err(|e| anyhow::anyhow!("Server error: {e}"))?;

    Ok(())
}
