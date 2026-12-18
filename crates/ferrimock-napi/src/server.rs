//! FerrimockServer class — the main entry point for Node.js users.

use crate::handler_bridge::HandlerFnRef;
use crate::http_ns::RequestHandler;
use crate::request_context::{HandlerKind, ResolverArg};
use crate::types::HandlerResponse;
use ferrimock::engine::types::ResponseGeneratorExt;
use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::types::{BodySource, DynamicResponse, MockRequest, RequestContext};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// Scope tag for handlers registered via `use()` so `resetRuntimeHandlers`
/// removes only them (MSW's resetHandlers keeps initial handlers).
const RUNTIME_SCOPE: &str = "ferrimock:runtime";

/// High-performance HTTP mock server.
///
/// Supports both MSW-style handler functions and declarative YAML/JSON mocks.
/// All mocks (handler-based and declarative) live in the same registry with
/// the same priority and matching system.
///
/// @example
/// ```ts
/// import { http, HttpResponse, FerrimockServer } from '@ferrimock/node'
///
/// const server = new FerrimockServer()
///
/// server.useHandlers([
///   http.get('/api/users/:id', ({ params }) => {
///     return HttpResponse.json({ id: params.id, name: 'John' })
///   }),
/// ])
///
/// const url = await server.listen(3000)
/// // ... use the mock server ...
/// await server.close()
/// ```
type SseStreamMap = Arc<
    Mutex<
        FxHashMap<
            String,
            Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<ferrimock::types::SseSinkMsg>>>,
        >,
    >,
>;

#[napi]
pub struct FerrimockServer {
    registry: Arc<MockRegistry>,
    /// Single long-lived matcher reused across all `match_request` calls.
    /// Shares the registry internals (Arc), so newly added mocks are visible.
    /// Its LRU cache warms across requests; cleared on any mock mutation.
    matcher: MockMatcher,
    /// FunctionRef map for interceptor fast path: mock_id -> handler FunctionRef.
    /// Used by match_request / match_request_fast to call JS handlers directly without TSFN overhead.
    handler_refs: Arc<RwLock<HashMap<String, Arc<HandlerFnRef>>>>,
    /// The predicate as the user wrote it, per mock id — the engine only
    /// keeps compiled patterns, but `listHandlers()` surfaces MSW's
    /// display form ("GET /users/:id", "query GetUser (origin: *)").
    handler_patterns: Arc<RwLock<HashMap<String, String>>>,
    /// RAII catalog contribution guards for standalone `mcp.*` handlers, keyed by mock ID.
    mcp_catalog_guards: Arc<RwLock<HashMap<String, Arc<ferrimock::mcp::McpCatalogContributor>>>>,
    /// Auto-installed priority-10 `McpAutoLifecycle` mock IDs keyed by `(host, path)`.
    mcp_auto_lifecycles: Arc<RwLock<HashMap<ferrimock::mcp::McpEndpointKey, String>>>,
    /// Active live SSE streams produced by `StreamingResponse::DynamicStream` (AI/MCP).
    sse_streams: SseStreamMap,
    sse_stream_counter: Arc<std::sync::atomic::AtomicU64>,
    shutdown_tx: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    port: Arc<std::sync::atomic::AtomicU16>,
    /// Pending response patch plans keyed by `patch_handle_id` for two-phase
    /// `PatchUpstream` adapters (e.g. `@ferrimock/playwright`).
    pending_patches: Arc<Mutex<FxHashMap<String, PendingResponsePatch>>>,
    patch_counter: Arc<std::sync::atomic::AtomicU64>,
    /// Tracks whether this server instance loaded declarative files (which may
    /// register schemas/machines/world state on the process-global singletons).
    has_loaded_files: Arc<std::sync::atomic::AtomicBool>,
}

