//! Mock server service — start/stop a mock HTTP server.

use crate::engine::{MockMatcher, MockRegistry};
use std::sync::Arc;

/// Input configuration for starting the mock server.
#[derive(Debug, Clone)]
pub struct ServeInput {
    /// Port to listen on (0 = random available port)
    pub port: u16,
    /// Host to bind to
    pub host: String,
    /// Directory containing mock collection files (YAML/JSON/HAR)
    pub mocks_dir: Option<String>,
    /// Specific mock file to load
    pub mock_file: Option<String>,
    /// Watch for file changes and hot-reload
    pub watch: bool,
    /// Enable CORS headers
    pub cors: bool,
    /// Enable template render and mock list endpoints
    pub enable_management_endpoints: bool,
    /// Log mock match details for every request
    pub log_matches: bool,
    /// Enable verbose request logging
    pub verbose: bool,
    /// Explain unmatched requests in the 404 body (costs a registry walk per miss)
    pub explain_unmatched: bool,
}

impl Default for ServeInput {
    fn default() -> Self {
        Self {
            port: 3006,
            host: "127.0.0.1".into(),
            mocks_dir: None,
            mock_file: None,
            watch: false,
            cors: false,
            enable_management_endpoints: false,
            log_matches: false,
            verbose: false,
            explain_unmatched: false,
        }
    }
}

/// Result from loading mocks into the server.
#[derive(Debug, Clone)]
pub struct LoadResult {
    /// Number of mocks loaded
    pub count: usize,
    /// Source path (directory or file)
    pub source: String,
}

/// Handle to a running mock server.
pub struct ServeHandle {
    /// The mock registry (shared, can be used to add/remove mocks at runtime)
    pub registry: Arc<MockRegistry>,
    /// The mock matcher
    pub matcher: MockMatcher,
    /// Actual port the server is listening on
    pub port: u16,
    /// Full URL the server is listening on
    pub url: String,
    /// Shutdown signal sender
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl ServeHandle {
    /// Stop the server gracefully.
    ///
    /// Stopping is when a world configured to outlive the process is written:
    /// the delta is the whole of its state, so keeping it current on disk
    /// would mean rewriting all of it on every mutation. Runs once — a handle
    /// stopped explicitly and then dropped does not write twice.
    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
            // A world nobody asked to persist answers `false` and touches no
            // disk. A failure here must not derail shutdown, so it is reported
            // rather than returned: this is also the `Drop` path.
            if let Err(error) = self.registry.world().persist() {
                tracing::warn!("world state not written: {error}");
            }
        }
    }

    /// Check if the server is still running.
    pub fn is_running(&self) -> bool {
        self.shutdown_tx.is_some()
    }
}

impl Drop for ServeHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Load mocks from directory and/or file into a registry.
///
/// Returns the registry, list of load results, and total count.
pub async fn load_mocks(
    registry: &MockRegistry,
    mocks_dir: Option<&str>,
    mock_file: Option<&str>,
) -> Result<Vec<LoadResult>, crate::FerrimockError> {
    let mut results = Vec::new();

    // Load from directory
    if let Some(dir) = mocks_dir {
        let count = registry
            .load_from_directory(dir)
            .await
            .map_err(|e| crate::mp_err!(e))?;
        results.push(LoadResult {
            count,
            source: dir.to_string(),
        });
    } else if mock_file.is_none() {
        // Default directory if none was given
        let default_dir =
            std::env::var("MOCKS_DIR").unwrap_or_else(|_| "mocks/collections".to_string());
        let count = registry
            .load_from_directory(&default_dir)
            .await
            .map_err(|e| crate::mp_err!(e))?;
        results.push(LoadResult {
            count,
            source: default_dir,
        });
    }

    // Load specific file
    if let Some(file) = mock_file {
        let path = std::path::Path::new(file);
        let count = registry
            .load_collection_file(path)
            .await
            .map_err(|e| crate::mp_err!(e))?;
        results.push(LoadResult {
            count,
            source: file.to_string(),
        });
    }

    Ok(results)
}

