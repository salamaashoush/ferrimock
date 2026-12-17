use ferrimock::services::serve::ServeHandle;
use napi::bindgen_prelude::*;
use napi_derive::napi;
use std::sync::{Mutex, OnceLock};

static RUNNING_SERVERS: OnceLock<Mutex<Vec<ServeHandle>>> = OnceLock::new();

fn server_handles() -> &'static Mutex<Vec<ServeHandle>> {
    RUNNING_SERVERS.get_or_init(|| Mutex::new(Vec::new()))
}

#[napi(object, namespace = "services")]
pub struct JsServeInput {
    pub port: Option<u32>,
    pub host: Option<String>,
    pub mocks_dir: Option<String>,
    pub mock_file: Option<String>,
    pub watch: Option<bool>,
    pub cors: Option<bool>,
    pub verbose: Option<bool>,
    /// Explain unmatched requests in the 404 body. Defaults to true — this
    /// server is a developer tool, so a miss should say why.
    pub explain_unmatched: Option<bool>,
}

#[napi(object, namespace = "services")]
pub struct JsServeResult {
    pub port: u32,
    pub url: String,
}

/// Start a standalone mock server using the service layer.
///
/// Returns the URL and port. The handle is retained until `stopAllServers()` is
/// called or the process exits so `ServeHandle::drop` can flush persisted state.
/// For per-server control, use the `FerrimockServer` class instead.
#[napi(namespace = "services")]
pub async fn serve(input: JsServeInput) -> Result<JsServeResult> {
    let handle = ferrimock::services::serve::start(ferrimock::services::serve::ServeInput {
        port: input.port.unwrap_or(3006) as u16,
        host: input.host.unwrap_or_else(|| "127.0.0.1".into()),
        mocks_dir: input.mocks_dir,
        mock_file: input.mock_file,
        watch: input.watch.unwrap_or(false),
        cors: input.cors.unwrap_or(false),
        enable_management_endpoints: false,
        log_matches: false,
        verbose: input.verbose.unwrap_or(false),
        explain_unmatched: input.explain_unmatched.unwrap_or(true),
    })
    .await
    .map_err(|e| Error::from_reason(e.to_string()))?;

    let result = JsServeResult {
        port: u32::from(handle.port),
        url: handle.url.clone(),
    };

    if let Ok(mut guard) = server_handles().lock() {
        guard.push(handle);
    }

    Ok(result)
}

/// Stop and drop all servers started via `services.serve()`.
#[napi(namespace = "services")]
pub fn stop_all_servers() -> u32 {
    if let Ok(mut guard) = server_handles().lock() {
        let count = u32::try_from(guard.len()).unwrap_or(u32::MAX);
        guard.clear();
        count
    } else {
        0
    }
}