#[napi]
impl FerrimockServer {
    /// Create a new mock server instance.
    #[napi(constructor)]
    pub fn new() -> Self {
        let registry = Arc::new(MockRegistry::new());
        let matcher = MockMatcher::new((*registry).clone());
        matcher.set_track_unmatched(true);
        Self {
            registry,
            matcher,
            handler_refs: Arc::new(RwLock::new(HashMap::new())),
            handler_patterns: Arc::new(RwLock::new(HashMap::new())),
            mcp_catalog_guards: Arc::new(RwLock::new(HashMap::new())),
            mcp_auto_lifecycles: Arc::new(RwLock::new(HashMap::new())),
            sse_streams: Arc::new(Mutex::new(FxHashMap::default())),
            sse_stream_counter: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            shutdown_tx: Arc::new(Mutex::new(None)),
            port: Arc::new(std::sync::atomic::AtomicU16::new(0)),
            pending_patches: Arc::new(Mutex::new(FxHashMap::default())),
            patch_counter: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            has_loaded_files: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Register handler-based mocks.
    ///
    /// Handlers are added to the same registry as declarative mocks.
    /// They participate in the same priority-based matching system.
    ///
    /// @param handlers - Array of handlers created by `http.get()`, `http.post()`, etc.
    #[napi]
    pub fn use_handlers(&mut self, handlers: Vec<&mut RequestHandler>) -> Result<()> {
        for handler in handlers {
            let fn_ref = handler.take_fn_ref();
            let pattern = handler.pattern.clone();
            let mock_def = handler.take()?;
            let mock_id = mock_def.id.to_string();
            if mock_def.request.mcp_matcher.is_some() {
                crate::mcp_ns::register_mcp_catalog_and_lifecycle(
                    &self.registry,
                    &mock_def,
                    &mut self.mcp_catalog_guards.write(),
                    &mut self.mcp_auto_lifecycles.write(),
                );
            }
            self.registry.add_mock(mock_def);

            if let Some(pattern) = pattern {
                self.handler_patterns
                    .write()
                    .insert(mock_id.clone(), pattern);
            }
            if let Some(fn_ref) = fn_ref {
                self.handler_refs.write().insert(mock_id, fn_ref);
            }
        }
        self.matcher.clear_cache();
        Ok(())
    }

    /// Add runtime handlers (MSW's `server.use()`).
    ///
    /// Runtime handlers take priority over initial handlers (priority 200 vs 100)
    /// and are scoped so `resetRuntimeHandlers()` removes only them.
    ///
    /// @param handlers - Array of handlers created by `http.get()`, `http.post()`, etc.
    #[napi(js_name = "use")]
    pub fn use_runtime(&mut self, handlers: Vec<&mut RequestHandler>) -> Result<()> {
        for handler in handlers {
            let fn_ref = handler.take_fn_ref();
            let pattern = handler.pattern.clone();
            let mut mock_def = handler.take()?;
            // Runtime handlers get higher priority than initial handlers
            mock_def.priority = 200;
            mock_def.scope = Some(RUNTIME_SCOPE.into());
            let mock_id = mock_def.id.to_string();
            if mock_def.request.mcp_matcher.is_some() {
                crate::mcp_ns::register_mcp_catalog_and_lifecycle(
                    &self.registry,
                    &mock_def,
                    &mut self.mcp_catalog_guards.write(),
                    &mut self.mcp_auto_lifecycles.write(),
                );
            }
            self.registry.add_mock(mock_def);

            if let Some(pattern) = pattern {
                self.handler_patterns
                    .write()
                    .insert(mock_id.clone(), pattern);
            }
            if let Some(fn_ref) = fn_ref {
                self.handler_refs.write().insert(mock_id, fn_ref);
            }
        }
        self.matcher.clear_cache();
        Ok(())
    }

    /// Pull the next formatted SSE wire chunk for a live `DynamicStream` response,
    /// or `null` when the stream ends cleanly.
    #[napi]
    pub async fn read_sse_chunk(&self, stream_id: String) -> Result<Option<Uint8Array>> {
        let rx_arc = {
            let map = self.sse_streams.lock();
            map.get(&stream_id).cloned()
        };
        let Some(rx_arc) = rx_arc else {
            return Ok(None);
        };
        let msg = {
            let mut rx = rx_arc.lock().await;
            rx.recv().await
        };
        match msg {
            Some(ferrimock::types::SseSinkMsg::Message(sse_msg)) => {
                let wire = ferrimock::handler::format_sse_wire(&sse_msg);
                Ok(Some(Uint8Array::with_data_copied(wire.as_bytes())))
            }
            Some(ferrimock::types::SseSinkMsg::Close) | None => {
                self.sse_streams.lock().remove(&stream_id);
                Ok(None)
            }
            Some(ferrimock::types::SseSinkMsg::Error) => {
                self.sse_streams.lock().remove(&stream_id);
                Err(Error::from_reason("SSE stream aborted by server"))
            }
        }
    }

    /// Cancel and drop a live SSE stream handle early (e.g. consumer called `reader.cancel()`).
    #[napi]
    pub fn close_sse_stream(&self, stream_id: String) {
        self.sse_streams.lock().remove(&stream_id);
    }

    /// Re-enable consumed one-time handlers (MSW's `server.restoreHandlers()`).
    ///
    /// One-time handlers (`{ once: true }`) are disabled after first match.
    /// This method re-enables them so they can match again.
    #[napi]
    pub fn restore_handlers(&self) -> Result<()> {
        let all_mocks = self.registry.get_all_mocks();
        for mock in &all_mocks {
            if mock.once && !mock.enabled {
                let _ = self.registry.enable_mock(mock.id.as_str());
            }
        }
        self.matcher.clear_cache();
        Ok(())
    }

    /// MSW's `server.resetHandlers()`: remove runtime handlers added via
    /// `use()` and restore initial handlers (re-enabling consumed one-time
    /// handlers). Handlers registered via `useHandlers()` stay.
    #[napi]
    pub fn reset_runtime_handlers(&self) -> Result<()> {
        let runtime_ids: Vec<String> = self
            .registry
            .get_all_mocks()
            .iter()
            .filter(|m| m.scope.as_deref() == Some(RUNTIME_SCOPE))
            .map(|m| m.id.to_string())
            .collect();
        for id in &runtime_ids {
            self.registry.remove_mock(id);
            self.handler_refs.write().remove(id);
            self.mcp_catalog_guards.write().remove(id);
        }
        self.matcher.clear_cache();
        self.restore_handlers()
    }

    /// Remove ALL handler-based mocks (initial and runtime). Used by
    /// MSW's `server.resetHandlers(...nextHandlers)` overload, which
    /// replaces the initial set. Declarative mocks loaded from files are
    /// not affected.
    #[napi]
    pub fn reset_handlers(&self) -> Result<()> {
        let refs_snapshot: std::collections::HashSet<String> =
            self.handler_refs.read().keys().cloned().collect();
        let handler_ids: Vec<String> = self
            .registry
            .get_all_mocks()
            .iter()
            .filter(|m| {
                m.id.starts_with("handler:")
                    || m.id.starts_with(crate::mcp_ns::MCP_AUTO_LIFECYCLE_PREFIX)
                    || refs_snapshot.contains(m.id.as_str())
            })
            .map(|m| m.id.to_string())
            .collect();

        for id in &handler_ids {
            self.registry.remove_mock(id);
            self.handler_refs.write().remove(id);
            self.mcp_catalog_guards.write().remove(id);
        }
        self.mcp_auto_lifecycles.write().clear();
        self.matcher.clear_cache();
        Ok(())
    }

    /// Load declarative mocks from a directory containing YAML/JSON/HAR files.
    ///
    /// @param dirPath - Path to a directory containing mock definition files.
    /// @param options - Optional HAR loading options applied to `.har`, `.har.gz`, and `.har.zip` files.
    /// @returns Number of mocks loaded.
    #[napi]
    pub async fn load_mocks(
        &self,
        dir_path: PathBuf,
        options: Option<JsHarLoadOptions>,
    ) -> Result<u32> {
        let count = if let Some(js_opts) = options {
            let har_opts = into_har_load_options(js_opts)?;
            if !dir_path.exists() {
                return Ok(0);
            }
            if !dir_path.is_dir() {
                return Err(Error::from_reason(format!(
                    "Failed to load mocks: {} is not a directory",
                    dir_path.display()
                )));
            }

            let mut entries = tokio::fs::read_dir(&dir_path).await.map_err(|e| {
                Error::from_reason(format!(
                    "Failed to read directory {}: {e}",
                    dir_path.display()
                ))
            })?;
            let mut har_files = Vec::new();
            let mut has_non_har = false;
            while let Some(entry) = entries
                .next_entry()
                .await
                .map_err(|e| Error::from_reason(format!("Failed to read directory entry: {e}")))?
            {
                let entry_path = entry.path();
                if ferrimock::config::is_har_path(&entry_path) {
                    har_files.push(entry_path);
                } else if entry_path
                    .extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|ext| matches!(ext, "json" | "yaml" | "yml" | "graphql" | "gql"))
                {
                    has_non_har = true;
                }
            }

            if !has_non_har {
                let mut total = 0usize;
                for har_path in &har_files {
                    total += self
                        .registry
                        .load_har_file_with_options(har_path, har_opts.clone())
                        .await
                        .map_err(|e| {
                            Error::from_reason(format!(
                                "Failed to load HAR file {}: {e}",
                                har_path.display()
                            ))
                        })?;
                }
                total
            } else {
                // Scripts stay with the JS side: ferrimock's loader runs
                // .js/.mjs mock files on V8 in this same process.
                let dir_options = ferrimock::engine::registry::DirLoadOptions {
                    load_scripts: false,
                };
                let mut total = self
                    .registry
                    .load_from_directory_with(&dir_path, dir_options)
                    .await
                    .map_err(|e| Error::from_reason(format!("Failed to load mocks: {e}")))?;

                // Re-load HAR files with the caller's explicit HarLoadOptions so
                // non-HAR collections, world blocks, schemas, and machines stay intact.
                for har_path in &har_files {
                    let source_key = har_path.to_string_lossy().to_string();
                    let removed = self.registry.remove_file_mocks(&source_key);
                    let reloaded = self
                        .registry
                        .load_har_file_with_options(har_path, har_opts.clone())
                        .await
                        .map_err(|e| {
                            Error::from_reason(format!(
                                "Failed to load HAR file {}: {e}",
                                har_path.display()
                            ))
                        })?;
                    total = total.saturating_sub(removed) + reloaded;
                }
                total
            }
        } else {
            // Scripts stay with the JS side: ferrimock's loader runs
            // .js/.mjs mock files on V8 in this same process.
            let dir_options = ferrimock::engine::registry::DirLoadOptions {
                load_scripts: false,
            };
            self.registry
                .load_from_directory_with(&dir_path, dir_options)
                .await
                .map_err(|e| Error::from_reason(format!("Failed to load mocks: {e}")))?
        };

        self.has_loaded_files
            .store(true, std::sync::atomic::Ordering::Release);
        self.matcher.clear_cache();
        #[allow(clippy::cast_possible_truncation)]
        Ok(count as u32)
    }

    /// Load mocks from a single file (YAML, JSON, or HAR / `.har.gz` / `.har.zip`).
    ///
    /// @param filePath - Path to a `.yaml`, `.yml`, `.json`, `.har`, `.har.gz`, or `.har.zip` file.
    /// @param options - Optional HAR loading options (used when loading HAR files/archives).
    /// @returns Number of mocks loaded.
    #[napi]
    pub async fn load_mock_file(
        &self,
        file_path: PathBuf,
        options: Option<JsHarLoadOptions>,
    ) -> Result<u32> {
        let path = file_path.as_path();

        let count = if ferrimock::config::is_har_path(path) {
            let har_opts = match options {
                Some(js_opts) => into_har_load_options(js_opts)?,
                None => ferrimock::config::HarLoadOptions::default(),
            };
            self.registry
                .load_har_file_with_options(path, har_opts)
                .await
                .map_err(|e| Error::from_reason(format!("Failed to load HAR file: {e}")))?
        } else {
            self.registry
                .load_collection_file(path)
                .await
                .map_err(|e| Error::from_reason(format!("Failed to load mock file: {e}")))?
        };

        self.has_loaded_files
            .store(true, std::sync::atomic::Ordering::Release);
        self.matcher.clear_cache();
        #[allow(clippy::cast_possible_truncation)]
        Ok(count as u32)
    }

    /// Add a single mock from a JSON configuration object.
    ///
    /// @param config - Mock configuration as JSON (same format as YAML mock files).
    /// @returns The mock ID.
    #[napi]
    pub async fn add_mock(&self, config: serde_json::Value) -> Result<String> {
        let mock_config: ferrimock::config::MockConfig = serde_json::from_value(config)
            .map_err(|e| Error::from_reason(format!("Invalid mock config: {e}")))?;

        let mock_def = mock_config
            .into_mock_definition()
            .await
            .map_err(|e| Error::from_reason(format!("Failed to create mock: {e}")))?;

        let id = mock_def.id.to_string();
        self.registry.add_mock(mock_def);
        self.matcher.clear_cache();
        Ok(id)
    }

    /// Remove a mock by ID.
    ///
    /// @param id - The mock ID to remove.
    /// @returns `true` if the mock was found and removed.
    #[napi]
    pub fn remove_mock(&self, id: String) -> bool {
        let removed = self.registry.remove_mock(&id).is_some();
        if removed {
            self.matcher.clear_cache();
        }
        removed
    }

    /// Get the number of registered mocks.
    #[napi(getter)]
    pub fn mock_count(&self) -> u32 {
        self.registry.len() as u32
    }

    /// Whether any registered mock matches on the request body (body or GraphQL
    /// matcher). Lets the interceptor skip reading the request body when no mock
    /// could use it.
    #[napi(getter)]
    pub fn needs_request_body(&self) -> bool {
        self.registry.needs_request_body()
    }

    /// Whether any registered mock needs request headers (header matchers,
    /// handler mocks, or header-referencing templates). The interceptor
    /// skips marshalling headers when false.
    #[napi(getter)]
    pub fn needs_request_headers(&self) -> bool {
        self.registry.needs_request_headers()
    }

    /// List all registered handlers.
    ///
    /// Returns an array of handler info objects with id, method/path info,
    /// and MSW's display strings: `pattern` is the predicate as the user
    /// wrote it and `header` is MSW's `info.header` ("GET /users/:id",
    /// "query GetUser (origin: *)"). Equivalent to MSW's
    /// `server.listHandlers()`. WebSocket mocks carry `kind: "websocket"`
    /// (MSW's WebSocketHandler tag).
    #[napi]
    pub fn list_handlers(&self) -> Vec<HandlerInfo> {
        let patterns = self.handler_patterns.read();
        self.registry
            .get_all_mocks_in_registration_order()
            .iter()
            .map(|m| {
                // Declarative mocks never register a display pattern; a
                // single exact URL is still a faithful display form.
                let pattern = patterns.get(m.id.as_str()).cloned().or_else(|| {
                    match m.request.url_patterns.as_slice() {
                        [ferrimock::types::UrlPattern::Exact(path)] => Some(path.clone()),
                        _ => None,
                    }
                });
                let methods: Vec<String> =
                    m.request.methods.iter().map(|m| m.to_string()).collect();
                let header = pattern.as_ref().map(|pattern| {
                    if m.request.graphql_matcher.is_some() {
                        // GraphQL patterns already carry MSW's full header.
                        pattern.clone()
                    } else {
                        // MSW displays method-agnostic handlers as /.+/.
                        let method = methods.first().map_or("/.+/", String::as_str);
                        format!("{method} {pattern}")
                    }
                });
                HandlerInfo {
                    id: m.id.to_string(),
                    methods,
                    enabled: m.enabled,
                    kind: m
                        .streaming
                        .as_ref()
                        .filter(|s| s.is_ws())
                        .map(|_| "websocket".to_string()),
                    pattern,
                    header,
                    match_count: u32::try_from(self.registry.match_count(m.id.as_str()))
                        .unwrap_or(u32::MAX),
                }
            })
            .collect()
    }

    /// Requests a mock has served since the last reset.
    ///
    /// Counting is always on — unlike MSW, asserting a handler ran needs no
    /// spy inside the resolver, and it works for declarative mocks too.
    #[napi]
    pub fn match_count(&self, id: String) -> u32 {
        u32::try_from(self.registry.match_count(&id)).unwrap_or(u32::MAX)
    }

    /// Every mock that has served a request, busiest first.
    #[napi]
    pub fn match_counts(&self) -> Vec<MockMatchCount> {
        self.registry
            .match_counts()
            .into_iter()
            .map(|(mock_id, count)| MockMatchCount {
                mock_id,
                count: u32::try_from(count).unwrap_or(u32::MAX),
            })
            .collect()
    }

    /// Reset every match count — call between tests.
    #[napi]
    pub fn reset_match_counts(&self) {
        self.registry.reset_match_counts();
    }

    /// Coverage report across all registered mocks (served vs unused).
    #[napi]
    pub fn coverage(&self) -> Result<serde_json::Value> {
        serde_json::to_value(self.registry.coverage())
            .map_err(|e| Error::from_reason(format!("Failed to serialize coverage: {e}")))
    }

    /// Current state of a machine instance, or `null` if the machine is not declared.
    #[napi]
    pub fn machine_state(&self, machine: String, key: Option<String>) -> Option<String> {
        let key = key.unwrap_or_default();
        self.registry
            .machines()
            .state_of(&machine, &key)
            .map(|s| s.to_string())
    }

    /// Whether `event` can fire from the machine instance's current state.
    #[napi]
    pub fn machine_can(&self, machine: String, event: String, key: Option<String>) -> bool {
        let key = key.unwrap_or_default();
        self.registry
            .machines()
            .can_fire(&machine, &key, &event, None)
    }

    /// Fire `event` on a machine instance, returning `{ ok, status, from, to?, guard?, allowed? }`.
    #[napi]
    pub fn machine_fire(
        &self,
        machine: String,
        event: String,
        key: Option<String>,
    ) -> Result<serde_json::Value> {
        let key = key.unwrap_or_default();
        let machines = self.registry.machines();
        match machines.fire_with_context(&machine, &key, &event, None) {
            ferrimock::core::machine::Fired::Moved { from, to } => Ok(serde_json::json!({
                "ok": true,
                "status": "moved",
                "from": from.as_str(),
                "to": to.as_str(),
            })),
            ferrimock::core::machine::Fired::NoEdge { from } => Ok(serde_json::json!({
                "ok": false,
                "status": "no_edge",
                "from": from.as_str(),
                "allowed": machines.allowed_events(&machine, &key),
            })),
            ferrimock::core::machine::Fired::Refused { from, guard } => Ok(serde_json::json!({
                "ok": false,
                "status": "refused",
                "from": from.as_str(),
                "guard": guard.as_str(),
            })),
            ferrimock::core::machine::Fired::NoSuchMachine => Err(Error::from_reason(format!(
                "no machine `{machine}` is declared"
            ))),
        }
    }

    /// Force-set a machine instance to a declared state (bypasses edges and guards).
    #[napi]
    pub fn machine_set(&self, machine: String, key: String, state: String) -> Result<()> {
        self.registry
            .machines()
            .force_state(&machine, &key, &state)
            .map_err(|e| Error::from_reason(e.to_string()))
    }

    /// State and transition coverage across all declared machines.
    #[napi]
    pub fn machine_coverage(&self) -> Result<serde_json::Value> {
        serde_json::to_value(self.registry.machines().coverage())
            .map_err(|e| Error::from_reason(format!("Failed to serialize machine coverage: {e}")))
    }

    /// Reset all machine instances and transition coverage — call between tests.
    #[napi]
    pub fn reset_machines(&self) {
        self.registry.machines().reset();
    }

    /// Reset all per-mock chaos PRNG sequence counters back to 0 so seeded chaos
    /// replays identically.
    #[napi]
    pub fn reset_chaos(&self) {
        self.registry.reset_chaos();
    }

    /// Unmatched requests recorded so far (requires `trackUnmatched` enabled).
    #[napi]
    pub fn unmatched(&self) -> Result<serde_json::Value> {
        serde_json::to_value(self.registry.unmatched_requests())
            .map_err(|e| Error::from_reason(format!("Failed to serialize unmatched report: {e}")))
    }

    /// Clear recorded unmatched requests.
    #[napi]
    pub fn reset_unmatched(&self) {
        self.registry.reset_unmatched();
    }

    /// Toggle recording of unmatched requests.
    #[napi]
    pub fn set_track_unmatched(&self, enabled: bool) {
        self.matcher.set_track_unmatched(enabled);
    }

    /// Assert that `id` served `expected` requests (exact count). Throws on mismatch.
    #[napi]
    pub fn verify(&self, id: String, expected: u32) -> Result<u32> {
        let actual = self
            .registry
            .verify(
                &id,
                ferrimock::engine::Expected::Exactly(u64::from(expected)),
            )
            .map_err(|e| Error::from_reason(e.to_string()))?;
        Ok(u32::try_from(actual).unwrap_or(u32::MAX))
    }

    /// Run formal verification over this server's registered mocks, specs, and state machines.
    ///
    /// Distinct from `verify(id, expected)` (which checks runtime call counts).
    /// Accepts an optional JSON-serialized options object and returns a JSON-serialized `CheckReport`.
    #[napi]
    pub fn check(&self, options_json: Option<String>) -> Result<String> {
        let include_global_state = self
            .has_loaded_files
            .load(std::sync::atomic::Ordering::Acquire);
        crate::verify::check_registry(&self.registry, include_global_state, options_json)
    }

    /// Assert that `id` satisfied an expectation (`exactly`, `atLeast`, `atMost`, or `never`).
    /// Throws on mismatch.
    #[napi]
    pub fn verify_expectation(
        &self,
        id: String,
        expectation: JsVerifyExpectation,
    ) -> Result<u32> {
        let expected = match (
            expectation.exactly,
            expectation.at_least,
            expectation.at_most,
            expectation.never,
        ) {
            (Some(n), None, None, None | Some(false)) => {
                ferrimock::engine::Expected::Exactly(u64::from(n))
            }
            (None, Some(n), None, None | Some(false)) => {
                ferrimock::engine::Expected::AtLeast(u64::from(n))
            }
            (None, None, Some(n), None | Some(false)) => {
                ferrimock::engine::Expected::AtMost(u64::from(n))
            }
            (None, None, None, Some(true)) => ferrimock::engine::Expected::Never,
            _ => {
                return Err(Error::from_reason(
                    "VerifyExpectation must specify exactly one of: exactly, atLeast, atMost, or never: true",
                ));
            }
        };
        let actual = self
            .registry
            .verify(&id, expected)
            .map_err(|e| Error::from_reason(e.to_string()))?;
        Ok(u32::try_from(actual).unwrap_or(u32::MAX))
    }

    /// Enable per-request call tracking for a specific mock ID.
    #[napi]
    pub fn enable_call_tracking(&self, id: String, max_calls: Option<u32>) {
        self.registry
            .enable_call_tracking(&id, max_calls.map(|n| n as usize));
    }

    /// Disable per-request call tracking for a specific mock ID.
    #[napi]
    pub fn disable_call_tracking(&self, id: String) {
        self.registry.disable_call_tracking(&id);
    }

    /// Return recorded calls for a specific mock ID (empty if not tracked or uncalled).
    #[napi]
    pub fn get_calls(&self, id: String) -> Vec<JsMockCall> {
        self.registry
            .get_calls(&id)
            .unwrap_or_default()
            .into_iter()
            .map(|call| JsMockCall {
                timestamp: call.timestamp.to_string(),
                method: call.method,
                path: call.path,
                query: call.query,
                headers: call.headers.into_iter().collect(),
                body_hash: call.body_hash,
            })
            .collect()
    }

    /// Clear recorded calls for a specific mock ID, or for all tracked mocks if omitted.
    /// Keeps call tracking enabled on tracked mocks.
    #[napi]
    pub fn clear_calls(&self, id: Option<String>) {
        match id {
            Some(mock_id) => self.registry.clear_calls(&mock_id),
            None => {
                for mock_id in self.registry.get_tracked_mock_ids() {
                    self.registry.clear_calls(&mock_id);
                }
            }
        }
    }

    /// Explain why a request matched — or failed to match — every registered mock.
    /// Read-only: does not consume `once` mocks, increment match counts, or record calls.
    #[napi]
    pub fn explain(
        &self,
        method: String,
        path: String,
        query: Option<String>,
        headers: Option<HashMap<String, String>>,
        body: Option<Either<String, Uint8Array>>,
    ) -> Result<serde_json::Value> {
        let http_method = parse_http_method_fast(&method)?;
        let owned_headers = headers.as_ref().map(build_header_map);
        let header_map: &http::HeaderMap = match &owned_headers {
            Some(h) => h,
            None => empty_header_map(),
        };
        let body_bytes: Option<&[u8]> = body.as_ref().map(|b| match b {
            Either::A(s) => s.as_bytes(),
            Either::B(arr) => arr.as_ref(),
        });

        let report = self.matcher.explain(
            &http_method,
            &path,
            query.as_deref(),
            header_map,
            body_bytes,
        );
        Ok(serialize_match_report(&report))
    }

    /// Suggest safe widenings for existing mocks that would cover recorded unmatched requests.
    #[napi]
    pub fn suggestions(&self) -> Result<serde_json::Value> {
        let unmatched = self.registry.unmatched_requests();
        let list = ferrimock::engine::suggest(&self.matcher, &unmatched.requests);
        serde_json::to_value(list)
            .map_err(|e| Error::from_reason(format!("Failed to serialize suggestions: {e}")))
    }

    /// Host scope of currently enabled mocks (`"empty"`, `"all"`, or `"hosts"`).
    #[napi]
    pub fn intercept_scope(&self) -> JsInterceptScope {
        match self.registry.intercept_scope() {
            ferrimock::types::HostScope::Empty => JsInterceptScope {
                mode: "empty".to_string(),
                hosts: Vec::new(),
            },
            ferrimock::types::HostScope::AllHosts => JsInterceptScope {
                mode: "all".to_string(),
                hosts: Vec::new(),
            },
            ferrimock::types::HostScope::Hosts(matchers) => {
                let mut hosts = Vec::new();
                for matcher in &matchers {
                    collect_host_patterns(matcher, &mut hosts);
                }
                hosts.sort();
                hosts.dedup();
                JsInterceptScope {
                    mode: "hosts".to_string(),
                    hosts,
                }
            }
        }
    }

    /// Every WebSocket mock matching a connection handshake, in
    /// precedence order — the interceptor lane dispatches an intercepted
    /// connection to ALL matching `ws` handlers (MSW semantics). No side
    /// effects (no `once` consumption, no call tracking).
    ///
    /// @param url - The connection URL (`wss://host/path`).
    #[napi]
    pub fn match_ws_connections(&self, url: String) -> Result<Vec<WsConnectionMatch>> {
        let uri: http::Uri = url
            .parse()
            .map_err(|e| Error::from_reason(format!("Invalid WebSocket URL: {e}")))?;
        let host = uri
            .authority()
            .map_or_default(std::string::ToString::to_string);
        let path = uri.path().to_string();
        let query = uri.query().map(str::to_string);
        // The intercepted connection URL carries the real scheme, so
        // HrefRegex patterns only test that reconstruction (a regex
        // pinning `ws://` must not match a `wss://` connection here).
        let scheme = uri.scheme_str().filter(|s| *s == "ws" || *s == "wss");

        let mut headers = http::HeaderMap::new();
        if let Ok(value) = http::HeaderValue::from_str(&host) {
            headers.insert(http::header::HOST, value);
        }
        headers.insert(
            http::header::UPGRADE,
            http::HeaderValue::from_static("websocket"),
        );
        headers.insert(
            http::header::CONNECTION,
            http::HeaderValue::from_static("Upgrade"),
        );

        Ok(self
            .matcher
            .find_ws_matches(&path, query.as_deref(), &headers, scheme)
            .into_iter()
            .map(|m| WsConnectionMatch {
                mock_id: m.mock.id.to_string(),
                params: crate::request_context::msw_params_map(&m.captures),
            })
            .collect())
    }

    /// Start the mock server on the given port.
    ///
    /// @param port - Port number (default: 0 for random available port).
    /// @returns The URL the server is listening on (e.g., `http://127.0.0.1:3000`).
    #[napi]
    pub async fn listen(&self, port: Option<u32>) -> Result<String> {
        {
            let guard = self.shutdown_tx.lock();
            if guard.is_some() {
                return Err(Error::from_reason("Server is already running"));
            }
        }

        let port = port.unwrap_or(0) as u16;
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

        let matcher = self.matcher.clone();

        let listener = tokio::net::TcpListener::bind(format!("127.0.0.1:{port}"))
            .await
            .map_err(|e| Error::from_reason(format!("Failed to bind: {e}")))?;

        let actual_port = listener
            .local_addr()
            .map_err(|e| Error::from_reason(format!("Failed to get address: {e}")))?
            .port();

        self.port
            .store(actual_port, std::sync::atomic::Ordering::Relaxed);

        let state = Arc::new(ServerState { matcher });

        let app = axum::Router::new().fallback(mock_handler).with_state(state);

        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await
                .ok();
        });