/// Start a mock server with the given configuration.
///
/// Returns a [`ServeHandle`] that can be used to control the server.
pub async fn start(input: ServeInput) -> Result<ServeHandle, crate::FerrimockError> {
    let registry = Arc::new(MockRegistry::new());

    // Load mocks
    load_mocks(
        &registry,
        input.mocks_dir.as_deref(),
        input.mock_file.as_deref(),
    )
    .await?;

    // Set up hot reload if enabled
    if input.watch {
        let collections_dir = input.mocks_dir.clone().unwrap_or_else(|| {
            std::env::var("MOCKS_DIR").unwrap_or_else(|_| "mocks/collections".to_string())
        });
        init_hot_reload(&collections_dir, Arc::clone(&registry))?;
    }

    // Create matcher
    let matcher = MockMatcher::new((*registry).clone());
    matcher.set_explain_unmatched(input.explain_unmatched);
    // Nothing downstream of a standalone server, so every miss is a real one
    // and worth keeping for the run-level report.
    matcher.set_track_unmatched(true);

    // Bind listener
    let listeners = crate::server::Listeners::bind(&input.host, input.port).await?;
    let actual_port = listeners.local_addr()?.port();
    let url = if input.host.contains(':') && !input.host.starts_with('[') {
        format!("http://[{}]:{actual_port}", input.host)
    } else {
        format!("http://{}:{actual_port}", input.host)
    };

    // Build router
    let app = router(
        Arc::clone(&registry),
        matcher.clone(),
        input.cors,
        input.verbose,
    );

    // Shutdown channel
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    // Spawn server
    crate::server::serve_with_graceful_shutdown(listeners, app, async {
        let _ = shutdown_rx.await;
    })?;

    Ok(ServeHandle {
        registry,
        matcher,
        port: actual_port,
        url,
        shutdown_tx: Some(shutdown_tx),
    })
}

/// The router of the mock server, for a host that has one of its own.
pub fn router(
    registry: Arc<MockRegistry>,
    matcher: MockMatcher,
    cors: bool,
    verbose: bool,
) -> axum::Router {
    use axum::routing::any;
    use tower_http::trace::TraceLayer;

    let state = Arc::new(ServerState { matcher, registry });

    let mut app = axum::Router::new().fallback(any(mock_handler));

    if cors {
        app = app.layer(axum::middleware::from_fn(across_origins));
    }

    if verbose {
        app = app.layer(TraceLayer::new_for_http());
    }

    app.with_state(state)
}

#[cfg(feature = "hot-reload")]
fn init_hot_reload(
    collections_dir: &str,
    registry: Arc<MockRegistry>,
) -> Result<(), crate::FerrimockError> {
    use crate::server::hot_reload::{HotReloadConfig, HotReloadManager};
    use std::path::PathBuf;

    let collections_path = PathBuf::from(collections_dir);
    if !collections_path.exists() {
        return Ok(());
    }

    let hot_reload_config = HotReloadConfig { debounce_ms: 300 };
    let mut manager = HotReloadManager::new(registry, vec![collections_path], hot_reload_config)?;
    manager.start_watching()?;
    manager.spawn();
    Ok(())
}

#[cfg(not(feature = "hot-reload"))]
fn init_hot_reload(
    _collections_dir: &str,
    _registry: Arc<MockRegistry>,
) -> Result<(), crate::FerrimockError> {
    Err(crate::mp_err!(
        "Hot reload requires the `hot-reload` feature"
    ))
}

// -- Internal server implementation --

#[derive(Clone)]
struct ServerState {
    matcher: MockMatcher,
    #[allow(dead_code)]
    registry: Arc<MockRegistry>,
}

/// Whether the request is a WebSocket upgrade handshake.
fn is_ws_upgrade(method: &http::Method, headers: &http::HeaderMap) -> bool {
    method == http::Method::GET
        && headers
            .get(http::header::UPGRADE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
        && headers
            .get(http::header::CONNECTION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                v.split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case("upgrade"))
            })
}

/// Canonical mock entry point for full axum requests.
///
/// Shared by every mock server router: branches to the WebSocket
/// upgrade path BEFORE buffering the request body; everything else
/// buffers and delegates to [`respond`].
pub async fn handle_request(
    matcher: &MockMatcher,
    req: axum::extract::Request,
) -> axum::response::Response {
    use axum::extract::FromRequestParts;

    if is_ws_upgrade(req.method(), req.headers()) {
        // Upgrade requests carry no body; match first, extract second
        // (WebSocketUpgrade is FromRequestParts, so a matched request
        // can still be reassembled if extraction fails).
        let ws_match = matcher
            .find_match(
                req.method(),
                req.uri().path(),
                req.uri().query(),
                req.headers(),
                None,
            )
            .filter(|m| {
                m.mock
                    .streaming
                    .as_ref()
                    .is_some_and(crate::types::StreamingResponse::is_ws)
            });

        if let Some(mock_match) = ws_match {
            let (mut parts, body) = req.into_parts();
            if let Ok(upgrade) =
                axum::extract::ws::WebSocketUpgrade::from_request_parts(&mut parts, &()).await
            {
                return crate::server::ws::upgrade_response(
                    upgrade,
                    mock_match,
                    &parts.method,
                    &parts.uri,
                    &parts.headers,
                    &matcher.streaming_connections(),
                );
            }
            // Not actually upgradable (e.g. missing hyper OnUpgrade
            // extension); fall through to the buffered path.
            let req = axum::extract::Request::from_parts(parts, body);
            return buffered_respond(matcher, req).await;
        }

        // GraphQL subscriptions over WebSocket (`Sec-WebSocket-Protocol: graphql-transport-ws`)
        // backed by any `serve: graphql` mock at this path.
        #[cfg(feature = "spec")]
        if let Some(gql_match) = matcher.find_graphql_endpoint_match(
            None,
            req.uri().path(),
            req.uri().query(),
            req.headers(),
        ) && let Some(backend) = crate::spec::emit::live::graphql_backend_for(&gql_match.mock)
        {
            let (mut parts, body) = req.into_parts();
            if let Ok(upgrade) =
                axum::extract::ws::WebSocketUpgrade::from_request_parts(&mut parts, &()).await
            {
                return crate::server::graphql_sub::ws_upgrade_response(
                    upgrade,
                    backend,
                    Arc::clone(matcher.registry().apq_store()),
                    gql_match.mock.id.as_str(),
                    &parts.headers,
                    &matcher.streaming_connections(),
                );
            }
            let req = axum::extract::Request::from_parts(parts, body);
            return buffered_respond(matcher, req).await;
        }
        // No WS mock matched: 426 when the upgrade hit a non-WS mock is
        // handled inside respond(); unmatched upgrades 404 like any request.
    }

    buffered_respond(matcher, req).await
}

