//! Standalone mock server

use super::ui;

/// Configuration for the mock server
pub struct MockServerConfig {
    pub port: u16,
    pub host: String,
    pub mocks_dir: Option<String>,
    pub mock_file: Option<String>,
    pub watch: bool,
    pub cors: bool,
    pub enable_render_endpoint: bool,
    pub log_matches: bool,
    pub verbose: bool,
    pub open_browser: bool,
    pub explain_unmatched: bool,
}

/// Start a standalone mock server
pub async fn serve_mock_server(config: MockServerConfig) -> anyhow::Result<()> {
    let mocks = config
        .mocks_dir
        .or(config.mock_file)
        .unwrap_or_else(crate::config::mocks_dir);
    let server = ferrimock_ops::MockServer::bind(ferrimock_ops::MockServerConfig {
        port: config.port,
        host: config.host,
        mocks: Some(mocks.clone().into()),
        watch: config.watch,
        cors: config.cors,
        enable_render_endpoint: config.enable_render_endpoint,
        log_matches: config.log_matches,
        verbose: config.verbose,
        explain_unmatched: config.explain_unmatched,
    })
    .await?;
    crate::say!(
        "{}  {} from {}",
        ui::success(&server.address),
        ui::count(server.count, "mock"),
        ui::path(&mocks)
    );
    let also = if config.watch {
        "watching for changes, "
    } else {
        ""
    };
    crate::say!("{}", ui::dim(&format!("  {also}Ctrl-C stops")));
    if config.open_browser {
        let _ = open::that(&server.address);
    }
    if let Some(path) = server.run(super::shutdown_signal()).await? {
        crate::say!(
            "{}",
            ui::success(&format!("World state written to {}", path.display()))
        );
    }
    Ok(())
}