        *self.shutdown_tx.lock() = Some(shutdown_tx);
        Ok(format!("http://127.0.0.1:{actual_port}"))
    }

    /// Stop the mock server.
    #[napi]
    pub async fn close(&self) -> Result<()> {
        let tx = self.shutdown_tx.lock().take();
        if let Some(tx) = tx {
            let _ = tx.send(());
        }
        self.port.store(0, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// Check if the server is running.
    #[napi(getter)]
    pub fn is_running(&self) -> bool {
        self.shutdown_tx.lock().is_some()
    }

    /// Get the port the server is listening on.
    #[napi(getter)]
    pub fn port(&self) -> Option<u32> {
        let p = self.port.load(std::sync::atomic::Ordering::Relaxed);
        if p == 0 { None } else { Some(u32::from(p)) }
    }

    /// Sync-first request matching on the JS thread.
    ///
    /// Executes wait-free Rust matching (`ArcSwap<RoutingSnapshot>`) and either
    /// declarative synchronous response generation or direct `FunctionRef` JS
    /// handler invocation **without hopping to Tokio or creating a Promise** on
    /// the common synchronous path.
    ///
    /// Automatically returns a `Promise<MatchedResponse | null>` when a JS
    /// handler returns a Promise or a matched declarative mock needs async I/O
    /// (`delay`, `BodySource::File`, or async handler).
    #[napi(ts_return_type = "MatchedResponse | Promise<MatchedResponse | null> | null")]
    #[allow(clippy::too_many_arguments)]
    pub fn match_request_fast<'env>(
        &self,
        env: &'env Env,
        method: String,
        path: String,
        query: Option<String>,
        headers: Option<HashMap<String, String>>,
        body: Option<Either<String, Uint8Array>>,
        request_id: Option<String>,
        host: Option<String>,
    ) -> Result<Unknown<'env>> {
        let http_method = parse_http_method_fast(&method)?;
        let owned_headers = headers.as_ref().map(build_header_map);
        let header_map: &http::HeaderMap = match &owned_headers {
            Some(h) => h,
            None => empty_header_map(),
        };
        let body_bytes: Option<&[u8]> = body.as_ref().map(|b| match b {
            Either::A(s) => s.as_bytes(),
            Either::B(arr) => arr.as_ref(),
        });

        let mut exclude: Vec<String> = Vec::new();
        let mut req = MockRequest::new(
            &http_method,
            &path,
            query.as_deref(),
            header_map,
            body_bytes,
        );
        if let Some(ref h) = host {
            req = req.with_host(h.as_str());
        }

        loop {
            let Some(mock_match) = self.matcher.find_match_request(&req, &exclude) else {
                #[allow(unsafe_code)]
                let raw =
                    unsafe { ToNapiValue::to_napi_value(env.raw(), None::<MatchedResponse>)? };
                #[allow(unsafe_code)]
                return unsafe { Unknown::from_napi_value(env.raw(), raw) };
            };

            let mock_def = &mock_match.mock;
            let captures = mock_match.captures;

            // DynamicStream mock (McpAutoLifecycle, serve: mcp, declarative response.ai, match.mcp)
            if let Some(ferrimock::types::StreamingResponse::DynamicStream(stream_fn)) =
                &mock_def.streaming
            {
                let mut context = RequestContext::from_request(
                    http_method.as_str(),
                    &path,
                    query.as_deref(),
                    header_map,
                    body_bytes,
                );
                context.captures = captures;
                context.vars = mock_def.vars.clone();

                let stream_fn = Arc::clone(stream_fn);
                let mock_id = mock_def.id.to_string();
                let default_status = mock_def.response.status;
                let def_headers = mock_def.response.headers.clone();
                let sse_streams = Arc::clone(&self.sse_streams);
                let sse_counter = Arc::clone(&self.sse_stream_counter);

                let promise = env.spawn_future_with_callback(
                    async move {
                        let outcome = stream_fn(context).await.map_err(|e| {
                            Error::from_reason(format!("DynamicStream handler failed: {e}"))
                        })?;
                        Ok(outcome)
                    },
                    move |_env, outcome| -> Result<Option<MatchedResponse>> {
                        Ok(Some(finish_dynamic_stream_outcome(
                            &sse_streams,
                            &sse_counter,
                            &mock_id,
                            default_status,
                            &def_headers,
                            outcome,
                        )))
                    },
                )?;
                #[allow(unsafe_code)]
                return unsafe { Unknown::from_napi_value(env.raw(), promise.raw()) };
            }

            if matches!(&mock_def.response.body, BodySource::ForeignHandler(_)) {
                let mut context = RequestContext::from_request_for_handler(
                    http_method.as_str(),
                    &path,
                    query.as_deref(),
                    header_map,
                    body_bytes,
                );
                context.captures = captures;
                let mock_id = mock_def.id.to_string();
                let default_status = mock_def.response.status;
                let def_headers = mock_def.response.headers.clone();
                let kind = handler_kind_for(mock_def);
                let once = mock_def.once;

                // Validate MCP protocol version & session ID for standalone `mcp.*` handlers
                let mcp_session_headers = if kind == HandlerKind::Mcp {
                    match crate::mcp_ns::validate_mcp_request_session(
                        &self.registry,
                        mock_def,
                        &context,
                    ) {
                        Ok(hdrs) => hdrs,
                        Err(err_dynamic) => {
                            let matched = build_matched_response(
                                &mock_id,
                                default_status,
                                &def_headers,
                                err_dynamic,
                            );
                            #[allow(unsafe_code)]
                            let raw =
                                unsafe { ToNapiValue::to_napi_value(env.raw(), Some(matched))? };
                            #[allow(unsafe_code)]
                            return unsafe { Unknown::from_napi_value(env.raw(), raw) };
                        }
                    }
                } else {
                    HashMap::new()
                };

                let ai_protocol = mock_def
                    .request
                    .ai_matcher
                    .as_ref()
                    .and_then(|m| m.protocol);
                let ai_ctx = (kind == HandlerKind::Ai).then(|| {
                    let mut c = RequestContext::from_request(
                        http_method.as_str(),
                        &path,
                        query.as_deref(),
                        header_map,
                        body_bytes,
                    );
                    c.captures = context.captures.clone();
                    c
                });

                let raw_result = {
                    let refs = self.handler_refs.read();
                    let fn_ref = refs.get(&mock_id).ok_or_else(|| {
                        Error::from_reason(format!("No FunctionRef for handler: {mock_id}"))
                    })?;
                    let func = fn_ref.borrow_back(env)?;
                    let arg = ResolverArg::new(kind, context, request_id.clone());
                    let raw: Unknown = func.call(arg)?;
                    raw
                };

                let mut is_promise = false;
                #[allow(unsafe_code)]
                unsafe {
                    napi::sys::napi_is_promise(env.raw(), raw_result.raw(), &mut is_promise);
                }

                if is_promise {
                    #[allow(unsafe_code)]
                    let promise_raw: PromiseRaw<'_, Option<HandlerResponse>> =
                        unsafe { FromNapiValue::from_napi_value(env.raw(), raw_result.raw())? };

                    let registry = Arc::clone(&self.registry);
                    let matcher = self.matcher.clone();
                    let handler_refs = Arc::clone(&self.handler_refs);
                    let sse_streams = Arc::clone(&self.sse_streams);
                    let sse_counter = Arc::clone(&self.sse_stream_counter);
                    let next_method = http_method.clone();
                    let next_path = path.clone();
                    let next_query = query.clone();
                    let next_headers = header_map.clone();
                    let next_body = body_bytes.map(<[u8]>::to_vec);
                    let next_request_id = request_id.clone();
                    let next_host = host.clone();
                    let mut next_exclude = exclude;
                    next_exclude.push(mock_id.clone());

                    let chained = promise_raw.then(move |ctx| match ctx.value {
                        Some(js_resp) => {
                            let dynamic: DynamicResponse = js_resp.into();
                            if let Some(ai_req_ctx) = ai_ctx
                                && crate::ai_ns::is_ai_marker_response(&dynamic)
                            {
                                let sse_streams_cb = Arc::clone(&sse_streams);
                                let sse_counter_cb = Arc::clone(&sse_counter);
                                let mock_id_cb = mock_id.clone();
                                let def_headers_cb = def_headers.clone();
                                let p = ctx.env.spawn_future_with_callback(
                                    async move {
                                        crate::ai_ns::lower_ai_marker_response(
                                            ai_protocol,
                                            dynamic,
                                            ai_req_ctx,
                                        )
                                        .await
                                    },
                                    move |_env, outcome| -> Result<Option<MatchedResponse>> {
                                        Ok(Some(finish_dynamic_stream_outcome(
                                            &sse_streams_cb,
                                            &sse_counter_cb,
                                            &mock_id_cb,
                                            default_status,
                                            &def_headers_cb,
                                            outcome,
                                        )))
                                    },
                                )?;
                                return Ok(MaybePromise(p.raw()));
                            }
                            let mut matched = build_matched_response(
                                &mock_id,
                                default_status,
                                &def_headers,
                                dynamic,
                            );
                            merge_extra_headers(&mut matched, &mcp_session_headers);
                            MaybePromise::resolved(&ctx.env, Some(matched))
                        }
                        None => {
                            if once {
                                matcher.reenable_mock(&mock_id);
                            }
                            continue_async_fallthrough(
                                &ctx.env,
                                &registry,
                                &matcher,
                                &handler_refs,
                                &sse_streams,
                                &sse_counter,
                                next_method,
                                next_path,
                                next_query,
                                next_headers,
                                next_body,
                                next_request_id,
                                next_host,
                                next_exclude,
                            )
                        }
                    })?;

                    #[allow(unsafe_code)]
                    return unsafe { Unknown::from_napi_value(env.raw(), chained.raw()) };
                }

                // Sync JS handler: zero Promise overhead, zero 2nd O(N) scan!
                #[allow(unsafe_code)]
                let resp: Option<HandlerResponse> =
                    unsafe { FromNapiValue::from_napi_value(env.raw(), raw_result.raw())? };

                match resp {
                    Some(js_resp) => {
                        let dynamic: DynamicResponse = js_resp.into();
                        if let Some(ai_req_ctx) = ai_ctx
                            && crate::ai_ns::is_ai_marker_response(&dynamic)
                        {
                            let sse_streams = Arc::clone(&self.sse_streams);
                            let sse_counter = Arc::clone(&self.sse_stream_counter);
                            let p = env.spawn_future_with_callback(
                                async move {
                                    crate::ai_ns::lower_ai_marker_response(
                                        ai_protocol,
                                        dynamic,
                                        ai_req_ctx,
                                    )
                                    .await
                                },
                                move |_env, outcome| -> Result<Option<MatchedResponse>> {
                                    Ok(Some(finish_dynamic_stream_outcome(
                                        &sse_streams,
                                        &sse_counter,
                                        &mock_id,
                                        default_status,
                                        &def_headers,
                                        outcome,
                                    )))
                                },
                            )?;
                            #[allow(unsafe_code)]
                            return unsafe { Unknown::from_napi_value(env.raw(), p.raw()) };
                        }
                        let mut matched = build_matched_response(
                            &mock_id,
                            default_status,
                            &def_headers,
                            dynamic,
                        );
                        merge_extra_headers(&mut matched, &mcp_session_headers);
                        #[allow(unsafe_code)]
                        let raw = unsafe { ToNapiValue::to_napi_value(env.raw(), Some(matched))? };
                        #[allow(unsafe_code)]
                        return unsafe { Unknown::from_napi_value(env.raw(), raw) };
                    }
                    None => {
                        if once {
                            self.matcher.reenable_mock(&mock_id);
                        }
                        exclude.push(mock_id);
                        continue;
                    }
                }
            }

            // Declarative sync fast path (Inline / FileCached / Template without delay)
            if mock_def.response.can_generate_sync() {
                let dynamic = mock_def
                    .response
                    .generate_dynamic_sync(
                        http_method.as_str(),
                        &path,
                        query.as_deref(),
                        header_map,
                        body_bytes,
                        captures,
                        mock_def.vars.as_ref(),
                    )
                    .map_err(|e| Error::from_reason(format!("Response generation failed: {e}")))?;

                let matched = build_matched_response(
                    &mock_def.id,
                    mock_def.response.status,
                    &mock_def.response.headers,
                    dynamic,
                );
                #[allow(unsafe_code)]
                let raw = unsafe { ToNapiValue::to_napi_value(env.raw(), Some(matched))? };
                #[allow(unsafe_code)]
                return unsafe { Unknown::from_napi_value(env.raw(), raw) };
            }

            // Async declarative mock (delay, File body, or async Rust handler):
            // spawn ONLY this single response generation on Tokio.
            let mock_arc = Arc::clone(mock_def);
            let method_str = http_method.as_str().to_string();
            let path_owned = path;
            let query_owned = query;
            let headers_owned = header_map.clone();
            let body_owned = body_bytes.map(<[u8]>::to_vec);

            let promise = env.spawn_future_with_callback(
                async move {
                    let dynamic = mock_arc
                        .response
                        .generate_dynamic(
                            &method_str,
                            &path_owned,
                            query_owned.as_deref(),
                            &headers_owned,
                            body_owned.as_deref(),
                            captures,
                            mock_arc.vars.as_ref(),
                        )
                        .await
                        .map_err(|e| {
                            Error::from_reason(format!("Response generation failed: {e}"))
                        })?;
                    Ok((mock_arc, dynamic))
                },
                move |_env, (mock_arc, dynamic)| -> Result<Option<MatchedResponse>> {
                    Ok(Some(build_matched_response(
                        &mock_arc.id,
                        mock_arc.response.status,
                        &mock_arc.response.headers,
                        dynamic,
                    )))
                },
            )?;

            #[allow(unsafe_code)]
            return unsafe { Unknown::from_napi_value(env.raw(), promise.raw()) };
        }
    }

    /// Match a request and return a discriminated action (`"full"`, `"network_error"`,
    /// or `"patch_upstream"`) for adapters that can execute upstream fetches and
    /// apply response patches (e.g. `@ferrimock/playwright`).
    ///
    /// Returns synchronously for declarative sync/patch/network-error mocks and
    /// synchronous JS handlers, or a `Promise<JsMatchedAction | null>` for async
    /// handlers and async declarative mocks (delay / file body).
    #[napi(ts_return_type = "JsMatchedAction | Promise<JsMatchedAction | null> | null")]
    #[allow(clippy::too_many_arguments)]
    pub fn match_request_action<'env>(
        &self,
        env: &'env Env,
        method: String,
        path: String,
        query: Option<String>,
        headers: Option<HashMap<String, String>>,
        body: Option<Either<String, Uint8Array>>,
        request_id: Option<String>,
        host: Option<String>,
    ) -> Result<Unknown<'env>> {
        let http_method = parse_http_method_fast(&method)?;
        let owned_headers = headers.as_ref().map(build_header_map);
        let header_map: &http::HeaderMap = match &owned_headers {
            Some(h) => h,
            None => empty_header_map(),
        };
        let body_bytes: Option<&[u8]> = body.as_ref().map(|b| match b {
            Either::A(s) => s.as_bytes(),
            Either::B(arr) => arr.as_ref(),
        });

        let mut exclude: Vec<String> = Vec::new();
        let mut req = MockRequest::new(
            &http_method,
            &path,
            query.as_deref(),
            header_map,
            body_bytes,
        );
        if let Some(ref h) = host {
            req = req.with_host(h.as_str());
        }

        loop {
            let Some(mock_match) = self.matcher.find_match_request(&req, &exclude) else {
                #[allow(unsafe_code)]
                let raw =
                    unsafe { ToNapiValue::to_napi_value(env.raw(), None::<JsMatchedAction>)? };
                #[allow(unsafe_code)]
                return unsafe { Unknown::from_napi_value(env.raw(), raw) };
            };

            let mock_def = &mock_match.mock;
            let captures = mock_match.captures;

            // PatchUpstream: request transforms or response patch mode
            let has_request_transforms = mock_def.request_transforms.is_some();
            let has_response_patches = matches!(
                &mock_def.response.mode,
                ferrimock::types::ResponseMode::Patch { .. }
            );
            if has_request_transforms || has_response_patches {
                let action = build_patch_upstream_action(
                    &self.pending_patches,
                    &self.patch_counter,
                    mock_def,
                    captures,
                    &http_method,
                    &path,
                    query.as_deref(),
                    header_map,
                    body_bytes,
                )?;
                #[allow(unsafe_code)]
                let raw = unsafe { ToNapiValue::to_napi_value(env.raw(), Some(action))? };
                #[allow(unsafe_code)]
                return unsafe { Unknown::from_napi_value(env.raw(), raw) };
            }

            // DynamicStream mock (McpAutoLifecycle, serve: mcp, declarative response.ai, match.mcp)
            if let Some(ferrimock::types::StreamingResponse::DynamicStream(stream_fn)) =
                &mock_def.streaming
            {
                let mut context = RequestContext::from_request(
                    http_method.as_str(),
                    &path,
                    query.as_deref(),
                    header_map,
                    body_bytes,
                );
                context.captures = captures;
                context.vars = mock_def.vars.clone();

                let stream_fn = Arc::clone(stream_fn);
                let mock_id = mock_def.id.to_string();
                let default_status = mock_def.response.status;
                let def_headers = mock_def.response.headers.clone();

                let promise = env.spawn_future_with_callback(
                    async move {
                        let outcome = stream_fn(context).await.map_err(|e| {
                            Error::from_reason(format!("DynamicStream handler failed: {e}"))
                        })?;
                        let dynamic = match outcome {
                            ferrimock::types::DynamicStreamOutcome::Buffered(d) => d,
                            ferrimock::types::DynamicStreamOutcome::Sse {
                                status,
                                headers,
                                rx,
                            } => collect_sse_outcome_to_dynamic(status, headers, rx).await?,
                        };
                        Ok(dynamic)
                    },
                    move |_env, dynamic| -> Result<Option<JsMatchedAction>> {
                        Ok(dynamic_to_matched_action(
                            &mock_id,
                            default_status,
                            &def_headers,
                            dynamic,
                        ))
                    },
                )?;
                #[allow(unsafe_code)]
                return unsafe { Unknown::from_napi_value(env.raw(), promise.raw()) };
            }

            // JS handler mock (sync or async, with fallthrough)
            if matches!(&mock_def.response.body, BodySource::ForeignHandler(_)) {
                let mut context = RequestContext::from_request_for_handler(
                    http_method.as_str(),
                    &path,
                    query.as_deref(),
                    header_map,
                    body_bytes,
                );
                context.captures = captures;
                let mock_id = mock_def.id.to_string();
                let default_status = mock_def.response.status;
                let def_headers = mock_def.response.headers.clone();
                let kind = handler_kind_for(mock_def);
                let once = mock_def.once;

                let mcp_session_headers = if kind == HandlerKind::Mcp {
                    match crate::mcp_ns::validate_mcp_request_session(
                        &self.registry,
                        mock_def,
                        &context,
                    ) {
                        Ok(hdrs) => hdrs,
                        Err(err_dynamic) => {
                            let action = dynamic_to_matched_action(
                                &mock_id,
                                default_status,
                                &def_headers,
                                err_dynamic,
                            );
                            #[allow(unsafe_code)]
                            let raw = unsafe { ToNapiValue::to_napi_value(env.raw(), action)? };
                            #[allow(unsafe_code)]
                            return unsafe { Unknown::from_napi_value(env.raw(), raw) };
                        }
                    }
                } else {
                    HashMap::new()
                };

                let ai_protocol = mock_def
                    .request
                    .ai_matcher
                    .as_ref()
                    .and_then(|m| m.protocol);
                let ai_ctx = (kind == HandlerKind::Ai).then(|| {
                    let mut c = RequestContext::from_request(
                        http_method.as_str(),
                        &path,
                        query.as_deref(),
                        header_map,
                        body_bytes,
                    );
                    c.captures = context.captures.clone();
                    c
                });

                let raw_result = {
                    let refs = self.handler_refs.read();
                    let fn_ref = refs.get(&mock_id).ok_or_else(|| {
                        Error::from_reason(format!("No FunctionRef for handler: {mock_id}"))
                    })?;
                    let func = fn_ref.borrow_back(env)?;
                    let arg = ResolverArg::new(kind, context, request_id.clone());
                    let raw: Unknown = func.call(arg)?;
                    raw
                };

                let mut is_promise = false;
                #[allow(unsafe_code)]
                unsafe {
                    napi::sys::napi_is_promise(env.raw(), raw_result.raw(), &mut is_promise);
                }

                if is_promise {
                    #[allow(unsafe_code)]
                    let promise_raw: PromiseRaw<'_, Option<HandlerResponse>> =
                        unsafe { FromNapiValue::from_napi_value(env.raw(), raw_result.raw())? };

                    let registry = Arc::clone(&self.registry);
                    let matcher = self.matcher.clone();
                    let handler_refs = Arc::clone(&self.handler_refs);
                    let pending_patches = Arc::clone(&self.pending_patches);
                    let patch_counter = Arc::clone(&self.patch_counter);
                    let next_method = http_method.clone();
                    let next_path = path.clone();
                    let next_query = query.clone();
                    let next_headers = header_map.clone();
                    let next_body = body_bytes.map(<[u8]>::to_vec);
                    let next_request_id = request_id.clone();
                    let next_host = host.clone();
                    let mut next_exclude = exclude;
                    next_exclude.push(mock_id.clone());

                    let chained = promise_raw.then(move |ctx| match ctx.value {
                        Some(js_resp) => {
                            let mut dynamic: DynamicResponse = js_resp.into();
                            if let Some(ai_req_ctx) = ai_ctx
                                && crate::ai_ns::is_ai_marker_response(&dynamic)
                            {
                                let mock_id_cb = mock_id.clone();
                                let def_headers_cb = def_headers.clone();
                                let p = ctx.env.spawn_future_with_callback(
                                    async move {
                                        let outcome = crate::ai_ns::lower_ai_marker_response(
                                            ai_protocol,
                                            dynamic,
                                            ai_req_ctx,
                                        )
                                        .await?;
                                        match outcome {
                                            ferrimock::types::DynamicStreamOutcome::Buffered(d) => {
                                                Ok(d)
                                            }
                                            ferrimock::types::DynamicStreamOutcome::Sse {
                                                status,
                                                headers,
                                                rx,
                                            } => {
                                                collect_sse_outcome_to_dynamic(status, headers, rx)
                                                    .await
                                            }
                                        }
                                    },
                                    move |_env, dynamic| -> Result<Option<JsMatchedAction>> {
                                        Ok(dynamic_to_matched_action(
                                            &mock_id_cb,
                                            default_status,
                                            &def_headers_cb,
                                            dynamic,
                                        ))
                                    },
                                )?;
                                return Ok(MaybePromise(p.raw()));
                            }
                            if !mcp_session_headers.is_empty() {
                                let hdrs = dynamic.headers.get_or_insert_with(Default::default);
                                for (k, v) in &mcp_session_headers {
                                    if !hdrs.keys().any(|ek| ek.eq_ignore_ascii_case(k)) {
                                        hdrs.insert(k.clone(), v.clone());
                                    }
                                }
                            }
                            let action = dynamic_to_matched_action(
                                &mock_id,
                                default_status,
                                &def_headers,
                                dynamic,
                            );
                            MaybePromise::resolved_action(&ctx.env, action)
                        }
                        None => {
                            if once {
                                matcher.reenable_mock(&mock_id);
                            }
                            continue_async_action_fallthrough(
                                &ctx.env,
                                &registry,
                                &matcher,
                                &handler_refs,
                                &pending_patches,
                                &patch_counter,
                                next_method,
                                next_path,
                                next_query,
                                next_headers,
                                next_body,
                                next_request_id,
                                next_host,
                                next_exclude,
                            )
                        }
                    })?;

                    #[allow(unsafe_code)]
                    return unsafe { Unknown::from_napi_value(env.raw(), chained.raw()) };
                }

                #[allow(unsafe_code)]
                let resp: Option<HandlerResponse> =
                    unsafe { FromNapiValue::from_napi_value(env.raw(), raw_result.raw())? };

                match resp {
                    Some(js_resp) => {
                        let mut dynamic: DynamicResponse = js_resp.into();
                        if let Some(ai_req_ctx) = ai_ctx
                            && crate::ai_ns::is_ai_marker_response(&dynamic)
                        {
                            let p = env.spawn_future_with_callback(
                                async move {
                                    let outcome = crate::ai_ns::lower_ai_marker_response(
                                        ai_protocol,
                                        dynamic,
                                        ai_req_ctx,
                                    )
                                    .await?;
                                    match outcome {
                                        ferrimock::types::DynamicStreamOutcome::Buffered(d) => {
                                            Ok(d)
                                        }
                                        ferrimock::types::DynamicStreamOutcome::Sse {
                                            status,
                                            headers,
                                            rx,
                                        } => {
                                            collect_sse_outcome_to_dynamic(status, headers, rx)
                                                .await
                                        }
                                    }
                                },
                                move |_env, dynamic| -> Result<Option<JsMatchedAction>> {
                                    Ok(dynamic_to_matched_action(
                                        &mock_id,
                                        default_status,
                                        &def_headers,
                                        dynamic,
                                    ))
                                },
                            )?;
                            #[allow(unsafe_code)]
                            return unsafe { Unknown::from_napi_value(env.raw(), p.raw()) };
                        }
                        if !mcp_session_headers.is_empty() {
                            let hdrs = dynamic.headers.get_or_insert_with(Default::default);
                            for (k, v) in &mcp_session_headers {
                                if !hdrs.keys().any(|ek| ek.eq_ignore_ascii_case(k)) {
                                    hdrs.insert(k.clone(), v.clone());
                                }
                            }
                        }
                        let action = dynamic_to_matched_action(
                            &mock_id,
                            default_status,
                            &def_headers,
                            dynamic,
                        );
                        #[allow(unsafe_code)]
                        let raw = unsafe { ToNapiValue::to_napi_value(env.raw(), action)? };
                        #[allow(unsafe_code)]
                        return unsafe { Unknown::from_napi_value(env.raw(), raw) };
                    }
                    None => {
                        if once {
                            self.matcher.reenable_mock(&mock_id);
                        }
                        exclude.push(mock_id);
                        continue;
                    }
                }
            }

            // Declarative sync fast path
            if mock_def.response.can_generate_sync() {
                let dynamic = mock_def
                    .response
                    .generate_dynamic_sync(
                        http_method.as_str(),
                        &path,
                        query.as_deref(),
                        header_map,
                        body_bytes,
                        captures,
                        mock_def.vars.as_ref(),
                    )
                    .map_err(|e| Error::from_reason(format!("Response generation failed: {e}")))?;

                let action = dynamic_to_matched_action(
                    &mock_def.id,
                    mock_def.response.status,
                    &mock_def.response.headers,
                    dynamic,
                );
                #[allow(unsafe_code)]
                let raw = unsafe { ToNapiValue::to_napi_value(env.raw(), action)? };
                #[allow(unsafe_code)]
                return unsafe { Unknown::from_napi_value(env.raw(), raw) };
            }

            // Async declarative mock (delay, File body, or async Rust handler)
            let mock_arc = Arc::clone(mock_def);
            let method_str = http_method.as_str().to_string();
            let path_owned = path;
            let query_owned = query;
            let headers_owned = header_map.clone();
            let body_owned = body_bytes.map(<[u8]>::to_vec);

            let promise = env.spawn_future_with_callback(
                async move {
                    let dynamic = mock_arc
                        .response
                        .generate_dynamic(
                            &method_str,
                            &path_owned,
                            query_owned.as_deref(),
                            &headers_owned,
                            body_owned.as_deref(),
                            captures,
                            mock_arc.vars.as_ref(),
                        )
                        .await
                        .map_err(|e| {
                            Error::from_reason(format!("Response generation failed: {e}"))
                        })?;
                    Ok((mock_arc, dynamic))
                },
                move |_env, (mock_arc, dynamic)| -> Result<Option<JsMatchedAction>> {
                    Ok(dynamic_to_matched_action(
                        &mock_arc.id,
                        mock_arc.response.status,
                        &mock_arc.response.headers,
                        dynamic,
                    ))
                },
            )?;

            #[allow(unsafe_code)]
            return unsafe { Unknown::from_napi_value(env.raw(), promise.raw()) };
        }
    }

    /// Consume a pending patch handle created by `matchRequestAction()` and apply
    /// the response patches in Rust via `MockMatcher::apply_patches`.
    #[napi]
    pub fn apply_upstream_patch(
        &self,
        patch_handle_id: String,
        status: u32,
        headers: HashMap<String, String>,
        body: Uint8Array,
    ) -> Result<MatchedResponse> {
        let pending = self
            .pending_patches
            .lock()
            .remove(&patch_handle_id)
            .ok_or_else(|| {
                Error::from_reason(format!(
                    "Unknown or already consumed patch handle: {patch_handle_id}"
                ))
            })?;

        let status_u16 = u16::try_from(status)
            .map_err(|_| Error::from_reason(format!("Invalid HTTP status code: {status}")))?;
        let http_status = http::StatusCode::from_u16(status_u16)
            .map_err(|e| Error::from_reason(format!("Invalid HTTP status code {status}: {e}")))?;

        let mut header_map = build_header_map(&headers);
        // Keep upstream response headers intact for patcher (gzip decompression, header patching).
        let mut upstream = http::Response::new(bytes::Bytes::copy_from_slice(body.as_ref()));
        *upstream.status_mut() = http_status;
        *upstream.headers_mut() = std::mem::take(&mut header_map);

        let patched = pending
            .plan
            .apply_response(upstream, Some(pending.request_context))
            .map_err(|e| Error::from_reason(format!("Failed to apply upstream patches: {e}")))?;

        let (patched_parts, patched_body) = patched.into_parts();
        let mut out_headers: HashMap<String, String> =
            HashMap::with_capacity(patched_parts.headers.len());
        for (name, value) in &patched_parts.headers {
            if let Ok(val_str) = value.to_str() {
                let key = name.as_str().to_string();
                if key == "set-cookie" {
                    out_headers
                        .entry(key)
                        .and_modify(|existing| {
                            existing.push('\n');
                            existing.push_str(val_str);
                        })
                        .or_insert_with(|| val_str.to_string());
                } else {
                    out_headers.insert(key, val_str.to_string());
                }
            }
        }

        let body_u8 = if patched_body.is_empty() {
            Uint8Array::new(Vec::new())
        } else {
            Uint8Array::with_data_copied(patched_body.as_ref())
        };

        Ok(MatchedResponse {
            status: u32::from(patched_parts.status.as_u16()),
            status_text: None,
            headers: out_headers,
            body: body_u8,
            mock_id: pending.plan.mock_id.to_string(),
            fallthrough: None,
            sse_stream_id: None,
        })
    }

    /// Match a request against the mock registry and generate the response.
    ///
    /// **Optimization**: For handler mocks, uses `FunctionRef` to call the JS
    /// handler directly from the deferred resolver callback (JS thread).
    /// This eliminates the ~22us TSFN queue+wakeup overhead, replacing it with
    /// a direct `napi_call_function` (~1us).
    ///
    /// Flow:
    /// 1. Rust matching on tokio (~12us)
    /// 2. Deferred resolver on JS thread:
    ///    - Declarative: response already built
    ///    - Handler: FunctionRef direct call (~1us)
    ///
    /// Returns null if no mock matches. When a handler falls through
    /// (returns null/undefined), resolves with `{ fallthrough: true,
    /// mockId }` — re-call with that ID added to `excludeIds` to try the
    /// next candidate (MSW semantics; the JS interceptor loops).
    #[allow(private_interfaces)] // MaybePromise is an internal raw-value wrapper
    #[napi(ts_return_type = "Promise<MatchedResponse | null>")]
    #[allow(clippy::too_many_arguments)]
    pub fn match_request<'env>(
        &self,
        env: &'env Env,
        method: String,
        path: String,
        query: Option<String>,
        headers: Option<HashMap<String, String>>,
        body: Option<Either<String, Uint8Array>>,
        request_id: Option<String>,
        exclude_ids: Option<Vec<String>>,
    ) -> Result<PromiseRaw<'env, MaybePromise>> {
        let handler_refs = Arc::clone(&self.handler_refs);
        // Reuse the long-lived matcher (cheap Arc-based clone) instead of
        // building a fresh one with an empty LRU per request.
        let matcher = self.matcher.clone();
        // Second clone captured by the JS-thread resolver: undoes `once`
        // consumption when the handler falls through.
        let resolver_matcher = self.matcher.clone();

        // Copy the body out of JS-owned memory before crossing to tokio
        // (a Uint8Array view must not outlive the JS callframe).
        let body: Option<Vec<u8>> = body.map(|b| match b {
            Either::A(s) => s.into_bytes(),
            Either::B(arr) => arr.to_vec(),
        });

        env.spawn_future_with_callback(
            // === Phase 1: Rust matching on tokio ===
            async move {
                let http_method: http::Method = method
                    .parse()
                    .map_err(|e| Error::from_reason(format!("Invalid method: {e}")))?;

                let mut header_map = http::HeaderMap::new();
                if let Some(ref h) = headers {
                    for (name, value) in h {
                        if let (Ok(n), Ok(v)) = (
                            http::header::HeaderName::try_from(name.as_str()),
                            http::header::HeaderValue::try_from(value.as_str()),
                        ) {
                            header_map.insert(n, v);
                        }
                    }
                }

                let body_bytes = body.as_deref();

                // Collect the whole fall-through chain in this one pass. Only a
                // handler can fall through, so the walk stops at the first
                // declarative candidate — nothing after it is ever reachable,
                // and generating responses for candidates that never run would
                // charge every single-match request for the rare deep chain.
                let mut exclude: Vec<String> = exclude_ids.clone().unwrap_or_default();
                let mut candidates: Vec<Candidate> = Vec::new();

                loop {
                    let Some(mock_match) = matcher.find_match_excluding(
                        &http_method,
                        &path,
                        query.as_deref(),
                        &header_map,
                        body_bytes,
                        &exclude,
                    ) else {
                        break;
                    };

                    let mock_def = &mock_match.mock;
                    let captures = mock_match.captures;

                    if let Some(ferrimock::types::StreamingResponse::DynamicStream(stream_fn)) =
                        &mock_def.streaming
                    {
                        let mut context = RequestContext::from_request(
                            method.as_str(),
                            &path,
                            query.as_deref(),
                            &header_map,
                            body_bytes,
                        );
                        context.captures = captures;
                        context.vars = mock_def.vars.clone();
                        let outcome = stream_fn(context).await.map_err(|e| {
                            Error::from_reason(format!("DynamicStream handler failed: {e}"))
                        })?;
                        let dynamic = match outcome {
                            ferrimock::types::DynamicStreamOutcome::Buffered(d) => d,
                            ferrimock::types::DynamicStreamOutcome::Sse {
                                status,
                                headers,
                                rx,
                            } => collect_sse_outcome_to_dynamic(status, headers, rx).await?,
                        };
                        candidates.push(Candidate::Declarative(Box::new(build_matched_response(
                            &mock_def.id,
                            mock_def.response.status,
                            &mock_def.response.headers,
                            dynamic,
                        ))));
                        break;
                    }

                    if matches!(&mock_def.response.body, BodySource::ForeignHandler(_)) {
                        let mut context = RequestContext::from_request_for_handler(
                            method.as_str(),
                            &path,
                            query.as_deref(),
                            &header_map,
                            body_bytes,
                        );
                        context.captures = captures;
                        exclude.push(mock_def.id.to_string());
                        candidates.push(Candidate::Handler(Box::new(HandlerCandidate {
                            mock_id: mock_def.id.to_string(),
                            status: mock_def.response.status,
                            def_headers: mock_def.response.headers.clone(),
                            context,
                            kind: handler_kind_for(mock_def),
                            once: mock_def.once,
                        })));
                        continue;
                    }

                    // Declarative — generate on tokio and end the chain.
                    let dynamic = mock_def
                        .response
                        .generate_dynamic(
                            method.as_str(),
                            &path,
                            query.as_deref(),
                            &header_map,
                            body_bytes,
                            captures,
                            mock_def.vars.as_ref(),
                        )
                        .await
                        .map_err(|e| {
                            Error::from_reason(format!("Response generation failed: {e}"))
                        })?;

                    candidates.push(Candidate::Declarative(Box::new(build_matched_response(
                        &mock_def.id,
                        mock_def.response.status,
                        &mock_def.response.headers,
                        dynamic,
                    ))));
                    break;
                }

                if candidates.is_empty() {
                    return Ok(MatchPhaseResult::NoMatch);
                }

                Ok(MatchPhaseResult::Chain {
                    candidates,
                    request_id,
                })
            },
            // === Phase 2: Deferred resolver on JS thread ===
            move |env, result| -> Result<MaybePromise> {
                match result {
                    MatchPhaseResult::NoMatch => MaybePromise::resolved(env, None),
                    MatchPhaseResult::Chain {
                        candidates,
                        request_id,
                    } => run_chain(
                        env,
                        candidates,
                        0,
                        &handler_refs,
                        &resolver_matcher,
                        request_id.as_deref(),
                    ),
                }
            },
        )
    }
}