/// Let pages of any origin read every answer.
///
/// A browser takes `*` for no name of a header where a request has credentials,
/// nor ever for `Authorization`, so they are all named. Only what it sends ahead
/// of a request is answered here: an `OPTIONS` of a client goes to the mocks.
pub async fn across_origins(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use http::header::{
        ACCESS_CONTROL_ALLOW_CREDENTIALS as CREDENTIALS, ACCESS_CONTROL_ALLOW_HEADERS as HEADERS,
        ACCESS_CONTROL_ALLOW_METHODS as METHODS, ACCESS_CONTROL_ALLOW_ORIGIN as ORIGIN,
        ACCESS_CONTROL_EXPOSE_HEADERS as EXPOSED, ACCESS_CONTROL_REQUEST_HEADERS,
        ACCESS_CONTROL_REQUEST_METHOD,
    };

    let [origin, ahead, wanted] = [
        http::header::ORIGIN,
        ACCESS_CONTROL_REQUEST_METHOD,
        ACCESS_CONTROL_REQUEST_HEADERS,
    ]
    .map(|name| request.headers().get(name).cloned());
    let Some(origin) = origin else {
        return next.run(request).await;
    };
    let ahead = ahead.filter(|_| request.method() == http::Method::OPTIONS);
    let mut response = if ahead.is_some() {
        http::Response::default()
    } else {
        next.run(request).await
    };
    let names = response.headers().keys().map(http::HeaderName::as_str);
    let names = names.collect::<Vec<_>>().join(", ");
    let headers = response.headers_mut();
    // A mock that says one of them itself tests just that.
    if let Some(method) = ahead {
        headers.entry(METHODS).or_insert(method);
        if let Some(wanted) = wanted {
            headers.entry(HEADERS).or_insert(wanted);
        }
    } else if let Ok(names) = http::HeaderValue::from_str(&names) {
        headers.entry(EXPOSED).or_insert(names);
    }
    if !headers.contains_key(&ORIGIN) {
        headers.insert(ORIGIN, origin);
        headers.insert(CREDENTIALS, http::HeaderValue::from_static("true"));
        headers.append(http::header::VARY, http::HeaderValue::from_static("origin"));
    }
    response
}

async fn buffered_respond(
    matcher: &MockMatcher,
    req: axum::extract::Request,
) -> axum::response::Response {
    let (parts, body) = req.into_parts();

    let is_bodyless_method = matches!(
        parts.method,
        http::Method::GET | http::Method::HEAD | http::Method::OPTIONS
    ) && !parts.headers.contains_key(http::header::CONTENT_LENGTH)
        && !parts.headers.contains_key(http::header::TRANSFER_ENCODING);

    let skip_body = is_bodyless_method
        || (!matcher.registry().has_body_dependent_mocks()
            && !matcher.registry().has_any_call_tracking());

    let body_bytes = if skip_body {
        None
    } else {
        match axum::body::to_bytes(body, LARGEST_BODY).await {
            Ok(bytes) => Some(bytes),
            Err(e) => return refused_body(&e),
        }
    };
    let body_ref = body_bytes
        .as_ref()
        .filter(|b| !b.is_empty())
        .map(std::convert::AsRef::as_ref);

    let (path, query) = (parts.uri.path(), parts.uri.query());
    if parts.method == http::Method::HEAD
        // Not `find_match`, which counts as a use of what it finds.
        && matcher
            .explain(&parts.method, path, query, &parts.headers, None)
            .matched()
            .is_none()
    {
        // What has an answer to GET has one to HEAD: the same without its body.
        let get = http::Method::GET;
        let response = respond(matcher, &get, path, query, &parts.headers, body_ref).await;
        return without_body(response);
    }
    respond(
        matcher,
        &parts.method,
        path,
        query,
        &parts.headers,
        body_ref,
    )
    .await
}

/// What a mock that reads bodies has room for. More is refused and not left out,
/// or a mock would take a large upload for an empty one.
const LARGEST_BODY: usize = 512 * 1024 * 1024;

