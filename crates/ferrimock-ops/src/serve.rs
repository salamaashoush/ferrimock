//! Standalone mock server
//!
//! A lightweight HTTP server that serves mock responses without the full proxy overhead.
//! Reuses the existing mock infrastructure including hot reload.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use ferrimock::engine::{MockMatcher, MockRegistry, RequestContext};
use tower_http::trace::TraceLayer;
use tracing::{debug, info};

use anyhow::Context;

/// Configuration for the mock server
#[derive(Debug, Clone)]
pub struct MockServerConfig {
    pub port: u16,
    pub host: String,
    /// A mock file or directory. Defaults to [`mocks_dir`](crate::mocks_dir).
    pub mocks: Option<PathBuf>,
    /// Read the mocks again when their files change.
    pub watch: bool,
    pub cors: bool,
    pub enable_render_endpoint: bool,
    pub log_matches: bool,
    pub verbose: bool,
    /// Say in the answer to a request that no mock matches why that is.
    pub explain_unmatched: bool,
}

impl Default for MockServerConfig {
    fn default() -> Self {
        Self {
            port: 3006,
            host: "127.0.0.1".to_string(),
            mocks: None,
            watch: false,
            cors: false,
            enable_render_endpoint: false,
            log_matches: false,
            verbose: false,
            explain_unmatched: true,
        }
    }
}

/// A mock server that listens, and answers once it [runs](Self::run).
pub struct MockServer {
    /// Such as `http://127.0.0.1:3006`.
    pub address: String,
    /// How many mocks it loaded.
    pub count: usize,
    /// Where they are from.
    pub mocks: PathBuf,
    pub registry: Arc<MockRegistry>,
    listeners: ferrimock::server::Listeners,
    app: Router,
}

/// Shared state for the mock server
#[derive(Clone)]
struct MockServerState {
    matcher: MockMatcher,
    registry: Arc<MockRegistry>,
    verbose: bool,
    log_matches: bool,
    enable_render_endpoint: bool,
}

impl MockServer {
    /// Load the mocks and listen.
    ///
    /// # Errors
    /// When the mocks do not load, or the address is taken.
    pub async fn bind(config: MockServerConfig) -> anyhow::Result<Self> {
        let MockServerConfig {
            port,
            host,
            mocks,
            watch,
            cors,
            enable_render_endpoint,
            log_matches,
            verbose,
            explain_unmatched,
        } = config;

        let registry = Arc::new(MockRegistry::new());
        let mocks = mocks.unwrap_or_else(|| crate::mocks_dir().into());
        let count = crate::load_path(&registry, &mocks)
            .await
            .context("Failed to load mocks")?;
        if watch {
            self::watch(&mocks, Arc::clone(&registry))?;
        }

        // Create matcher
        let matcher = MockMatcher::new((*registry).clone());
        // A standalone mock server is a developer tool: a miss should say why.
        matcher.set_explain_unmatched(explain_unmatched);
        matcher.set_track_unmatched(true);

        let state = Arc::new(MockServerState {
            matcher,
            registry: Arc::clone(&registry),
            verbose,
            log_matches,
            enable_render_endpoint,
        });

        // Build router - use /__mock/ prefix for management endpoints to avoid conflicts
        let mut app = Router::new()
            .route("/__mock/status", get(index_handler))
            .route("/__mock/calls", get(match_counts_handler))
            .route("/__mock/calls", delete(reset_match_counts_handler))
            .route("/__mock/coverage", get(coverage_handler))
            .route("/__mock/unmatched", get(unmatched_handler))
            .route("/__mock/unmatched", delete(reset_unmatched_handler))
            .route("/__mock/suggestions", get(suggestions_handler))
            // The entity world, so a test driver can read and seed the same
            // entities the mocks serve without embedding the engine.
            .route("/__mock/world", get(world_handler))
            .route("/__mock/world", delete(reset_world_handler))
            .route("/__mock/world/{entity}", get(list_entity_handler))
            .route("/__mock/world/{entity}", post(create_entity_handler))
            .route("/__mock/world/{entity}/{key}", get(get_entity_handler))
            .route(
                "/__mock/world/{entity}/{key}",
                axum::routing::patch(update_entity_handler),
            )
            .route(
                "/__mock/world/{entity}/{key}",
                delete(delete_entity_handler),
            );

        // Add render endpoint if enabled
        if enable_render_endpoint {
            app = app
                .route("/__mock/render", post(render_handler))
                .route("/__mock/list", get(list_mocks_handler));
        }

        // Catch-all handler for mock matching
        app = app.fallback(any(mock_handler));

        // Add CORS if enabled (before state)
        if cors {
            app = app.layer(axum::middleware::from_fn(
                ferrimock::services::serve::across_origins,
            ));
        }

        // Add logging if verbose (before state)
        if verbose {
            app = app.layer(TraceLayer::new_for_http());
        }

        // Add state LAST to convert Router<S> to Router<()>
        let app = app.with_state(state);

        let listeners = ferrimock::server::Listeners::bind(&host, port)
            .await
            .map_err(|e| anyhow::anyhow!("cannot listen on {host}:{port}: {e}"))?;
        Ok(Self {
            address: format!("http://{}", listeners.local_addr()?),
            count,
            mocks,
            registry,
            listeners,
            app,
        })
    }