/// Walk the fall-through chain on the JS thread.
///
/// The loop lives here rather than in the JS interceptor because every hop
/// back to JS costs a full `matchRequest` round trip — NAPI marshalling plus a
/// tokio spawn — while the matching it repeats costs under 100ns. Keeping the
/// walk on this side turns a chain of any depth into one crossing.
///
/// Recurses through `then` for async handlers: a returned promise flattens per
/// the JS spec, so the caller still sees a single promise regardless of how
/// many candidates were tried or which of them were async.
fn run_chain(
    env: &Env,
    mut candidates: Vec<Candidate>,
    start: usize,
    handler_refs: &Arc<RwLock<HashMap<String, Arc<HandlerFnRef>>>>,
    matcher: &MockMatcher,
    request_id: Option<&str>,
) -> Result<MaybePromise> {
    let mut index = start;

    while index < candidates.len() {
        let candidate = std::mem::replace(&mut candidates[index], Candidate::Consumed);

        let handler = match candidate {
            Candidate::Declarative(resp) => return MaybePromise::resolved(env, Some(*resp)),
            Candidate::Consumed => {
                return Err(Error::from_reason("fall-through candidate visited twice"));
            }
            Candidate::Handler(handler) => *handler,
        };
        let HandlerCandidate {
            mock_id,
            status: default_status,
            def_headers,
            context,
            kind,
            once,
        } = handler;

        let raw_result = {
            let refs = handler_refs.read();
            let fn_ref = refs.get(&mock_id).ok_or_else(|| {
                Error::from_reason(format!("No FunctionRef for handler: {mock_id}"))
            })?;
            // Direct napi_call_function via FunctionRef — ~1us vs ~22us TSFN
            let func = fn_ref.borrow_back(env)?;
            let req = ResolverArg::new(kind, context, request_id.map(ToString::to_string));
            let raw: Unknown = func.call(req)?;
            raw
        };

        let mut is_promise = false;
        #[allow(unsafe_code)]
        unsafe {
            napi::sys::napi_is_promise(env.raw(), raw_result.raw(), &mut is_promise);
        }

        if is_promise {
            // Async handler: the rest of the chain has to continue inside the
            // continuation, since the fall-through verdict is not known yet.
            #[allow(unsafe_code)]
            let promise_raw: PromiseRaw<'_, Option<HandlerResponse>> =
                unsafe { FromNapiValue::from_napi_value(env.raw(), raw_result.raw())? };

            let handler_refs = Arc::clone(handler_refs);
            let matcher = matcher.clone();
            let request_id = request_id.map(ToString::to_string);
            let next = index + 1;

            let chained = promise_raw.then(move |ctx| match ctx.value {
                Some(js_resp) => Ok(MaybePromise::resolved(
                    &ctx.env,
                    Some(build_matched_response(
                        &mock_id,
                        default_status,
                        &def_headers,
                        js_resp.into(),
                    )),
                )?),
                None => {
                    // MSW does not count a handler as used when it falls
                    // through, so a consumed `once` is given back.
                    if once {
                        matcher.reenable_mock(&mock_id);
                    }
                    if next < candidates.len() {
                        run_chain(
                            &ctx.env,
                            candidates,
                            next,
                            &handler_refs,
                            &matcher,
                            request_id.as_deref(),
                        )
                    } else {
                        MaybePromise::resolved(&ctx.env, None)
                    }
                }
            })?;

            return Ok(MaybePromise(chained.value().value));
        }

        // Sync handler — extract directly, no Promise overhead.
        #[allow(unsafe_code)]
        let resp: Option<HandlerResponse> =
            unsafe { FromNapiValue::from_napi_value(env.raw(), raw_result.raw())? };

        match resp {
            Some(js_resp) => {
                return MaybePromise::resolved(
                    env,
                    Some(build_matched_response(
                        &mock_id,
                        default_status,
                        &def_headers,
                        js_resp.into(),
                    )),
                );
            }
            None => {
                if once {
                    matcher.reenable_mock(&mock_id);
                }
                index += 1;
            }
        }
    }

    // Every candidate fell through: unhandled, exactly as if nothing matched.
    MaybePromise::resolved(env, None)
}