fn refused_body(error: &axum::Error) -> axum::response::Response {
    use axum::response::IntoResponse;

    let is_large = std::error::Error::source(error)
        .is_some_and(<dyn std::error::Error>::is::<http_body_util::LengthLimitError>);
    let (status, why) = if is_large {
        (
            http::StatusCode::PAYLOAD_TOO_LARGE,
            format!("ferrimock holds bodies of up to {LARGEST_BODY} bytes"),
        )
    } else {
        (http::StatusCode::BAD_REQUEST, error.to_string())
    };
    (status, axum::Json(serde_json::json!({ "error": why }))).into_response()
}

fn without_body(response: axum::response::Response) -> axum::response::Response {
    use axum::body::HttpBody as _;

    let (mut parts, body) = response.into_parts();
    if let Some(size) = body.size_hint().exact() {
        parts
            .headers
            .entry(http::header::CONTENT_LENGTH)
            .or_insert(size.into());
    }
    http::Response::from_parts(parts, axum::body::Body::empty())
}

/// A response that fails the request at the transport, for
/// [`MockAction::NetworkError`](crate::engine::MockAction::NetworkError).
///
/// The body errors on its first read, before hyper has written the head, so the
/// connection closes with no response at all: fetch raises a `TypeError`, curl
/// reports an empty reply, the same as a port nothing listens on.
pub fn network_error_response(mock_id: &str) -> axum::response::Response {
    use axum::response::IntoResponse;

    let aborted = futures_util::stream::once(async {
        Err::<bytes::Bytes, std::io::Error>(std::io::Error::other(
            "ferrimock simulated network error",
        ))
    });
    http::Response::builder()
        .status(http::StatusCode::OK)
        .header("X-Mock-Id", mock_id)
        .body(axum::body::Body::from_stream(aborted))
        .unwrap_or_else(|_| {
            (
                http::StatusCode::INTERNAL_SERVER_ERROR,
                "Response build error",
            )
                .into_response()
        })
}

/// A body that is sent as its pieces come.
pub(crate) fn streamed_body(stream: Option<&crate::types::BodyStream>) -> Option<axum::body::Body> {
    let pieces = stream?.take()?;
    let pieces = futures_util::stream::unfold(pieces, |mut pieces| async move {
        let piece = pieces.recv().await?;
        Some((piece, pieces))
    });
    Some(axum::body::Body::from_stream(pieces))
}

/// Stream `prefix` bytes and then abort the connection with a `ConnectionReset` error
/// so HTTP/1.1 clients observe a partial body followed by a broken stream.
fn truncated_reset_body(prefix: bytes::Bytes) -> axum::body::Body {
    let stream = futures_util::stream::unfold((Some(prefix), 0u8), |(mut pref, step)| async move {
        match step {
            0 => {
                let chunk = pref.take().unwrap_or_default();
                Some((Ok::<bytes::Bytes, std::io::Error>(chunk), (pref, 1)))
            }
            1 => {
                // Allow hyper to flush the response head and prefix chunk before tearing down.
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                Some((
                    Err(std::io::Error::new(
                        std::io::ErrorKind::ConnectionReset,
                        "ferrimock chaos truncate_body reset",
                    )),
                    (pref, 2),
                ))
            }
            _ => None,
        }
    });
    axum::body::Body::from_stream(stream)
}

/// Stream `body` in chunks paced asynchronously to `bytes_per_sec`.
fn throttled_body(body: bytes::Bytes, bytes_per_sec: u64) -> axum::body::Body {
    if body.is_empty() || bytes_per_sec == 0 {
        return axum::body::Body::from(body);
    }
    #[allow(clippy::cast_possible_truncation)]
    let target_chunk = (bytes_per_sec / 20).clamp(1, 16 * 1024) as usize;
    let chunk_size = target_chunk.min((body.len() / 4).max(1)).max(1);
    let start = tokio::time::Instant::now();

    let stream = futures_util::stream::unfold(
        (body, 0usize, 0u64, start),
        move |(data, offset, mut sent, start)| async move {
            if offset >= data.len() {
                return None;
            }
            let end = (offset + chunk_size).min(data.len());
            let chunk = data.slice(offset..end);
            sent = sent.saturating_add(chunk.len() as u64);
            #[allow(clippy::cast_precision_loss)]
            let target_secs = (sent as f64) / (bytes_per_sec as f64);
            let target = std::time::Duration::from_secs_f64(target_secs.min(365.0 * 24.0 * 3600.0));
            if let Some(remaining) = target.checked_sub(start.elapsed()) {
                tokio::time::sleep(remaining).await;
            }
            Some((
                Ok::<bytes::Bytes, std::io::Error>(chunk),
                (data, end, sent, start),
            ))
        },
    );
    axum::body::Body::from_stream(stream)
}