    /// Answer requests until `stop` is ready. Returns the file that the world was
    /// written to, if it is one that outlives the process.
    ///
    /// # Errors
    /// When the server fails, or the world cannot be written.
    pub async fn run(
        self,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> anyhow::Result<Option<PathBuf>> {
        let server =
            ferrimock::server::serve_with_graceful_shutdown(self.listeners, self.app, stop)?;
        let served = server.await;
        // The delta is the world's whole mutable state, so stopping is when it is
        // worth writing: a run that exits normally comes back with its writes.
        let world = self.registry.world();
        let is_written = world
            .persist()
            .map_err(|e| anyhow::anyhow!("World state not written: {e}"))?;
        served.map_err(|e| anyhow::anyhow!("Server task failed: {e:?}"))?;
        Ok(world.persistence_path().filter(|_| is_written))
    }
}

/// Read the mocks of `path` into `registry` again whenever its files change.
///
/// # Errors
/// When there is nothing at `path`, or it cannot be watched.
pub fn watch(path: &Path, registry: Arc<MockRegistry>) -> anyhow::Result<()> {
    use ferrimock::server::hot_reload::{HotReloadConfig, HotReloadManager};

    anyhow::ensure!(
        path.exists(),
        "Mock collections directory does not exist: {}",
        path.display()
    );

    let hot_reload_config = HotReloadConfig { debounce_ms: 300 };

    let mut manager = HotReloadManager::new(registry, vec![path.to_path_buf()], hot_reload_config)
        .context("Failed to create hot reload manager")?;
    manager
        .start_watching()
        .context("Failed to start hot reload watcher")?;
    // Spawn the hot reload loop in the background
    manager.spawn();
    Ok(())
}

/// Index page handler
async fn index_handler(State(state): State<Arc<MockServerState>>) -> Html<String> {
    let mock_count = state.registry.len();

    let html = format!(
        r#"<!DOCTYPE html>
<html>
<head>
  <title>Mock Server</title>
  <style>
    body {{ font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif; max-width: 800px; margin: 0 auto; padding: 2rem; }}
    h1 {{ color: #333; }}
    h2 {{ color: #666; margin-top: 2rem; }}
    code {{ background: #f4f4f4; padding: 0.2rem 0.4rem; border-radius: 3px; }}
    pre {{ background: #f4f4f4; padding: 1rem; border-radius: 5px; overflow-x: auto; }}
    .status {{ padding: 0.5rem 1rem; background: #e8f5e9; border-radius: 5px; margin: 1rem 0; }}
    .endpoint {{ margin: 1rem 0; padding: 1rem; border: 1px solid #ddd; border-radius: 5px; }}
    .method {{ font-weight: bold; color: #0066cc; }}
  </style>
</head>
<body>
  <h1>Mock Server</h1>
  <div class="status">
    <strong>Status:</strong> Running | <strong>Loaded Mocks:</strong> {mock_count}
  </div>

  <h2>How it works</h2>
  <p>This server matches incoming requests against loaded mock definitions and returns mock responses.</p>
  <p>All requests (except <code>/__mock/*</code>) are matched against your mocks.</p>

  <h2>Endpoints</h2>

  <div class="endpoint">
    <p><span class="method">ANY</span> <code>/*</code></p>
    <p>All requests are matched against loaded mocks. Returns mock response if matched, 404 if not.</p>
    <p>Response includes <code>X-Mock-Id</code> header indicating which mock was used.</p>
  </div>
  {render_endpoint}
</body>
</html>"#,
        mock_count = mock_count,
        render_endpoint = if state.enable_render_endpoint {
            r#"
  <div class="endpoint">
    <p><span class="method">POST</span> <code>/__mock/render</code></p>
    <p>Render a template with fake data and optional context.</p>
    <pre>curl -X POST http://localhost:PORT/__mock/render \
  -H "Content-Type: application/json" \
  -d '{"template": "{\"name\": \"{{ fake_name() }}\"}"}'</pre>
  </div>

  <div class="endpoint">
    <p><span class="method">GET</span> <code>/__mock/list</code></p>
    <p>List all loaded mock definitions.</p>
  </div>"#
        } else {
            ""
        }
    );

    Html(html)
}

/// Main mock matching handler
#[allow(clippy::expect_used)]
async fn mock_handler(State(state): State<Arc<MockServerState>>, req: Request) -> Response {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let path = uri.path().to_string();
    let query = uri.query().map(str::to_string);

    let request_start = std::time::Instant::now();
    if state.verbose {
        debug!(method = %method, path = %path, query = ?query, "Incoming request");
    }

    // Build the response via the canonical, single-source handler.
    let response = ferrimock::services::serve::handle_request(&state.matcher, req).await;

    if state.verbose || state.log_matches {
        let mock = response
            .headers()
            .get("X-Mock-Id")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("no mock");
        info!(
            target: ferrimock::REQUEST_LOG,
            "{method} {uri} {} {mock} {:.1}ms",
            response.status().as_u16(),
            request_start.elapsed().as_secs_f64() * 1000.0
        );
    }

    response
}

/// Template render handler
#[derive(serde::Deserialize)]
struct RenderRequest {
    template: String,
    #[serde(default)]
    context: serde_json::Value,
}

#[allow(clippy::expect_used)]
async fn render_handler(axum::Json(req): axum::Json<RenderRequest>) -> Response {
    // Build RequestContext from the provided context
    let mut req_ctx = RequestContext::new();

    if !req.context.is_null() {
        if let Some(captures) = req.context.get("captures").and_then(|v| v.as_object()) {
            for (k, v) in captures {
                if let Some(s) = v.as_str() {
                    req_ctx.captures.insert(k.clone(), s.to_string());
                }
            }
        }
        if let Some(headers) = req.context.get("headers").and_then(|v| v.as_object()) {
            for (k, v) in headers {
                if let Some(s) = v.as_str() {
                    req_ctx.headers.insert(k.clone(), s.to_string());
                }
            }
        }
        if let Some(query) = req.context.get("query").and_then(|v| v.as_object()) {
            for (k, v) in query {
                if let Some(s) = v.as_str() {
                    req_ctx.query.insert(k.clone(), s.to_string());
                }
            }
        }
        if let Some(body) = req.context.get("body") {
            req_ctx.body = Some(body.to_string());
            req_ctx.body_json = Some(body.clone());
        }
    }

    match ferrimock::template::render_template(&req.template, &req_ctx) {
        Ok(result) => {
            let content_type = if result.trim().starts_with('{') || result.trim().starts_with('[') {
                "application/json"
            } else {
                "text/plain"
            };

            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(result))
                .expect("building render response should not fail")
        }
        Err(e) => Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .body(Body::from(format!("Template error: {e}")))
            .expect("building error response should not fail"),
    }
}

/// Match counts for every mock that has served a request.
///
/// GET /__mock/calls
async fn match_counts_handler(State(state): State<Arc<MockServerState>>) -> Response {
    let counts: Vec<serde_json::Value> = state
        .registry
        .match_counts()
        .into_iter()
        .map(|(mock_id, count)| serde_json::json!({ "mockId": mock_id, "count": count }))
        .collect();

    json_response(&serde_json::json!({
        "counts": counts,
        "total": state.registry.total_match_count(),
    }))
}

/// Reset every match count.
///
/// DELETE /__mock/calls
async fn reset_match_counts_handler(State(state): State<Arc<MockServerState>>) -> Response {
    state.registry.reset_match_counts();
    json_response(&serde_json::json!({ "counts": [], "total": 0 }))
}

/// Which mocks ran and which never did.
///
/// GET /__mock/coverage
async fn coverage_handler(State(state): State<Arc<MockServerState>>) -> Response {
    let report = state.registry.coverage();
    json_response(&serde_json::json!({
        "totalMocks": report.total_mocks(),
        "percentCovered": report.percent_covered(),
        "served": report.served,
        "unused": report.unused,
        "totalMatches": report.total_matches,
        "unreachedStates": report.unreached_states,
        "untakenEdges": report.untaken_edges,
    }))
}

/// Every request that matched no mock.
///
/// GET /__mock/unmatched
async fn unmatched_handler(State(state): State<Arc<MockServerState>>) -> Response {
    json_response(&serde_json::json!(state.registry.unmatched_requests()))
}

/// Forget every unmatched request.
///
/// DELETE /__mock/unmatched
async fn reset_unmatched_handler(State(state): State<Arc<MockServerState>>) -> Response {
    state.registry.reset_unmatched();
    json_response(&serde_json::json!(state.registry.unmatched_requests()))
}

/// What to widen so the corpus covers the requests it missed.
///
/// GET /__mock/suggestions
async fn suggestions_handler(State(state): State<Arc<MockServerState>>) -> Response {
    let unmatched = state.registry.unmatched_requests();
    let suggestions = ferrimock::engine::suggest(&state.matcher, &unmatched.requests);
    json_response(&serde_json::json!({ "suggestions": suggestions }))
}

fn json_response(body: &serde_json::Value) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

// ===== Entity world =====
//
// A curated subset under `/__mock/`, the way coverage and unmatched are
// exposed here — the standalone server does not mount the full management
// API. Enough for a test driver to inspect the world and seed it.

/// What entities exist, and how many of each.
///
/// GET /__mock/world
async fn world_handler(State(state): State<Arc<MockServerState>>) -> Response {
    let world = state.registry.world();
    let entities: Vec<serde_json::Value> = world
        .entities()
        .into_iter()
        .map(|name| {
            serde_json::json!({ "name": name.to_string(), "count": world.count(name.as_str()) })
        })
        .collect();

    json_response(&serde_json::json!({
        "entities": entities,
        "seed": world.seed(),
        "pendingWrites": world.pending_writes(),
    }))
}

/// Drop every write, leaving exactly what the seed derives.
///
/// DELETE /__mock/world
async fn reset_world_handler(State(state): State<Arc<MockServerState>>) -> Response {
    let world = state.registry.world();
    let dropped = world.pending_writes();
    world.reset();
    json_response(&serde_json::json!({ "reset": true, "droppedWrites": dropped }))
}

/// A slice of one entity's instances.
///
/// GET /__mock/world/{entity}?limit=&skip=&sort=&<field>=<value>
async fn list_entity_handler(
    State(state): State<Arc<MockServerState>>,
    axum::extract::Path(entity): axum::extract::Path<String>,
    axum::extract::Query(params): axum::extract::Query<std::collections::BTreeMap<String, String>>,
) -> Response {
    let mut query = ferrimock::core::EntityQuery {
        skip: params.get("skip").and_then(|v| v.parse().ok()).unwrap_or(0),
        limit: params.get("limit").and_then(|v| v.parse().ok()),
        ..ferrimock::core::EntityQuery::default()
    };
    if let Some(sort) = params.get("sort") {
        query.sort = sort
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(ToString::to_string)
            .collect();
    }
    // Anything that is not a reserved word filters that field, so
    // `?status=active` reads the way a real API's query string would.
    for (field, raw) in &params {
        if matches!(field.as_str(), "skip" | "limit" | "sort") {
            continue;
        }
        let value = serde_json::from_str::<serde_json::Value>(raw)
            .unwrap_or_else(|_| serde_json::Value::String(raw.clone()));
        query.filter.insert(field.clone(), value);
    }

    match state.registry.world().list(&entity, &query) {
        Ok(page) => json_response(&serde_json::json!({
            "records": page.records,
            "total": page.total,
            "hasNext": page.has_next,
            "hasPrevious": page.has_previous,
        })),
        Err(e) => error_response(StatusCode::NOT_FOUND, &e.to_string()),
    }
}

/// GET /__mock/world/{entity}/{key}
async fn get_entity_handler(
    State(state): State<Arc<MockServerState>>,
    axum::extract::Path((entity, key)): axum::extract::Path<(String, String)>,
) -> Response {
    match state.registry.world().get(&entity, &key) {
        Some(record) => json_response(&record),
        None => error_response(
            StatusCode::NOT_FOUND,
            &format!("no `{entity}` with key `{key}`"),
        ),
    }
}

/// POST /__mock/world/{entity}
async fn create_entity_handler(
    State(state): State<Arc<MockServerState>>,
    axum::extract::Path(entity): axum::extract::Path<String>,
    body: String,
) -> Response {
    let values = if body.trim().is_empty() {
        serde_json::Value::Object(serde_json::Map::new())
    } else {
        match serde_json::from_str(&body) {
            Ok(values) => values,
            Err(e) => {
                return error_response(StatusCode::BAD_REQUEST, &format!("invalid JSON: {e}"));
            }
        }
    };

    match state.registry.world().create(&entity, values) {
        Ok(record) => json_response(&record),
        Err(e) => error_response(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

/// PATCH /__mock/world/{entity}/{key}
async fn update_entity_handler(
    State(state): State<Arc<MockServerState>>,
    axum::extract::Path((entity, key)): axum::extract::Path<(String, String)>,
    body: String,
) -> Response {
    let values = match serde_json::from_str(&body) {
        Ok(values) => values,
        Err(e) => return error_response(StatusCode::BAD_REQUEST, &format!("invalid JSON: {e}")),
    };

    let world = state.registry.world();
    let existed = world.get(&entity, &key).is_some();
    match world.update(&entity, &key, values) {
        Ok(record) => json_response(&record),
        // A record that is there and still would not take the write failed on
        // the values, not on the address.
        Err(e) if existed => error_response(StatusCode::BAD_REQUEST, &e.to_string()),
        Err(e) => error_response(StatusCode::NOT_FOUND, &e.to_string()),
    }
}

/// DELETE /__mock/world/{entity}/{key}
async fn delete_entity_handler(
    State(state): State<Arc<MockServerState>>,
    axum::extract::Path((entity, key)): axum::extract::Path<(String, String)>,
) -> Response {
    let world = state.registry.world();
    let existed = world.get(&entity, &key).is_some();
    match world.delete(&entity, &key) {
        Ok(()) => json_response(&serde_json::json!({ "deleted": true })),
        // With `world.cascade_delete: false`, a delete that would orphan
        // children is refused — a conflict with the world's state, not a
        // record that is not there.
        Err(e) if existed => error_response(StatusCode::CONFLICT, &e.to_string()),
        Err(e) => error_response(StatusCode::NOT_FOUND, &e.to_string()),
    }
}

fn error_response(status: StatusCode, message: &str) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::json!({ "error": message }).to_string(),
        ))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// List mocks handler
#[allow(clippy::expect_used)]
async fn list_mocks_handler(State(state): State<Arc<MockServerState>>) -> Response {
    let mocks = state.registry.get_enabled_mocks();

    let mock_list: Vec<serde_json::Value> = mocks
        .iter()
        .map(|m| {
            serde_json::json!({
              "id": m.id,
              "priority": m.priority,
              "enabled": m.enabled,
              "methods": m.request.methods.iter().map(Method::as_str).collect::<Vec<_>>(),
              "url_patterns_count": m.request.url_patterns.len(),
              "status": m.response.status.as_u16(),
              "match_count": state.registry.match_count(m.id.as_str()),
            })
        })
        .collect();

    let body = serde_json::json!({
      "count": mock_list.len(),
      "mocks": mock_list,
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("building list response should not fail")
}