/// Handler info returned by `listHandlers()`.
#[napi(object)]
pub struct HandlerInfo {
    pub id: String,
    pub methods: Vec<String>,
    pub enabled: bool,
    /// `"websocket"` for WebSocket mocks (MSW's handler tag), absent otherwise.
    pub kind: Option<String>,
    /// The predicate as the user wrote it (`/users/:id`, a full URL, a
    /// RegExp display form, or a single exact URL for declarative mocks).
    pub pattern: Option<String>,
    /// MSW's `info.header` display ("GET /users/:id",
    /// "query GetUser (origin: *)").
    pub header: Option<String>,
    /// Requests this handler has served since the last reset.
    pub match_count: u32,
}

/// One mock's match count.
#[napi(object)]
pub struct MockMatchCount {
    pub mock_id: String,
    pub count: u32,
}

/// One WebSocket mock matched by `matchWsConnections`.
#[napi(object)]
pub struct WsConnectionMatch {
    pub mock_id: String,
    pub params: HashMap<String, Either<String, Vec<String>>>,
}

/// Result of matching a request against the mock registry.
///
/// `body` is raw bytes (`Uint8Array`) so binary responses (images, protobuf,
/// gzip) round-trip losslessly. Build a `Response` directly from it; decode with
/// `TextDecoder` when a string is needed.
#[napi(object)]
pub struct MatchedResponse {
    pub status: u32,
    /// Custom status text from the handler (Node interceptor applies it).
    pub status_text: Option<String>,
    pub headers: HashMap<String, String>,
    pub body: Uint8Array,
    pub mock_id: String,
    /// Set when a handler returned null/undefined: re-match with this
    /// mock's ID excluded (MSW fall-through).
    /// Legacy wire field. The native resolver now walks the whole fall-through
    /// chain itself, so a caller never sees a fall-through marker and this is
    /// always absent.
    pub fallthrough: Option<bool>,
    /// Live SSE stream handle ID for `StreamingResponse::DynamicStream` SSE outcomes.
    /// Consume chunks with `server.readSseChunk(sseStreamId)` and close on cancel with
    /// `server.closeSseStream(sseStreamId)`.
    pub sse_stream_id: Option<String>,
}

/// Expectation object for `verifyExpectation(id, expectation)`.
/// Specify exactly one of `exactly`, `atLeast`, `atMost`, or `never: true`.
#[napi(object)]
pub struct JsVerifyExpectation {
    pub exactly: Option<u32>,
    pub at_least: Option<u32>,
    pub at_most: Option<u32>,
    pub never: Option<bool>,
}

/// One recorded call to a mock returned by `getCalls(id)`.
#[napi(object)]
pub struct JsMockCall {
    pub timestamp: String,
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub headers: HashMap<String, String>,
    pub body_hash: Option<String>,
}

/// Host scope of enabled mocks returned by `interceptScope()`.
#[napi(object)]
pub struct JsInterceptScope {
    /// One of `"empty"`, `"all"`, or `"hosts"`.
    pub mode: String,
    /// Host patterns when `mode === "hosts"`, empty otherwise.
    pub hosts: Vec<String>,
}

/// Action returned by `matchRequestAction()` for browser/proxy adapters
/// (e.g. `@ferrimock/playwright`) that can execute upstream fetches and
/// apply response patches.
#[napi(object)]
pub struct JsMatchedAction {
    /// `"full"`, `"network_error"`, or `"patch_upstream"`.
    pub kind: String,
    /// Matched mock ID.
    pub mock_id: String,
    // -- Fields for kind == "full" --
    pub status: Option<u32>,
    pub status_text: Option<String>,
    pub headers: Option<HashMap<String, String>>,
    pub body: Option<Uint8Array>,
    // -- Fields for kind == "patch_upstream" --
    pub pre_delay_ms: Option<u32>,
    pub post_delay_ms: Option<u32>,
    pub status_override: Option<u32>,
    pub forward_to: Option<String>,
    pub rewrite_path: Option<String>,
    pub timeout_ms: Option<u32>,
    pub patched_request_headers: Option<HashMap<String, String>>,
    pub patched_request_query: Option<String>,
    pub patched_request_body: Option<Uint8Array>,
    pub patch_handle_id: Option<String>,
}