/// Whether a parsed JSON array looks like a GraphQL batch request
/// (`[{ "query": ... }, { "extensions": { "persistedQuery": ... } }]`).
fn is_graphql_batch_items(items: &[serde_json::Value]) -> bool {
    !items.is_empty()
        && items.iter().all(|item| {
            item.is_object()
                && (item.get("query").is_some()
                    || item.get("operationName").is_some()
                    || item
                        .get("extensions")
                        .and_then(|e| e.get("persistedQuery"))
                        .is_some())
        })
}

/// Detect whether a GraphQL query string selects a `mutation` operation.
fn is_graphql_mutation_query(query: &str, operation_name: Option<&str>) -> bool {
    #[cfg(feature = "graphql")]
    {
        crate::graphql::document::ParsedDocument::parse(query)
            .is_ok_and(|doc| doc.is_mutation(operation_name))
    }
    #[cfg(not(feature = "graphql"))]
    {
        let _ = operation_name;
        let mut s = query;
        loop {
            s = s.trim_start();
            if let Some(rest) = s.strip_prefix('#') {
                match rest.find('\n') {
                    Some(idx) => s = rest.get(idx + 1..).unwrap_or(""),
                    None => return false,
                }
            } else {
                break;
            }
        }
        s.starts_with("mutation ") || s.starts_with("mutation{") || s.starts_with("mutation(")
    }
}

/// Build a GraphQL-over-HTTP `405 Method Not Allowed` response for mutations sent over `GET`.
fn graphql_get_mutation_not_allowed() -> axum::response::Response {
    use axum::response::IntoResponse;
    use http::header;

    let body = serde_json::json!({
        "errors": [{ "message": "Mutations are not allowed over HTTP GET" }]
    });
    (
        http::StatusCode::METHOD_NOT_ALLOWED,
        [
            (header::ALLOW, "POST"),
            (header::CONTENT_TYPE, "application/json"),
        ],
        body.to_string(),
    )
        .into_response()
}

/// Canonical mock-response builder shared by every mock server.
///
/// Used by this service, the NAPI `FerrimockServer.listen()` path, and the CLI:
/// matches the request, generates the dynamic response, and builds an axum
/// response with the `X-Mock-Id` header. Single source of truth — do not reimplement.
pub async fn respond(
    matcher: &MockMatcher,
    method: &http::Method,
    path: &str,
    query: Option<&str>,
    headers: &http::HeaderMap,
    body: Option<&[u8]>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    use http::header;

    // GraphQL JSON array batching: `POST` with `[{...}, {...}]` fans out each
    // element independently through `respond_single` so a single HTTP request
    // can hit mixed hand-written GraphQL mocks and `serve: graphql` backends.
    if *method == http::Method::POST
        && let Some(raw) = body
        && raw.iter().copied().find(|b| !b.is_ascii_whitespace()) == Some(b'[')
        && let Ok(serde_json::Value::Array(items)) =
            serde_json::from_slice::<serde_json::Value>(raw)
        && is_graphql_batch_items(&items)
        && matcher
            .find_graphql_endpoint_match(Some(method), path, query, headers)
            .is_some()
    {
        let mut results = Vec::with_capacity(items.len());
        for item in &items {
            let item_bytes = match serde_json::to_vec(item) {
                Ok(b) => b,
                Err(e) => {
                    results.push(serde_json::json!({
                        "errors": [{ "message": format!("Failed to encode batch item: {e}") }]
                    }));
                    continue;
                }
            };
            let sub_resp =
                respond_single(matcher, method, path, query, headers, Some(&item_bytes)).await;
            let bytes = axum::body::to_bytes(sub_resp.into_body(), 10 * 1024 * 1024)
                .await
                .unwrap_or_default();
            let parsed = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or_else(|_| {
                let text = String::from_utf8_lossy(&bytes);
                serde_json::json!({ "errors": [{ "message": text }] })
            });
            results.push(parsed);
        }
        let payload = serde_json::to_string(&results).unwrap_or_else(|_| "[]".to_string());
        return (
            http::StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            payload,
        )
            .into_response();
    }

    respond_single(matcher, method, path, query, headers, body).await
}