impl JsMatchedAction {
    fn full(resp: MatchedResponse) -> Self {
        Self {
            kind: "full".to_string(),
            mock_id: resp.mock_id,
            status: Some(resp.status),
            status_text: resp.status_text,
            headers: Some(resp.headers),
            body: Some(resp.body),
            pre_delay_ms: None,
            post_delay_ms: None,
            status_override: None,
            forward_to: None,
            rewrite_path: None,
            timeout_ms: None,
            patched_request_headers: None,
            patched_request_query: None,
            patched_request_body: None,
            patch_handle_id: None,
        }
    }

    fn network_error(mock_id: &str) -> Self {
        Self {
            kind: "network_error".to_string(),
            mock_id: mock_id.to_string(),
            status: None,
            status_text: None,
            headers: None,
            body: None,
            pre_delay_ms: None,
            post_delay_ms: None,
            status_override: None,
            forward_to: None,
            rewrite_path: None,
            timeout_ms: None,
            patched_request_headers: None,
            patched_request_query: None,
            patched_request_body: None,
            patch_handle_id: None,
        }
    }
}

/// Pending response patch plan stored on `FerrimockServer` between
/// `matchRequestAction()` and `applyUpstreamPatch()`.
struct PendingResponsePatch {
    plan: ferrimock::engine::PatchPlan,
    request_context: RequestContext,
    created_at: std::time::Instant,
}

/// TTL for abandoned pending patch handles (5 minutes).
const PENDING_PATCH_TTL: std::time::Duration = std::time::Duration::from_secs(300);

// -- Internal types --

/// Wrapper around a raw napi_value that may be either a direct value or a Promise.
/// `ToNapiValue` passes through the raw pointer, so if it's a Promise,
/// `napi_resolve_deferred` auto-flattens per the JS spec.
struct MaybePromise(napi::sys::napi_value);

// SAFETY: MaybePromise holds a raw napi_value that stays valid within the
// resolver callback scope (same JS thread, same GC epoch).
#[allow(unsafe_code)]
unsafe impl Send for MaybePromise {}

impl ToNapiValue for MaybePromise {
    #[allow(unsafe_code)]
    unsafe fn to_napi_value(_env: napi::sys::napi_env, val: Self) -> Result<napi::sys::napi_value> {
        Ok(val.0)
    }
}

impl MaybePromise {
    /// Create from a sync value by converting to napi_value.
    fn resolved(env: &Env, value: Option<MatchedResponse>) -> Result<Self> {
        #[allow(unsafe_code)]
        let raw = unsafe { ToNapiValue::to_napi_value(env.raw(), value)? };
        Ok(MaybePromise(raw))
    }

    /// Create from a sync `JsMatchedAction` value by converting to napi_value.
    fn resolved_action(env: &Env, value: Option<JsMatchedAction>) -> Result<Self> {
        #[allow(unsafe_code)]
        let raw = unsafe { ToNapiValue::to_napi_value(env.raw(), value)? };
        Ok(MaybePromise(raw))
    }
}

/// Phase 1 result, sent from tokio to the JS-thread resolver.
// Short-lived stack value moved once per request into the resolver; boxing the
// large variant would add a hot-path allocation for no real benefit.
#[allow(clippy::large_enum_variant)]
enum MatchPhaseResult {
    NoMatch,
    /// Every candidate for this request, in match order. Handlers may fall
    /// through to the next; a declarative response cannot, so it is always
    /// last when present.
    Chain {
        candidates: Vec<Candidate>,
        request_id: Option<String>,
    },
}

/// A handler candidate's payload, boxed so the chain vector stays small.
struct HandlerCandidate {
    mock_id: String,
    status: http::StatusCode,
    def_headers: FxHashMap<String, String>,
    context: RequestContext,
    kind: HandlerKind,
    once: bool,
}

/// One link in the fall-through chain. Both payloads are boxed: the common
/// chain is a single element, and the vector is moved into an async
/// continuation on every hop.
enum Candidate {
    Handler(Box<HandlerCandidate>),
    Declarative(Box<MatchedResponse>),
    /// Left behind when a candidate is taken out of the chain, so a bug that
    /// revisits one is reported instead of silently re-running a handler.
    Consumed,
}

/// Fast HTTP method parser avoiding `FromStr` for the 7 standard methods.
#[inline]
fn parse_http_method_fast(method: &str) -> Result<http::Method> {
    match method {
        "GET" => Ok(http::Method::GET),
        "POST" => Ok(http::Method::POST),
        "PUT" => Ok(http::Method::PUT),
        "DELETE" => Ok(http::Method::DELETE),
        "PATCH" => Ok(http::Method::PATCH),
        "HEAD" => Ok(http::Method::HEAD),
        "OPTIONS" => Ok(http::Method::OPTIONS),
        _ => method
            .parse()
            .map_err(|e| Error::from_reason(format!("Invalid method: {e}"))),
    }
}

/// Shared empty `HeaderMap` so requests without headers allocate nothing.
#[inline]
fn empty_header_map() -> &'static http::HeaderMap {
    static EMPTY: OnceLock<http::HeaderMap> = OnceLock::new();
    EMPTY.get_or_init(http::HeaderMap::new)
}

fn build_header_map(headers: &HashMap<String, String>) -> http::HeaderMap {
    let mut map = http::HeaderMap::with_capacity(headers.len());
    for (name, value) in headers {
        if let (Ok(n), Ok(v)) = (
            http::header::HeaderName::try_from(name.as_str()),
            http::header::HeaderValue::try_from(value.as_str()),
        ) {
            map.insert(n, v);
        }
    }
    map
}

/// Continue matching after an async JS handler fell through (`undefined`/`null`).
#[allow(clippy::too_many_arguments)]
fn continue_async_fallthrough(
    env: &Env,
    registry: &Arc<MockRegistry>,
    matcher: &MockMatcher,
    handler_refs: &Arc<RwLock<HashMap<String, Arc<HandlerFnRef>>>>,
    sse_streams: &SseStreamMap,
    sse_stream_counter: &Arc<std::sync::atomic::AtomicU64>,
    http_method: http::Method,
    path: String,
    query: Option<String>,
    header_map: http::HeaderMap,
    body: Option<Vec<u8>>,
    request_id: Option<String>,
    host: Option<String>,
    mut exclude: Vec<String>,
) -> Result<MaybePromise> {
    loop {
        let mut req = MockRequest::new(
            &http_method,
            &path,
            query.as_deref(),
            &header_map,
            body.as_deref(),
        );
        if let Some(ref h) = host {
            req = req.with_host(h.as_str());
        }

        let Some(mock_match) = matcher.find_match_request(&req, &exclude) else {
            return MaybePromise::resolved(env, None);
        };

        let mock_def = &mock_match.mock;
        let captures = mock_match.captures;

        if let Some(ferrimock::types::StreamingResponse::DynamicStream(stream_fn)) =
            &mock_def.streaming
        {
            let mut context = RequestContext::from_request(
                http_method.as_str(),
                &path,
                query.as_deref(),
                &header_map,
                body.as_deref(),
            );
            context.captures = captures;
            context.vars = mock_def.vars.clone();

            let stream_fn = Arc::clone(stream_fn);
            let mock_id = mock_def.id.to_string();
            let default_status = mock_def.response.status;
            let def_headers = mock_def.response.headers.clone();
            let sse_streams_cb = Arc::clone(sse_streams);
            let sse_counter_cb = Arc::clone(sse_stream_counter);
            let promise = env.spawn_future_with_callback(
                async move {
                    stream_fn(context).await.map_err(|e| {
                        Error::from_reason(format!("DynamicStream handler failed: {e}"))
                    })
                },
                move |_env, outcome| -> Result<Option<MatchedResponse>> {
                    Ok(Some(finish_dynamic_stream_outcome(
                        &sse_streams_cb,
                        &sse_counter_cb,
                        &mock_id,
                        default_status,
                        &def_headers,
                        outcome,
                    )))
                },
            )?;
            return Ok(MaybePromise(promise.raw()));
        }

        if matches!(&mock_def.response.body, BodySource::ForeignHandler(_)) {
            let mut context = RequestContext::from_request_for_handler(
                http_method.as_str(),
                &path,
                query.as_deref(),
                &header_map,
                body.as_deref(),
            );
            context.captures = captures;
            let mock_id = mock_def.id.to_string();
            let default_status = mock_def.response.status;
            let def_headers = mock_def.response.headers.clone();
            let kind = handler_kind_for(mock_def);
            let once = mock_def.once;

            let mcp_session_headers = if kind == HandlerKind::Mcp {
                match crate::mcp_ns::validate_mcp_request_session(registry, mock_def, &context) {
                    Ok(hdrs) => hdrs,
                    Err(err_dynamic) => {
                        let matched = build_matched_response(
                            &mock_id,
                            default_status,
                            &def_headers,
                            err_dynamic,
                        );
                        return MaybePromise::resolved(env, Some(matched));
                    }
                }
            } else {
                HashMap::new()
            };

            let ai_protocol = mock_def
                .request
                .ai_matcher
                .as_ref()
                .and_then(|m| m.protocol);
            let ai_ctx = (kind == HandlerKind::Ai).then(|| {
                let mut c = RequestContext::from_request(
                    http_method.as_str(),
                    &path,
                    query.as_deref(),
                    &header_map,
                    body.as_deref(),
                );
                c.captures = context.captures.clone();
                c
            });

            let raw_result = {
                let refs = handler_refs.read();
                let fn_ref = refs.get(&mock_id).ok_or_else(|| {
                    Error::from_reason(format!("No FunctionRef for handler: {mock_id}"))
                })?;
                let func = fn_ref.borrow_back(env)?;
                let arg = ResolverArg::new(kind, context, request_id.clone());
                let raw: Unknown = func.call(arg)?;
                raw
            };

            let mut is_promise = false;
            #[allow(unsafe_code)]
            unsafe {
                napi::sys::napi_is_promise(env.raw(), raw_result.raw(), &mut is_promise);
            }

            if is_promise {
                #[allow(unsafe_code)]
                let promise_raw: PromiseRaw<'_, Option<HandlerResponse>> =
                    unsafe { FromNapiValue::from_napi_value(env.raw(), raw_result.raw())? };

                let next_registry = Arc::clone(registry);
                let next_matcher = matcher.clone();
                let next_refs = Arc::clone(handler_refs);
                let next_sse_streams = Arc::clone(sse_streams);
                let next_sse_counter = Arc::clone(sse_stream_counter);
                exclude.push(mock_id.clone());
                let chained = promise_raw.then(move |ctx| match ctx.value {
                    Some(js_resp) => {
                        let dynamic: DynamicResponse = js_resp.into();
                        if let Some(ai_req_ctx) = ai_ctx
                            && crate::ai_ns::is_ai_marker_response(&dynamic)
                        {
                            let p = ctx.env.spawn_future_with_callback(
                                async move {
                                    crate::ai_ns::lower_ai_marker_response(
                                        ai_protocol,
                                        dynamic,
                                        ai_req_ctx,
                                    )
                                    .await
                                },
                                move |_env, outcome| -> Result<Option<MatchedResponse>> {
                                    Ok(Some(finish_dynamic_stream_outcome(
                                        &next_sse_streams,
                                        &next_sse_counter,
                                        &mock_id,
                                        default_status,
                                        &def_headers,
                                        outcome,
                                    )))
                                },
                            )?;
                            return Ok(MaybePromise(p.raw()));
                        }
                        let mut matched = build_matched_response(
                            &mock_id,
                            default_status,
                            &def_headers,
                            dynamic,
                        );
                        merge_extra_headers(&mut matched, &mcp_session_headers);
                        MaybePromise::resolved(&ctx.env, Some(matched))
                    }
                    None => {
                        if once {
                            next_matcher.reenable_mock(&mock_id);
                        }
                        continue_async_fallthrough(
                            &ctx.env,
                            &next_registry,
                            &next_matcher,
                            &next_refs,
                            &next_sse_streams,
                            &next_sse_counter,
                            http_method,
                            path,
                            query,
                            header_map,
                            body,
                            request_id,
                            host,
                            exclude,
                        )
                    }
                })?;
                return Ok(MaybePromise(chained.value().value));
            }

            #[allow(unsafe_code)]
            let resp: Option<HandlerResponse> =
                unsafe { FromNapiValue::from_napi_value(env.raw(), raw_result.raw())? };

            match resp {
                Some(js_resp) => {
                    let dynamic: DynamicResponse = js_resp.into();
                    if let Some(ai_req_ctx) = ai_ctx
                        && crate::ai_ns::is_ai_marker_response(&dynamic)
                    {
                        let sse_streams_cb = Arc::clone(sse_streams);
                        let sse_counter_cb = Arc::clone(sse_stream_counter);
                        let p = env.spawn_future_with_callback(
                            async move {
                                crate::ai_ns::lower_ai_marker_response(
                                    ai_protocol,
                                    dynamic,
                                    ai_req_ctx,
                                )
                                .await
                            },
                            move |_env, outcome| -> Result<Option<MatchedResponse>> {
                                Ok(Some(finish_dynamic_stream_outcome(
                                    &sse_streams_cb,
                                    &sse_counter_cb,
                                    &mock_id,
                                    default_status,
                                    &def_headers,
                                    outcome,
                                )))
                            },
                        )?;
                        return Ok(MaybePromise(p.raw()));
                    }
                    let mut matched = build_matched_response(
                        &mock_id,
                        default_status,
                        &def_headers,
                        dynamic,
                    );
                    merge_extra_headers(&mut matched, &mcp_session_headers);
                    return MaybePromise::resolved(env, Some(matched));
                }
                None => {
                    if once {
                        matcher.reenable_mock(&mock_id);
                    }
                    exclude.push(mock_id);
                    continue;
                }
            }
        }

        if mock_def.response.can_generate_sync() {
            let dynamic = mock_def
                .response
                .generate_dynamic_sync(
                    http_method.as_str(),
                    &path,
                    query.as_deref(),
                    &header_map,
                    body.as_deref(),
                    captures,
                    mock_def.vars.as_ref(),
                )
                .map_err(|e| Error::from_reason(format!("Response generation failed: {e}")))?;
            let matched = build_matched_response(
                &mock_def.id,
                mock_def.response.status,
                &mock_def.response.headers,
                dynamic,
            );
            return MaybePromise::resolved(env, Some(matched));
        }

        let mock_arc = Arc::clone(mock_def);
        let method_str = http_method.as_str().to_string();
        let promise = env.spawn_future_with_callback(
            async move {
                let dynamic = mock_arc
                    .response
                    .generate_dynamic(
                        &method_str,
                        &path,
                        query.as_deref(),
                        &header_map,
                        body.as_deref(),
                        captures,
                        mock_arc.vars.as_ref(),
                    )
                    .await
                    .map_err(|e| Error::from_reason(format!("Response generation failed: {e}")))?;
                Ok((mock_arc, dynamic))
            },
            move |_env, (mock_arc, dynamic)| -> Result<Option<MatchedResponse>> {
                Ok(Some(build_matched_response(
                    &mock_arc.id,
                    mock_arc.response.status,
                    &mock_arc.response.headers,
                    dynamic,
                )))
            },
        )?;
        return Ok(MaybePromise(promise.raw()));
    }
}

/// Build a MatchedResponse from a DynamicResponse + mock metadata.
fn build_matched_response(
    mock_id: &str,
    default_status: http::StatusCode,
    def_headers: &FxHashMap<String, String>,
    dynamic: DynamicResponse,
) -> MatchedResponse {
    let status = dynamic.status.unwrap_or(default_status).as_u16();
    let mut headers: HashMap<String, String> = def_headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if let Some(dyn_headers) = dynamic.headers {
        headers.extend(dyn_headers);
    }
    let body = if dynamic.body.is_empty() {
        Uint8Array::new(Vec::new())
    } else {
        Uint8Array::with_data_copied(dynamic.body.as_ref())
    };
    MatchedResponse {
        status: u32::from(status),
        status_text: dynamic.status_text,
        headers,
        body,
        mock_id: mock_id.to_string(),
        fallthrough: None,
        sse_stream_id: None,
    }
}

fn handler_kind_for(mock_def: &ferrimock::types::MockDefinition) -> HandlerKind {
    if mock_def.request.mcp_matcher.is_some() {
        HandlerKind::Mcp
    } else if mock_def.request.ai_matcher.is_some() {
        HandlerKind::Ai
    } else if mock_def.request.graphql_matcher.is_some() {
        HandlerKind::GraphQL
    } else {
        HandlerKind::Http
    }
}

fn merge_extra_headers(resp: &mut MatchedResponse, extra: &HashMap<String, String>) {
    for (k, v) in extra {
        if !resp.headers.keys().any(|ek| ek.eq_ignore_ascii_case(k)) {
            resp.headers.insert(k.clone(), v.clone());
        }
    }
}

fn register_sse_stream_response(
    sse_streams: &SseStreamMap,
    sse_stream_counter: &std::sync::atomic::AtomicU64,
    mock_id: &str,
    status: http::StatusCode,
    def_headers: &FxHashMap<String, String>,
    sse_headers: FxHashMap<String, String>,
    rx: tokio::sync::mpsc::UnboundedReceiver<ferrimock::types::SseSinkMsg>,
) -> MatchedResponse {
    let seq = sse_stream_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let stream_id = format!("sse:{seq:x}");
    sse_streams
        .lock()
        .insert(stream_id.clone(), Arc::new(tokio::sync::Mutex::new(rx)));

    let mut headers: HashMap<String, String> = def_headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (k, v) in sse_headers {
        headers.insert(k, v);
    }
    if !headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("content-type"))
    {
        headers.insert(
            "content-type".to_string(),
            "text/event-stream; charset=utf-8".to_string(),
        );
    }
    if !headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("cache-control"))
    {
        headers.insert("cache-control".to_string(), "no-cache".to_string());
    }

    MatchedResponse {
        status: u32::from(status.as_u16()),
        status_text: None,
        headers,
        body: Uint8Array::new(Vec::new()),
        mock_id: mock_id.to_string(),
        fallthrough: None,
        sse_stream_id: Some(stream_id),
    }
}

async fn collect_sse_outcome_to_dynamic(
    status: http::StatusCode,
    mut sse_headers: FxHashMap<String, String>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<ferrimock::types::SseSinkMsg>,
) -> Result<DynamicResponse> {
    let mut wire = String::new();
    while let Some(msg) = rx.recv().await {
        match msg {
            ferrimock::types::SseSinkMsg::Message(m) => {
                wire.push_str(&ferrimock::handler::format_sse_wire(&m));
            }
            ferrimock::types::SseSinkMsg::Close => break,
            ferrimock::types::SseSinkMsg::Error => {
                return Err(Error::from_reason("SSE stream aborted by server"));
            }
        }
    }
    if !sse_headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("content-type"))
    {
        sse_headers.insert(
            "content-type".to_string(),
            "text/event-stream; charset=utf-8".to_string(),
        );
    }
    Ok(DynamicResponse {
        status: Some(status),
        headers: Some(sse_headers),
        body: bytes::Bytes::from(wire),
        ..DynamicResponse::default()
    })
}

fn finish_dynamic_stream_outcome(
    sse_streams: &SseStreamMap,
    sse_stream_counter: &std::sync::atomic::AtomicU64,
    mock_id: &str,
    default_status: http::StatusCode,
    def_headers: &FxHashMap<String, String>,
    outcome: ferrimock::types::DynamicStreamOutcome,
) -> MatchedResponse {
    match outcome {
        ferrimock::types::DynamicStreamOutcome::Buffered(dynamic) => {
            build_matched_response(mock_id, default_status, def_headers, dynamic)
        }
        ferrimock::types::DynamicStreamOutcome::Sse {
            status,
            headers,
            rx,
        } => register_sse_stream_response(
            sse_streams,
            sse_stream_counter,
            mock_id,
            status,
            def_headers,
            headers,
            rx,
        ),
    }
}

/// Convert a `DynamicResponse` into an optional `JsMatchedAction`.
/// Returns `None` for passthrough markers, `network_error` for network error markers,
/// and `full` otherwise.
fn dynamic_to_matched_action(
    mock_id: &str,
    default_status: http::StatusCode,
    def_headers: &FxHashMap<String, String>,
    dynamic: DynamicResponse,
) -> Option<JsMatchedAction> {
    if dynamic.is_passthrough() {
        return None;
    }
    if dynamic.is_network_error() {
        return Some(JsMatchedAction::network_error(mock_id));
    }
    let matched = build_matched_response(mock_id, default_status, def_headers, dynamic);
    if matched
        .headers
        .get("x-ferrimock-passthrough")
        .is_some_and(|v| v == "1")
    {
        return None;
    }
    if matched
        .headers
        .get("x-ferrimock-network-error")
        .is_some_and(|v| v == "1")
    {
        return Some(JsMatchedAction::network_error(mock_id));
    }
    Some(JsMatchedAction::full(matched))
}

#[allow(clippy::too_many_arguments)]
fn build_patch_upstream_action(
    pending_patches: &Mutex<FxHashMap<String, PendingResponsePatch>>,
    patch_counter: &std::sync::atomic::AtomicU64,
    mock_def: &ferrimock::types::MockDefinition,
    captures: FxHashMap<String, String>,
    http_method: &http::Method,
    path: &str,
    query: Option<&str>,
    header_map: &http::HeaderMap,
    body_bytes: Option<&[u8]>,
) -> Result<JsMatchedAction> {
    let response_patches = match &mock_def.response.mode {
        ferrimock::types::ResponseMode::Patch { operations } => operations.clone(),
        _ => Vec::new(),
    };

    let (request_patches, pre_delay, upstream_options, raw_rewrite_path) =
        if let Some(rt) = &mock_def.request_transforms {
            (
                rt.patches.clone(),
                rt.pre_delay,
                rt.upstream_options.clone(),
                rt.rewrite_path.clone(),
            )
        } else {
            (
                Vec::new(),
                None,
                ferrimock::types::UpstreamOptions::default(),
                None,
            )
        };
    let post_delay = mock_def.response.delay;

    let mut request_context = RequestContext::from_request(
        http_method.as_str(),
        path,
        query,
        header_map,
        body_bytes,
    );
    request_context.captures = captures.clone();
    request_context.vars = mock_def.vars.clone();

    let rewrite_path = match raw_rewrite_path {
        Some(ref tpl) if tpl.contains("{{") || tpl.contains("{%") => {
            let rendered = ferrimock::template::render_template(tpl, &request_context)
                .map_err(|e| Error::from_reason(format!("Failed to render rewrite_path: {e}")))?;
            Some(rendered)
        }
        other => other,
    };

    let has_header_patch = request_patches.iter().any(|p| {
        matches!(
            p,
            ferrimock::types::RequestPatch::HeaderAdd { .. }
                | ferrimock::types::RequestPatch::HeaderRemove { .. }
        )
    });
    let has_query_patch = request_patches.iter().any(|p| {
        matches!(
            p,
            ferrimock::types::RequestPatch::QueryAdd { .. }
                | ferrimock::types::RequestPatch::QueryRemove { .. }
        )
    });
    let has_body_patch = request_patches.iter().any(|p| {
        matches!(
            p,
            ferrimock::types::RequestPatch::JsonPath { .. }
                | ferrimock::types::RequestPatch::JsonPatch(_)
                | ferrimock::types::RequestPatch::RegexReplace { .. }
        )
    });

    let (patched_request_headers, patched_request_query, patched_request_body) =
        if request_patches.is_empty() {
            (None, None, None)
        } else {
            let patcher = ferrimock::engine::RequestPatcher::new(request_patches.clone());
            let orig_body = body_bytes.map(bytes::Bytes::copy_from_slice);
            let (new_headers, new_body, new_query) = patcher
                .apply(header_map.clone(), orig_body, query)
                .map_err(|e| Error::from_reason(format!("Request patch failed: {e}")))?;

            let out_headers = if has_header_patch || has_body_patch {
                let mut hdr_map = HashMap::with_capacity(new_headers.len());
                for (k, v) in &new_headers {
                    if let Ok(val) = v.to_str() {
                        hdr_map.insert(k.as_str().to_string(), val.to_string());
                    }
                }
                Some(hdr_map)
            } else {
                None
            };
            let out_query = if has_query_patch {
                Some(new_query.unwrap_or_default())
            } else {
                None
            };
            let out_body = if has_body_patch {
                new_body.map(|b| {
                    if b.is_empty() {
                        Uint8Array::new(Vec::new())
                    } else {
                        Uint8Array::with_data_copied(b.as_ref())
                    }
                })
            } else {
                None
            };
            (out_headers, out_query, out_body)
        };

    let plan = ferrimock::engine::PatchPlan {
        response_patches,
        request_patches,
        pre_delay,
        post_delay,
        status_override: None,
        upstream_options: upstream_options.clone(),
        rewrite_path: rewrite_path.clone(),
        mock_id: mock_def.id.clone(),
        captures,
        vars: mock_def.vars.clone(),
    };

    let handle_num = patch_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let patch_handle_id = format!("patch:{handle_num:x}");

    {
        let mut map = pending_patches.lock();
        if map.len() > 256 {
            let now = std::time::Instant::now();
            map.retain(|_, entry| now.duration_since(entry.created_at) < PENDING_PATCH_TTL);
        }
        map.insert(
            patch_handle_id.clone(),
            PendingResponsePatch {
                plan,
                request_context,
                created_at: std::time::Instant::now(),
            },
        );
    }

    let duration_ms = |d: Option<std::time::Duration>| -> Option<u32> {
        d.map(|dur| u32::try_from(dur.as_millis()).unwrap_or(u32::MAX))
    };

    Ok(JsMatchedAction {
        kind: "patch_upstream".to_string(),
        mock_id: mock_def.id.to_string(),
        status: None,
        status_text: None,
        headers: None,
        body: None,
        pre_delay_ms: duration_ms(pre_delay),
        post_delay_ms: duration_ms(post_delay),
        status_override: None,
        forward_to: upstream_options.forward_to,
        rewrite_path,
        timeout_ms: duration_ms(upstream_options.timeout),
        patched_request_headers,
        patched_request_query,
        patched_request_body,
        patch_handle_id: Some(patch_handle_id),
    })
}