#[allow(clippy::too_many_lines)]
async fn respond_single(
    matcher: &MockMatcher,
    method: &http::Method,
    path: &str,
    query: Option<&str>,
    headers: &http::HeaderMap,
    body: Option<&[u8]>,
) -> axum::response::Response {
    use crate::engine::types::ResponseGeneratorExt;
    use axum::body::Body;
    use axum::response::IntoResponse;
    use http::header;

    fn unmatched(
        matcher: &MockMatcher,
        method: &http::Method,
        path: &str,
        query: Option<&str>,
        headers: &http::HeaderMap,
        req_body: Option<&[u8]>,
        via_passthrough: bool,
    ) -> axum::response::Response {
        let mut body = serde_json::json!({
            "error": "No matching mock found",
            "method": method.as_str(),
            "path": path,
            "query": query
        });

        // Explaining a miss walks the whole registry, so only developer-facing
        // servers opt in; a proxy forwarding misses upstream must not pay it.
        if !via_passthrough && matcher.explains_unmatched() {
            let report = matcher.explain_closest(method, path, query, headers, req_body, 3);
            let near: Vec<serde_json::Value> = report
                .near_misses(3)
                .iter()
                .map(|attempt| {
                    serde_json::json!({
                        "mockId": attempt.mock_id,
                        "priority": attempt.priority,
                        "enabled": attempt.enabled,
                        "failed": attempt.failures().map(ToString::to_string).collect::<Vec<_>>(),
                    })
                })
                .collect();
            tracing::debug!("{}", report.summary());
            if let Some(map) = body.as_object_mut() {
                map.insert("explanation".to_string(), report.summary().into());
                if !near.is_empty() {
                    map.insert("nearMisses".to_string(), near.into());
                }
            }
        }
        let mut response = (
            http::StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "application/json")],
            body.to_string(),
        )
            .into_response();
        // Embedders with an upstream (proxies) key off this header to
        // forward the request instead of serving the 404.
        if via_passthrough && let Ok(value) = http::HeaderValue::from_str("1") {
            response
                .headers_mut()
                .insert(crate::types::PASSTHROUGH_HEADER, value);
        }
        response
    }

    // GraphQL pre-processing: resolve APQ hashes (injecting resolved query for
    // downstream handlers/templates) and enforce HTTP 405 for mutations over GET.
    #[cfg_attr(not(feature = "graphql"), allow(unused_mut))]
    let mut resolved_body_owned: Option<Vec<u8>> = None;
    #[cfg_attr(not(feature = "graphql"), allow(unused_mut))]
    let mut resolved_query_owned: Option<String> = None;

    let graphql_envelope: Option<serde_json::Value> = if *method == http::Method::GET {
        MockMatcher::extract_graphql_from_query(query)
    } else if *method == http::Method::POST {
        body.and_then(|b| {
            b.iter()
                .copied()
                .find(|byte| !byte.is_ascii_whitespace())
                .filter(|&first| first == b'{')
                .and_then(|_| serde_json::from_slice::<serde_json::Value>(b).ok())
                .filter(|v| {
                    v.is_object()
                        && (v.get("query").is_some()
                            || v.get("extensions")
                                .and_then(|e| e.get("persistedQuery"))
                                .is_some())
                })
        })
    } else {
        None
    };

    #[cfg_attr(not(feature = "graphql"), allow(unused_mut))]
    if let Some(mut env) = graphql_envelope {
        let is_gql_endpoint = matcher
            .find_graphql_endpoint_match(None, path, query, headers)
            .is_some();

        if is_gql_endpoint {
            #[cfg(feature = "graphql")]
            if env
                .get("extensions")
                .and_then(|e| e.get("persistedQuery"))
                .is_some()
            {
                let had_query = env
                    .get("query")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|s| !s.is_empty());

                match matcher.registry().apq_store().resolve_json_request(&env) {
                    Ok(Some(resolved_q)) => {
                        if !had_query {
                            if let Some(obj) = env.as_object_mut() {
                                obj.insert(
                                    "query".to_string(),
                                    serde_json::Value::String(resolved_q.clone()),
                                );
                            }
                            if *method == http::Method::GET {
                                let encoded: String = form_urlencoded::Serializer::new(
                                    query.unwrap_or_default().to_string(),
                                )
                                .append_pair("query", &resolved_q)
                                .finish();
                                resolved_query_owned = Some(encoded);
                            } else if let Ok(bytes) = serde_json::to_vec(&env) {
                                resolved_body_owned = Some(bytes);
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(apq_err) => {
                        return (
                            http::StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/json")],
                            apq_err.to_graphql_error_json().to_string(),
                        )
                            .into_response();
                    }
                }
            }

            // GraphQL-over-HTTP forbids mutations over GET (`405 Method Not Allowed`).
            if *method == http::Method::GET
                && let Some(q) = env.get("query").and_then(serde_json::Value::as_str)
            {
                let op_name = env.get("operationName").and_then(serde_json::Value::as_str);
                if is_graphql_mutation_query(q, op_name) {
                    return graphql_get_mutation_not_allowed();
                }
            }
        }
    }

    let effective_query = resolved_query_owned.as_deref().or(query);
    let effective_body = resolved_body_owned.as_deref().or(body);

    // Fall-through loop: a handler returning undefined excludes its mock
    // and re-matches, so the next candidate (or the 404) gets the request
    // (MSW semantics). Bounded by the number of registered mocks.
    let mut exclude: Vec<String> = Vec::new();
    let req =
        crate::types::MockRequest::new(method, path, effective_query, headers, effective_body);

    loop {
        let Some((mock_match, compiled_headers)) =
            matcher.find_match_request_with_headers(&req, &exclude)
        else {
            return unmatched(
                matcher,
                method,
                path,
                effective_query,
                headers,
                effective_body,
                false,
            );
        };

        let mock_def = &mock_match.mock;

        // Evaluate deterministic chaos profile if active (zero overhead on zero-chaos mocks).
        let chaos = matcher.registry().evaluate_chaos_for_mock(mock_def);
        if let Some(ref decision) = chaos {
            let sleep = decision.pre_header_sleep();
            if !sleep.is_zero() {
                tokio::time::sleep(sleep).await;
            }
            match &decision.fault {
                Some(crate::engine::chaos::ChaosFault::TcpReset) => {
                    return network_error_response(mock_def.id.as_str());
                }
                Some(crate::engine::chaos::ChaosFault::Status {
                    status,
                    headers: fault_headers,
                    body: fault_body,
                }) => {
                    let chaos_hdr = decision.chaos_header_value().unwrap_or_default();
                    let resp = crate::engine::chaos::build_status_fault_response(
                        mock_def.id.as_str(),
                        *status,
                        fault_headers,
                        fault_body.clone(),
                        &chaos_hdr,
                    );
                    let (parts, bytes) = resp.into_parts();
                    return http::Response::from_parts(parts, Body::from(bytes));
                }
                _ => {}
            }
        }

        // GraphQL-over-SSE (`graphql-sse`) when `Accept: text/event-stream` hits
        // a `serve: graphql` mock.
        #[cfg(feature = "spec")]
        if crate::server::graphql_sub::accepts_event_stream(headers)
            && let Some(backend) = crate::spec::emit::live::graphql_backend_for(mock_def)
        {
            let header_map: rustc_hash::FxHashMap<String, String> = headers
                .iter()
                .filter_map(|(k, v)| v.to_str().ok().map(|s| (k.to_string(), s.to_string())))
                .collect();
            let credential = crate::core::world::viewer::Credential::read(&header_map);
            let parsed_req = if *method == http::Method::GET {
                crate::spec::bind::graphql::parse_get_request(effective_query.unwrap_or_default())
            } else {
                crate::spec::bind::graphql::parse_request(effective_body.unwrap_or_default())
            };
            return match parsed_req {
                Ok(gql_req) => crate::server::graphql_sub::sse_response(
                    backend,
                    gql_req.data(credential),
                    mock_def,
                    &matcher.streaming_connections(),
                ),
                Err(error) => {
                    let err_body = serde_json::json!({
                        "errors": [{ "message": error.to_string() }]
                    });
                    (
                        http::StatusCode::BAD_REQUEST,
                        [(header::CONTENT_TYPE, "application/json")],
                        err_body.to_string(),
                    )
                        .into_response()
                }
            };
        }

        if let Some(streaming) = &mock_def.streaming {
            let sse_abort = chaos.as_ref().and_then(|decision| match &decision.fault {
                Some(crate::engine::chaos::ChaosFault::SseAbort {
                    after_events,
                    error_payload,
                }) => Some(crate::server::sse::SseChaosAbort {
                    after_events: *after_events,
                    error_payload: error_payload.clone(),
                    chaos_header_value: decision.chaos_header_value().unwrap_or_default(),
                }),
                _ => None,
            });
            let extra_chaos_hdr = if sse_abort.is_none() {
                chaos
                    .as_ref()
                    .and_then(crate::engine::chaos::ChaosDecision::chaos_header_value)
            } else {
                None
            };
            let mut resp = match streaming {
                crate::types::StreamingResponse::Sse(script) if script.upstream.is_some() => {
                    crate::server::sse::upstream_response_with_chaos(
                        mock_def,
                        std::sync::Arc::clone(script),
                        &matcher.streaming_connections(),
                        sse_abort,
                    )
                    .await
                }
                crate::types::StreamingResponse::Sse(script) => {
                    crate::server::sse::declarative_response_with_chaos(
                        mock_def,
                        std::sync::Arc::clone(script),
                        method,
                        path,
                        effective_query,
                        headers,
                        effective_body,
                        mock_match.captures,
                        &matcher.streaming_connections(),
                        sse_abort,
                    )
                }
                crate::types::StreamingResponse::SseHandler(handler) => {
                    crate::server::sse::handler_response_with_chaos(
                        mock_def,
                        std::sync::Arc::clone(handler),
                        method,
                        path,
                        effective_query,
                        headers,
                        effective_body,
                        mock_match.captures,
                        &matcher.streaming_connections(),
                        sse_abort,
                    )
                }
                crate::types::StreamingResponse::DynamicStream(handler) => {
                    let resp = crate::server::sse::dynamic_stream_response_with_chaos(
                        mock_def,
                        std::sync::Arc::clone(handler),
                        compiled_headers,
                        method,
                        path,
                        effective_query,
                        headers,
                        effective_body,
                        mock_match.captures,
                        &matcher.streaming_connections(),
                        sse_abort,
                    )
                    .await;
                    if resp
                        .headers()
                        .contains_key(crate::types::FALLTHROUGH_HEADER)
                    {
                        if mock_def.times.is_some() {
                            matcher.refund_use(mock_def.id.as_str());
                        }
                        exclude.push(mock_def.id.to_string());
                        continue;
                    }
                    if resp
                        .headers()
                        .contains_key(crate::types::PASSTHROUGH_HEADER)
                    {
                        return unmatched(
                            matcher,
                            method,
                            path,
                            effective_query,
                            headers,
                            effective_body,
                            true,
                        );
                    }
                    resp
                }
                // WS mock hit by a non-upgrade request: the handshake is
                // required — the upgrade path lives in handle_request.
                crate::types::StreamingResponse::Ws(_)
                | crate::types::StreamingResponse::WsHandler(_) => (
                    http::StatusCode::UPGRADE_REQUIRED,
                    [
                        (header::UPGRADE, "websocket"),
                        (
                            http::header::HeaderName::from_static("x-mock-id"),
                            mock_def.id.as_str(),
                        ),
                    ],
                    "WebSocket upgrade required",
                )
                    .into_response(),
            };
            if let Some(val) = extra_chaos_hdr {
                crate::engine::chaos::insert_chaos_header(resp.headers_mut(), &val);
            }
            return resp;
        }

        let mut dynamic = mock_def
            .response
            .generate_open(
                method.as_str(),
                path,
                effective_query,
                headers,
                effective_body,
                mock_match.captures,
                mock_def.vars.as_ref(),
                Some(matcher.registry().template_runtime()),
            )
            .await;
        // Chaos cuts and bends bytes, for which it has to have them.
        if chaos.as_ref().is_some_and(|chaos| chaos.fault.is_some())
            && let Ok(open) = dynamic
        {
            dynamic = open.whole().await.map_err(crate::FerrimockError::from);
        }

        return match dynamic {
            Ok(resp) => {
                if resp.is_fallthrough() {
                    if mock_def.times.is_some() {
                        matcher.refund_use(mock_def.id.as_str());
                    }
                    exclude.push(mock_def.id.to_string());
                    continue;
                }
                if resp.is_passthrough() {
                    return unmatched(
                        matcher,
                        method,
                        path,
                        effective_query,
                        headers,
                        effective_body,
                        true,
                    );
                }
                if resp.is_network_error() {
                    return network_error_response(mock_def.id.as_str());
                }
                let status = resp.status.unwrap_or(mock_def.response.status);
                let mut out_headers = compiled_headers;
                resp.append_to_header_map(&mut out_headers);

                let out_body = if let Some(ref decision) = chaos
                    && let Some(ref fault) = decision.fault
                {
                    if let Some(chaos_hdr) = decision.chaos_header_value() {
                        crate::engine::chaos::insert_chaos_header(&mut out_headers, &chaos_hdr);
                    }
                    match fault {
                        crate::engine::chaos::ChaosFault::TruncateBody {
                            after_bytes,
                            ratio,
                            reset_after,
                        } => {
                            let cut = crate::engine::chaos::truncated_len(
                                resp.body.len(),
                                *after_bytes,
                                *ratio,
                            );
                            let prefix = resp.body.slice(..cut);
                            out_headers.remove(header::CONTENT_LENGTH);
                            if *reset_after {
                                truncated_reset_body(prefix)
                            } else {
                                Body::from(prefix)
                            }
                        }
                        crate::engine::chaos::ChaosFault::CorruptBody { mode, seed } => {
                            let corrupted =
                                crate::engine::chaos::corrupt_body(&resp.body, *mode, *seed);
                            out_headers.remove(header::CONTENT_LENGTH);
                            Body::from(corrupted)
                        }
                        crate::engine::chaos::ChaosFault::Throttle { bytes_per_sec } => {
                            throttled_body(resp.body, *bytes_per_sec)
                        }
                        crate::engine::chaos::ChaosFault::Stall { .. }
                        | crate::engine::chaos::ChaosFault::SseAbort { .. }
                        | crate::engine::chaos::ChaosFault::TcpReset
                        | crate::engine::chaos::ChaosFault::Status { .. } => Body::from(resp.body),
                    }
                } else {
                    streamed_body(resp.stream.as_ref()).unwrap_or_else(|| Body::from(resp.body))
                };

                let mut out = http::Response::new(out_body);
                *out.status_mut() = status;
                *out.headers_mut() = out_headers;
                out
            }
            Err(e) => {
                let body = serde_json::json!({
                    "error": "Mock response generation failed",
                    "mock_id": mock_def.id.as_str(),
                    "details": e.to_string()
                });
                (
                    http::StatusCode::INTERNAL_SERVER_ERROR,
                    [(header::CONTENT_TYPE, "application/json")],
                    body.to_string(),
                )
                    .into_response()
            }
        };
    }
}

async fn mock_handler(
    axum::extract::State(state): axum::extract::State<Arc<ServerState>>,
    req: axum::extract::Request,
) -> axum::response::Response {
    handle_request(&state.matcher, req).await
}