/// Continue `match_request_action` after an async JS handler fell through.
#[allow(clippy::too_many_arguments)]
fn continue_async_action_fallthrough(
    env: &Env,
    registry: &Arc<MockRegistry>,
    matcher: &MockMatcher,
    handler_refs: &Arc<RwLock<HashMap<String, Arc<HandlerFnRef>>>>,
    pending_patches: &Arc<Mutex<FxHashMap<String, PendingResponsePatch>>>,
    patch_counter: &Arc<std::sync::atomic::AtomicU64>,
    http_method: http::Method,
    path: String,
    query: Option<String>,
    header_map: http::HeaderMap,
    body: Option<Vec<u8>>,
    request_id: Option<String>,
    host: Option<String>,
    mut exclude: Vec<String>,
) -> Result<MaybePromise> {
    loop {
        let mut req = MockRequest::new(
            &http_method,
            &path,
            query.as_deref(),
            &header_map,
            body.as_deref(),
        );
        if let Some(ref h) = host {
            req = req.with_host(h.as_str());
        }

        let Some(mock_match) = matcher.find_match_request(&req, &exclude) else {
            return MaybePromise::resolved_action(env, None);
        };

        let mock_def = &mock_match.mock;
        let captures = mock_match.captures;

        let has_request_transforms = mock_def.request_transforms.is_some();
        let has_response_patches = matches!(
            &mock_def.response.mode,
            ferrimock::types::ResponseMode::Patch { .. }
        );
        if has_request_transforms || has_response_patches {
            let action = build_patch_upstream_action(
                pending_patches,
                patch_counter,
                mock_def,
                captures,
                &http_method,
                &path,
                query.as_deref(),
                &header_map,
                body.as_deref(),
            )?;
            return MaybePromise::resolved_action(env, Some(action));
        }

        if let Some(ferrimock::types::StreamingResponse::DynamicStream(stream_fn)) =
            &mock_def.streaming
        {
            let mut context = RequestContext::from_request(
                http_method.as_str(),
                &path,
                query.as_deref(),
                &header_map,
                body.as_deref(),
            );
            context.captures = captures;
            context.vars = mock_def.vars.clone();
            let stream_fn = Arc::clone(stream_fn);
            let mock_id = mock_def.id.to_string();
            let default_status = mock_def.response.status;
            let def_headers = mock_def.response.headers.clone();
            let promise = env.spawn_future_with_callback(
                async move {
                    let outcome = stream_fn(context).await.map_err(|e| {
                        Error::from_reason(format!("DynamicStream handler failed: {e}"))
                    })?;
                    match outcome {
                        ferrimock::types::DynamicStreamOutcome::Buffered(d) => Ok(d),
                        ferrimock::types::DynamicStreamOutcome::Sse {
                            status,
                            headers,
                            rx,
                        } => collect_sse_outcome_to_dynamic(status, headers, rx).await,
                    }
                },
                move |_env, dynamic| -> Result<Option<JsMatchedAction>> {
                    Ok(dynamic_to_matched_action(
                        &mock_id,
                        default_status,
                        &def_headers,
                        dynamic,
                    ))
                },
            )?;
            return Ok(MaybePromise(promise.raw()));
        }

        if matches!(&mock_def.response.body, BodySource::ForeignHandler(_)) {
            let mut context = RequestContext::from_request_for_handler(
                http_method.as_str(),
                &path,
                query.as_deref(),
                &header_map,
                body.as_deref(),
            );
            context.captures = captures;
            let mock_id = mock_def.id.to_string();
            let default_status = mock_def.response.status;
            let def_headers = mock_def.response.headers.clone();
            let kind = handler_kind_for(mock_def);
            let once = mock_def.once;

            let mcp_session_headers = if kind == HandlerKind::Mcp {
                match crate::mcp_ns::validate_mcp_request_session(registry, mock_def, &context) {
                    Ok(hdrs) => hdrs,
                    Err(err_dynamic) => {
                        let action = dynamic_to_matched_action(
                            &mock_id,
                            default_status,
                            &def_headers,
                            err_dynamic,
                        );
                        return MaybePromise::resolved_action(env, action);
                    }
                }
            } else {
                HashMap::new()
            };

            let ai_protocol = mock_def
                .request
                .ai_matcher
                .as_ref()
                .and_then(|m| m.protocol);
            let ai_ctx = (kind == HandlerKind::Ai).then(|| {
                let mut c = RequestContext::from_request(
                    http_method.as_str(),
                    &path,
                    query.as_deref(),
                    &header_map,
                    body.as_deref(),
                );
                c.captures = context.captures.clone();
                c
            });

            let raw_result = {
                let refs = handler_refs.read();
                let fn_ref = refs.get(&mock_id).ok_or_else(|| {
                    Error::from_reason(format!("No FunctionRef for handler: {mock_id}"))
                })?;
                let func = fn_ref.borrow_back(env)?;
                let arg = ResolverArg::new(kind, context, request_id.clone());
                let raw: Unknown = func.call(arg)?;
                raw
            };

            let mut is_promise = false;
            #[allow(unsafe_code)]
            unsafe {
                napi::sys::napi_is_promise(env.raw(), raw_result.raw(), &mut is_promise);
            }

            if is_promise {
                #[allow(unsafe_code)]
                let promise_raw: PromiseRaw<'_, Option<HandlerResponse>> =
                    unsafe { FromNapiValue::from_napi_value(env.raw(), raw_result.raw())? };

                let next_registry = Arc::clone(registry);
                let next_matcher = matcher.clone();
                let next_refs = Arc::clone(handler_refs);
                let next_patches = Arc::clone(pending_patches);
                let next_counter = Arc::clone(patch_counter);
                exclude.push(mock_id.clone());
                let chained = promise_raw.then(move |ctx| match ctx.value {
                    Some(js_resp) => {
                        let mut dynamic: DynamicResponse = js_resp.into();
                        if let Some(ai_req_ctx) = ai_ctx
                            && crate::ai_ns::is_ai_marker_response(&dynamic)
                        {
                            let p = ctx.env.spawn_future_with_callback(
                                async move {
                                    let outcome = crate::ai_ns::lower_ai_marker_response(
                                        ai_protocol,
                                        dynamic,
                                        ai_req_ctx,
                                    )
                                    .await?;
                                    match outcome {
                                        ferrimock::types::DynamicStreamOutcome::Buffered(d) => {
                                            Ok(d)
                                        }
                                        ferrimock::types::DynamicStreamOutcome::Sse {
                                            status,
                                            headers,
                                            rx,
                                        } => {
                                            collect_sse_outcome_to_dynamic(status, headers, rx)
                                                .await
                                        }
                                    }
                                },
                                move |_env, dynamic| -> Result<Option<JsMatchedAction>> {
                                    Ok(dynamic_to_matched_action(
                                        &mock_id,
                                        default_status,
                                        &def_headers,
                                        dynamic,
                                    ))
                                },
                            )?;
                            return Ok(MaybePromise(p.raw()));
                        }
                        if !mcp_session_headers.is_empty() {
                            let hdrs = dynamic.headers.get_or_insert_with(Default::default);
                            for (k, v) in &mcp_session_headers {
                                if !hdrs.keys().any(|ek| ek.eq_ignore_ascii_case(k)) {
                                    hdrs.insert(k.clone(), v.clone());
                                }
                            }
                        }
                        let action = dynamic_to_matched_action(
                            &mock_id,
                            default_status,
                            &def_headers,
                            dynamic,
                        );
                        MaybePromise::resolved_action(&ctx.env, action)
                    }
                    None => {
                        if once {
                            next_matcher.reenable_mock(&mock_id);
                        }
                        continue_async_action_fallthrough(
                            &ctx.env,
                            &next_registry,
                            &next_matcher,
                            &next_refs,
                            &next_patches,
                            &next_counter,
                            http_method,
                            path,
                            query,
                            header_map,
                            body,
                            request_id,
                            host,
                            exclude,
                        )
                    }
                })?;
                return Ok(MaybePromise(chained.value().value));
            }

            #[allow(unsafe_code)]
            let resp: Option<HandlerResponse> =
                unsafe { FromNapiValue::from_napi_value(env.raw(), raw_result.raw())? };

            match resp {
                Some(js_resp) => {
                    let mut dynamic: DynamicResponse = js_resp.into();
                    if let Some(ai_req_ctx) = ai_ctx
                        && crate::ai_ns::is_ai_marker_response(&dynamic)
                    {
                        let p = env.spawn_future_with_callback(
                            async move {
                                let outcome = crate::ai_ns::lower_ai_marker_response(
                                    ai_protocol,
                                    dynamic,
                                    ai_req_ctx,
                                )
                                .await?;
                                match outcome {
                                    ferrimock::types::DynamicStreamOutcome::Buffered(d) => Ok(d),
                                    ferrimock::types::DynamicStreamOutcome::Sse {
                                        status,
                                        headers,
                                        rx,
                                    } => collect_sse_outcome_to_dynamic(status, headers, rx).await,
                                }
                            },
                            move |_env, dynamic| -> Result<Option<JsMatchedAction>> {
                                Ok(dynamic_to_matched_action(
                                    &mock_id,
                                    default_status,
                                    &def_headers,
                                    dynamic,
                                ))
                            },
                        )?;
                        return Ok(MaybePromise(p.raw()));
                    }
                    if !mcp_session_headers.is_empty() {
                        let hdrs = dynamic.headers.get_or_insert_with(Default::default);
                        for (k, v) in &mcp_session_headers {
                            if !hdrs.keys().any(|ek| ek.eq_ignore_ascii_case(k)) {
                                hdrs.insert(k.clone(), v.clone());
                            }
                        }
                    }
                    let action = dynamic_to_matched_action(
                        &mock_id,
                        default_status,
                        &def_headers,
                        dynamic,
                    );
                    return MaybePromise::resolved_action(env, action);
                }
                None => {
                    if once {
                        matcher.reenable_mock(&mock_id);
                    }
                    exclude.push(mock_id);
                    continue;
                }
            }
        }

        if mock_def.response.can_generate_sync() {
            let dynamic = mock_def
                .response
                .generate_dynamic_sync(
                    http_method.as_str(),
                    &path,
                    query.as_deref(),
                    &header_map,
                    body.as_deref(),
                    captures,
                    mock_def.vars.as_ref(),
                )
                .map_err(|e| Error::from_reason(format!("Response generation failed: {e}")))?;
            let action = dynamic_to_matched_action(
                &mock_def.id,
                mock_def.response.status,
                &mock_def.response.headers,
                dynamic,
            );
            return MaybePromise::resolved_action(env, action);
        }

        let mock_arc = Arc::clone(mock_def);
        let method_str = http_method.as_str().to_string();
        let promise = env.spawn_future_with_callback(
            async move {
                let dynamic = mock_arc
                    .response
                    .generate_dynamic(
                        &method_str,
                        &path,
                        query.as_deref(),
                        &header_map,
                        body.as_deref(),
                        captures,
                        mock_arc.vars.as_ref(),
                    )
                    .await
                    .map_err(|e| Error::from_reason(format!("Response generation failed: {e}")))?;
                Ok((mock_arc, dynamic))
            },
            move |_env, (mock_arc, dynamic)| -> Result<Option<JsMatchedAction>> {
                Ok(dynamic_to_matched_action(
                    &mock_arc.id,
                    mock_arc.response.status,
                    &mock_arc.response.headers,
                    dynamic,
                ))
            },
        )?;
        return Ok(MaybePromise(promise.raw()));
    }
}

fn serialize_attempt(attempt: &ferrimock::engine::MatchAttempt) -> serde_json::Value {
    let outcomes: Vec<serde_json::Value> = attempt
        .outcomes
        .iter()
        .map(|o| {
            serde_json::json!({
                "criterion": o.criterion.to_string(),
                "passed": o.passed,
                "expected": o.expected,
                "actual": o.actual,
            })
        })
        .collect();
    let captures: serde_json::Map<String, serde_json::Value> = attempt
        .captures
        .iter()
        .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
        .collect();
    serde_json::json!({
        "mockId": attempt.mock_id,
        "priority": attempt.priority,
        "enabled": attempt.enabled,
        "matched": attempt.matched(),
        "outcomes": outcomes,
        "captures": captures,
        "sharedPathSegments": attempt.shared_path_segments,
    })
}

fn serialize_match_report(report: &ferrimock::engine::MatchReport) -> serde_json::Value {
    let matched_mock_id = report.matched().map(|a| a.mock_id.clone());
    let attempts: Vec<serde_json::Value> = report.attempts.iter().map(serialize_attempt).collect();
    let near_misses: Vec<serde_json::Value> = report
        .near_misses(5)
        .into_iter()
        .map(serialize_attempt)
        .collect();
    serde_json::json!({
        "request": report.request,
        "summary": report.summary(),
        "matchedMockId": matched_mock_id,
        "attempts": attempts,
        "nearMisses": near_misses,
    })
}

fn collect_host_patterns(matcher: &ferrimock::types::HostMatcher, out: &mut Vec<String>) {
    match matcher {
        ferrimock::types::HostMatcher::Exact(h) => out.push(h.to_string()),
        ferrimock::types::HostMatcher::ExactOrigin { scheme, authority } => {
            if let Some(s) = scheme {
                out.push(format!("{s}://{authority}"));
            } else {
                out.push(authority.to_string());
            }
        }
        ferrimock::types::HostMatcher::AnyOf(list) => {
            for item in list {
                collect_host_patterns(item, out);
            }
        }
        ferrimock::types::HostMatcher::Wildcard { suffix } => out.push(format!("*{suffix}")),
        ferrimock::types::HostMatcher::Regex(re) => out.push(format!("~/{}/", re.as_str())),
    }
}

/// Options for loading HAR files (`.har`, `.har.gz`, `.har.zip`) via
/// `loadMockFile()` or `loadMocks()`.
#[napi(object)]
#[derive(Default)]
pub struct JsHarLoadOptions {
    /// Exclude OPTIONS preflight requests (default: true).
    pub exclude_preflight: Option<bool>,
    /// Exclude redirect responses (3xx) (default: true).
    pub exclude_redirects: Option<bool>,
    /// Strip browser-specific headers (default: true).
    pub strip_browser_headers: Option<bool>,
    /// Convert absolute URLs to relative paths (default: true).
    /// Superseded when `urlMatching` / `urlMatchingMode` is set.
    pub normalize_urls: Option<bool>,
    /// Explicit multi-origin URL matching strategy: `"pathOnly"`, `"hostScoped"`, or `"fullOrigin"`.
    pub url_matching: Option<String>,
    /// Alias for `urlMatching`: `"pathOnly"`, `"hostScoped"`, or `"fullOrigin"`.
    pub url_matching_mode: Option<String>,
    /// Restrict loaded entries to matching hostnames (exact host or subdomain match).
    pub domain_filter: Option<Vec<String>>,
    /// Alias for `domainFilter` (consistent with `services.convert`).
    pub allowed_domains: Option<Vec<String>>,
    /// Skip static asset entries like `.js`, `.css`, `.png` (default: true).
    pub exclude_static_assets: Option<bool>,
    /// Alias for `excludeStaticAssets` (default: true).
    pub skip_static_assets: Option<bool>,
    /// Shorthand toggle controlling `stripBrowserHeaders`, `stripSensitiveHeaders`,
    /// and `stripInfrastructureHeaders` unless overridden individually.
    pub strip_headers: Option<bool>,
    /// Remove `Authorization`, `Cookie`, `Set-Cookie` headers (default: true).
    pub strip_sensitive_headers: Option<bool>,
    /// Remove `date`, `server`, `x-envoy-*`, `alt-svc`, etc. (default: true).
    pub strip_infrastructure_headers: Option<bool>,
    /// Additional infrastructure header names or trailing-`*` prefixes to strip
    /// when `stripInfrastructureHeaders` is enabled.
    pub extra_infrastructure_headers: Option<Vec<String>>,
    /// Remove `access_token`, `api_key`, etc. from query strings (default: true).
    pub strip_sensitive_query_params: Option<bool>,
    /// Replay repeated requests with differing answers in recorded order (default: true).
    pub sequence_repeated_requests: Option<bool>,
    /// Alias for `sequenceRepeatedRequests` (default: true).
    pub sequence_duplicates: Option<bool>,
    /// Directory for extracted large response body files (default: inline all bodies).
    pub body_output_dir: Option<String>,
    /// Size threshold in bytes for body extraction (default: 102400).
    pub body_size_threshold: Option<u32>,
    /// Keep each entry's recorded latency as a response delay (default: true).
    /// Set to `false` for fast deterministic test replay.
    pub preserve_latency: Option<bool>,
}

fn parse_url_matching_mode(raw: &str) -> Result<ferrimock::config::UrlMatchingMode> {
    let trimmed = raw.trim();
    if let Ok(mode) = serde_json::from_value::<ferrimock::config::UrlMatchingMode>(
        serde_json::Value::String(trimmed.to_string()),
    ) {
        return Ok(mode);
    }
    let normalized = trimmed.replace('-', "_");
    serde_json::from_value::<ferrimock::config::UrlMatchingMode>(serde_json::Value::String(
        normalized,
    ))
    .map_err(|_| {
        Error::from_reason(format!(
            "Invalid urlMatching / urlMatchingMode '{raw}'. Expected one of: 'pathOnly', 'hostScoped', 'fullOrigin'"
        ))
    })
}

fn into_har_load_options(js: JsHarLoadOptions) -> Result<ferrimock::config::HarLoadOptions> {
    let mut opts = ferrimock::config::HarLoadOptions::default();

    if let Some(v) = js.exclude_preflight {
        opts.exclude_preflight = v;
    }
    if let Some(v) = js.exclude_redirects {
        opts.exclude_redirects = v;
    }
    if let Some(v) = js.strip_headers {
        opts.strip_browser_headers = v;
        opts.strip_sensitive_headers = v;
        opts.strip_infrastructure_headers = v;
    }
    if let Some(v) = js.strip_browser_headers {
        opts.strip_browser_headers = v;
    }
    if let Some(v) = js.strip_sensitive_headers {
        opts.strip_sensitive_headers = v;
    }
    if let Some(v) = js.strip_infrastructure_headers {
        opts.strip_infrastructure_headers = v;
    }
    if let Some(v) = js.normalize_urls {
        opts.normalize_urls = v;
    }
    if let Some(mode_raw) = js.url_matching.or(js.url_matching_mode) {
        opts.url_matching = Some(parse_url_matching_mode(&mode_raw)?);
    }
    if let Some(v) = js.exclude_static_assets.or(js.skip_static_assets) {
        opts.exclude_static_assets = v;
    }
    if let Some(v) = js.strip_sensitive_query_params {
        opts.strip_sensitive_query_params = v;
    }
    if let Some(v) = js.sequence_repeated_requests.or(js.sequence_duplicates) {
        opts.sequence_repeated_requests = v;
    }
    if let Some(dir) = js.body_output_dir {
        opts.body_output_dir = Some(PathBuf::from(dir));
    }
    if let Some(threshold) = js.body_size_threshold {
        opts.body_size_threshold = threshold as usize;
    }
    if let Some(v) = js.preserve_latency {
        opts.preserve_latency = v;
    }

    if let Some(domains) = js.domain_filter.or(js.allowed_domains) {
        let normalized: Vec<String> = domains
            .into_iter()
            .map(|d| {
                d.trim()
                    .trim_start_matches("*.")
                    .trim_start_matches('.')
                    .to_ascii_lowercase()
            })
            .filter(|d| !d.is_empty())
            .collect();
        if !normalized.is_empty() {
            let filter: Arc<dyn ferrimock::config::DomainFilter> = Arc::new(move |host: &str| {
                let lower = host.to_ascii_lowercase();
                let host_only = lower.split(':').next().unwrap_or(&lower);
                normalized.iter().any(|d| {
                    lower == *d || host_only == *d || host_only.ends_with(&format!(".{d}"))
                })
            });
            opts.domain_filter = Some(filter);
        }
    }

    if let Some(headers) = js.extra_infrastructure_headers {
        let patterns: Vec<String> = headers
            .into_iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        if !patterns.is_empty() {
            let filter: Arc<dyn ferrimock::config::HeaderFilter> = Arc::new(move |name: &str| {
                let lower = name.to_ascii_lowercase();
                patterns.iter().any(|p| {
                    if let Some(prefix) = p.strip_suffix('*') {
                        lower.starts_with(prefix)
                    } else {
                        lower == *p
                    }
                })
            });
            opts.extra_infrastructure_headers = Some(filter);
        }
    }

    Ok(opts)
}

// -- Internal server implementation --

#[derive(Clone)]
struct ServerState {
    matcher: MockMatcher,
}

/// Catch-all handler — delegates to the canonical
/// `services::serve::handle_request` so the standalone server and the
/// CLI share one mock implementation (including WS upgrades and SSE).
async fn mock_handler(
    axum::extract::State(state): axum::extract::State<Arc<ServerState>>,
    req: axum::extract::Request,
) -> axum::response::Response {
    ferrimock::services::serve::handle_request(&state.matcher, req).await
}
