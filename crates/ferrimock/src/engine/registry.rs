//! Mock registry for storing and managing mock definitions
//!
//! `Arc<Vec<Arc<MockDefinition>>>` is intentional: the sorted-mocks cache is
//! shared by refcount clone, and the elements are already `Arc`. Allow rc_buffer.
#![allow(clippy::rc_buffer)]

use super::routing::{RoutingSnapshot, exact_path_hash, method_bucket_index};
use super::scope::{ScopeInfo, ScopeManager};
use crate::core::PersistenceStore;
use crate::engine::types::LeanString;
use crate::engine::types::MockDefinition;
#[cfg(feature = "har")]
use crate::recorder::RecordedInteraction;
use arc_swap::{ArcSwap, ArcSwapOption};
use dashmap::DashMap;
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Suffixes marking an OpenAPI document written in an ordinary data format.
///
/// Duplicated from `spec::source` rather than imported, because the loader has
/// to route the file the same way whether or not the crate was built with the
/// `spec` feature — without it, the file has to reach the "spec files ignored"
/// warning instead of being parsed as a mock collection and failing.
pub(crate) const OPENAPI_SUFFIXES: [&str; 3] = [".openapi.yaml", ".openapi.yml", ".openapi.json"];

/// Suffixes marking an MCP manifest written in JSON or YAML.
///
/// Duplicated from `spec::source` so directory loading routes `.mcp.json` /
/// `.mcp.yaml` / `.mcp.yml` and official MCP Registry `server.json` files
/// consistently whether or not the `spec` feature is enabled.
pub(crate) const MCP_SUFFIXES: [&str; 3] = [".mcp.json", ".mcp.yaml", ".mcp.yml"];

/// Whether a JSON or YAML file is something else than mocks, such as a body
/// that one of them answers with.
async fn is_beside_mocks(path: &std::path::Path) -> bool {
    let Ok(text) = crate::fs::read_to_string(path).await else {
        return false;
    };
    crate::yaml::from_str::<serde_json::Value>(&text)
        .is_ok_and(|document| !crate::config::MockCollectionConfig::is_one(&document))
}

fn is_openapi_document(path: &std::path::Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|name| OPENAPI_SUFFIXES.iter().any(|suffix| name.ends_with(suffix)))
}

fn is_mcp_document(path: &std::path::Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|name| {
            name == "server.json" || MCP_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
        })
}

/// Whether the name of a file says that it describes an API.
pub(crate) fn is_api_document(path: &std::path::Path) -> bool {
    is_openapi_document(path)
        || is_mcp_document(path)
        || path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| matches!(extension, "graphql" | "gql"))
}

/// An input the registry was asked to load and could not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadIssue {
    /// File path, or the name of the declaration inside it.
    pub subject: String,
    /// File the input came from, when known.
    pub file: Option<String>,
    pub message: String,
}

/// The name of a file as a part of an id: `mocks/first day.har.gz` is `first-day`.
fn name_of_file(path: &std::path::Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let name = [".gz", ".zip"]
        .iter()
        .find_map(|packed| name.strip_suffix(packed))
        .unwrap_or(&name);
    let name = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    crate::core::as_id(name)
}

/// Options for [`MockRegistry::load_from_directory_with`].
#[derive(Debug, Clone, Copy)]
pub struct DirLoadOptions {
    /// Load `.js`/`.mjs` script mocks (requires the `scripting` feature).
    /// Disable when a JS runtime alongside this process owns those files.
    pub load_scripts: bool,
    /// Pass over keys that no mock file has, where something else reports them.
    pub skip_unknown_keys: bool,
}

impl Default for DirLoadOptions {
    fn default() -> Self {
        Self {
            load_scripts: true,
            skip_unknown_keys: false,
        }
    }
}

/// Represents a single call to a mock
#[derive(Clone, Debug, Serialize)]
pub struct MockCall {
    #[serde(serialize_with = "crate::rfc3339::serialize")]
    pub timestamp: jiff::Timestamp,
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub headers: FxHashMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_hash: Option<String>, // SHA256 of body
}

impl MockCall {
    /// Create a new mock call record
    pub fn new(
        method: String,
        path: String,
        query: Option<String>,
        headers: FxHashMap<String, String>,
        body: Option<&[u8]>,
    ) -> Self {
        let body_hash = body.map(|b| {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            hasher.update(b);
            hasher
                .finalize()
                .iter()
                .fold(String::with_capacity(64), |mut acc, b| {
                    use std::fmt::Write;
                    let _ = write!(acc, "{b:02x}");
                    acc
                })
        });

        Self {
            timestamp: jiff::Timestamp::now(),
            method,
            path,
            query,
            headers,
            body_hash,
        }
    }
}

/// The scope of what was added while a test runs.
const RUNTIME_SCOPE: &str = "ferrimock:runtime";

/// Above the priority a mock has unless it is given one.
const RUNTIME_PRIORITY: u32 = 200;

/// Where the sequence of registered mocks starts. Runtime handlers count down
/// from here, so that the newest is the first in every list.
const FIRST_REGISTERED: u64 = 1 << 32;

/// Registry for managing mock definitions and recordings
/// - mocks: `DashMap<LeanString, Arc<MockDefinition>>`
/// - routing_snapshot: wait-free `ArcSwap<RoutingSnapshot>` compiled on demand
/// - recordings: `DashMap<String, RecordedInteraction>`
/// - scopes: `ScopeManager` for test isolation
/// - enabled: `AtomicBool`
/// - call_tracking: `DashMap` for tracking mock calls (per-mock opt-in, gated by `tracked_mock_count`)
/// - persistence_store: `PersistenceStore` for cross-request state
#[derive(Clone)]
pub struct MockRegistry {
    /// Mock definitions stored by ID (Arc'd for efficient cloning)
    mocks: Arc<DashMap<LeanString, Arc<MockDefinition>>>,
    /// Registration sequence per mock id: the tiebreak among
    /// equal-priority mocks (first registered matches first).
    insertion_seq: Arc<DashMap<LeanString, u64>>,
    insertion_counter: Arc<AtomicU64>,
    /// The sequence of the newest runtime handler, which counts down.
    runtime_counter: Arc<AtomicU64>,
    /// Recorded interactions (request/response pairs)
    #[cfg(feature = "har")]
    recordings: Arc<DashMap<String, RecordedInteraction>>,
    /// Scope manager for test isolation
    scope_manager: Arc<ScopeManager>,
    /// Global enabled/disabled flag
    enabled: Arc<AtomicBool>,
    /// Call tracking per mock ID (enabled per-mock to prevent memory leaks)
    call_tracking: Arc<DashMap<LeanString, VecDeque<MockCall>>>,
    /// Fast-path count of mocks with call tracking enabled. When 0, hot-path
    /// matching skips the `call_tracking` DashMap lookup completely.
    tracked_mock_count: Arc<AtomicUsize>,
    /// Monotonic match count per mock ID. Always on: shared with
    /// [`RoutingSnapshot`] so hot-path increments are a single `Relaxed` atomic
    /// op without touching `DashMap`.
    match_counts: Arc<DashMap<LeanString, Arc<AtomicU64>>>,
    /// Wait-free remaining-uses budget per limited mock (`times`).
    /// Shared directly into [`CompiledMock`] so concurrent requests atomically
    /// claim uses via CAS without locks or double-firing.
    remaining_uses: Arc<DashMap<LeanString, Arc<AtomicU32>>>,
    /// Per-mock monotonic chaos sequence counter keyed by mock ID.
    /// Resetting via [`Self::reset_chaos`] zeroes every counter so the exact
    /// seeded chaos sequence replays bit-for-bit.
    chaos_counters: Arc<DashMap<LeanString, Arc<AtomicU64>>>,
    /// Optional runtime global chaos override (installed via `set_global_chaos`
    /// or `PUT /__ferrimock/chaos`). Overrides per-mock chaos while active.
    global_chaos: Arc<ArcSwapOption<crate::types::ChaosProfile>>,
    /// Requests that matched no mock, folded by request line. Only populated
    /// when the matcher is tracking misses.
    unmatched: Arc<DashMap<String, UnmatchedRequest>>,
    /// Every miss, including ones past the distinct-line cap.
    unmatched_total: Arc<AtomicU64>,
    /// Misses whose line was counted but not retained.
    unmatched_dropped: Arc<AtomicU64>,
    /// Distinct unmatched request lines retained before dropping new ones.
    max_unmatched: usize,
    /// Maximum calls to track per mock (prevent memory leak)
    max_tracked_calls: usize,
    /// Persistence store for stateful mock scenarios
    persistence_store: Arc<PersistenceStore>,
    /// Wait-free compiled routing snapshot (exact tables, radix routers, dynamic list,
    /// pre-compiled response headers, host scope, and capability flags).
    routing_snapshot: Arc<ArcSwap<RoutingSnapshot>>,
    /// Bumped by every mock mutation. The snapshot is current while its `epoch`
    /// equals `snapshot_epoch`.
    snapshot_epoch: Arc<AtomicU64>,
    /// Single-flight guard: ensures only one thread rebuilds the routing
    /// snapshot at a time when it goes stale under concurrent load.
    snapshot_rebuild_lock: Arc<Mutex<()>>,
    /// Global variables from MockConfig.vars, cascaded into all loaded collections
    global_vars: Arc<RwLock<Option<serde_json::Map<String, serde_json::Value>>>>,
    /// Typed, relational state: the entities a schema populates and every
    /// lane shares. Sits beside `persistence_store` on purpose — one is
    /// untyped scratch state, the other is the world a mocked API pretends
    /// to have, and neither belongs to whatever loaded it.
    world: Arc<crate::core::World>,
    /// Declared state machines scoped to this registry.
    machines: Arc<crate::core::machine::Machines>,
    /// Declarative formal invariants loaded from collections or added programmatically.
    invariants: Arc<RwLock<Vec<crate::config::InvariantConfig>>>,
    /// Inputs skipped by the loaders, which log and carry on so that one bad
    /// file does not take a dev server down.
    load_issues: Arc<RwLock<Vec<LoadIssue>>>,
    /// Live WS/SSE connections per mock id; removal paths close them so
    /// reloaded definitions never keep serving through stale handlers
    streaming_conns: Arc<crate::streaming::StreamingConnections>,
    /// Automatic Persisted Queries (APQ) cache (`sha256 -> query`) scoped to this registry
    #[cfg(feature = "graphql")]
    apq: Arc<crate::graphql::ApqStore>,
    /// Registry-scoped MCP session store (sessions, policies, dynamic capability catalogs)
    #[cfg(feature = "mcp")]
    mcp_sessions: Arc<crate::mcp::McpSessionStore>,
    /// Script engines behind `.js`/`.mjs` mock files (one per file)
    #[cfg(feature = "scripting")]
    script_host: Arc<crate::scripting::ScriptHost>,
}

/// How many distinct unmatched request lines are retained before new ones are
/// counted but not kept.
const DEFAULT_MAX_UNMATCHED: usize = 1000;

fn request_line(method: &str, path: &str, query: Option<&str>) -> String {
    match query {
        Some(q) if !q.is_empty() => format!("{method} {path}?{q}"),
        _ => format!("{method} {path}"),
    }
}

/// One mock's line in a [`CoverageReport`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MockCoverage {
    /// Mock id.
    pub mock_id: String,
    /// Requests it served since the last reset.
    pub count: u64,
    /// Match priority.
    pub priority: u32,
    /// Whether the mock is still enabled. A `once` mock that fired reads as
    /// served but disabled; one that never fired but is disabled was never
    /// eligible in the first place.
    pub enabled: bool,
    /// File the mock was loaded from, so an unused entry names what to fix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_file: Option<String>,
}

/// Which of the loaded mocks actually ran.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageReport {
    /// Mocks that served at least one request, busiest first.
    pub served: Vec<MockCoverage>,
    /// Mocks that served none, highest priority first.
    pub unused: Vec<MockCoverage>,
    /// Requests served across every listed mock.
    pub total_matches: u64,
    /// States a declared machine has and nothing reached, as
    /// `machine.state`.
    ///
    /// A mock that never ran is one question; a *branch* of a mock that never
    /// ran is another, and template branching cannot answer it because the
    /// branches are not data. Declared edges are, which is the whole reason
    /// for declaring them.
    pub unreached_states: Vec<String>,
    /// Moves a declared machine has and nothing took, as
    /// `machine.state --event->`. Waiting is spelled `<after>`.
    pub untaken_edges: Vec<String>,
}

impl CoverageReport {
    /// How many mocks are loaded.
    #[must_use]
    pub fn total_mocks(&self) -> usize {
        self.served.len() + self.unused.len()
    }

    /// Share of loaded mocks that served at least one request, 0-100. An empty
    /// registry covers nothing, so it reports 0 rather than a vacuous 100.
    #[must_use]
    pub fn percent_covered(&self) -> f64 {
        let total = self.total_mocks();
        if total == 0 {
            return 0.0;
        }
        #[allow(clippy::cast_precision_loss)]
        {
            (self.served.len() as f64) * 100.0 / (total as f64)
        }
    }
}

/// A request line that matched no mock, with how often it was seen.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnmatchedRequest {
    /// HTTP method.
    pub method: String,
    /// Request path.
    pub path: String,
    /// Query string, when the request carried one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// How many times this exact line missed.
    pub count: u64,
    /// When it first missed.
    #[serde(serialize_with = "crate::rfc3339::serialize")]
    pub first_seen: jiff::Timestamp,
    /// When it last missed.
    #[serde(serialize_with = "crate::rfc3339::serialize")]
    pub last_seen: jiff::Timestamp,
}

/// Every request the registry could not serve.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnmatchedReport {
    /// Distinct request lines, most frequent first.
    pub requests: Vec<UnmatchedRequest>,
    /// Total misses, including any not retained.
    pub total: u64,
    /// Misses whose request line was not retained because the distinct-line
    /// cap was reached. Non-zero means `requests` is an undercount.
    pub dropped: u64,
}

/// How many times a mock was expected to serve a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expected {
    /// Served exactly this many times.
    Exactly(u64),
    /// Served at least this many times.
    AtLeast(u64),
    /// Served at most this many times.
    AtMost(u64),
    /// Never served.
    Never,
}

impl Expected {
    /// Whether an actual count satisfies this expectation.
    #[must_use]
    pub const fn satisfied_by(self, actual: u64) -> bool {
        match self {
            Self::Exactly(n) => actual == n,
            Self::AtLeast(n) => actual >= n,
            Self::AtMost(n) => actual <= n,
            Self::Never => actual == 0,
        }
    }
}

impl std::fmt::Display for Expected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exactly(n) => write!(f, "exactly {n}"),
            Self::AtLeast(n) => write!(f, "at least {n}"),
            Self::AtMost(n) => write!(f, "at most {n}"),
            Self::Never => f.write_str("never"),
        }
    }
}

/// A failed [`MockRegistry::verify`].
#[derive(Debug, Clone)]
pub struct VerifyError {
    /// The mock being asserted on.
    pub mock_id: String,
    /// What the caller expected.
    pub expected: Expected,
    /// What actually happened.
    pub actual: u64,
    /// Whether a mock with this id is registered at all. A typo in the id
    /// otherwise reads as "expected 1, got 0".
    pub known_mock: bool,
}

impl std::fmt::Display for VerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "mock \"{}\" expected to serve {} request(s), served {}",
            self.mock_id, self.expected, self.actual
        )?;
        if !self.known_mock {
            f.write_str(" (no mock is registered with that id)")?;
        }
        Ok(())
    }
}

impl std::error::Error for VerifyError {}

impl MockRegistry {
    /// Create a new empty mock registry backed by the process-global
    /// [`World`](crate::core::World), [`Machines`](crate::core::machine::Machines),
    /// and [`PersistenceStore`] handles.
    pub fn new() -> Self {
        Self::with_runtime(
            crate::core::global_world(),
            crate::template::get_global_machines(),
            crate::template::get_global_persistence_store(),
        )
    }

    /// Create a fully isolated mock registry with its own private
    /// [`World`](crate::core::World), [`Machines`](crate::core::machine::Machines),
    /// and [`PersistenceStore`].
    ///
    /// Templates rendered through this registry's [`MockMatcher`](super::MockMatcher)
    /// or server bind these handles via [`crate::template::ScopedTemplateRuntime`]
    /// and never collide with other registries or process-global singletons.
    pub fn isolated() -> Self {
        Self::with_runtime(
            Arc::new(crate::core::World::new()),
            Arc::new(crate::core::machine::Machines::new([])),
            Arc::new(PersistenceStore::new()),
        )
    }

    /// A registry over a world of the caller's choosing, with isolated
    /// [`Machines`](crate::core::machine::Machines) and [`PersistenceStore`].
    ///
    /// Publishes `world` to the process-global handle if none has been
    /// installed yet so standalone template calls also see it; template renders
    /// initiated through this registry always bind `world` directly via
    /// [`crate::template::ScopedTemplateRuntime`].
    pub fn with_world(world: Arc<crate::core::World>) -> Self {
        if crate::core::set_global_world(Arc::clone(&world)).is_err()
            && !Arc::ptr_eq(&crate::core::global_world(), &world)
        {
            tracing::debug!(
                "a world is already installed process-wide; standalone `entity_*` calls will read that one while registry renders use this registry's world"
            );
        }
        Self::with_runtime(
            world,
            Arc::new(crate::core::machine::Machines::new([])),
            Arc::new(PersistenceStore::new()),
        )
    }

    /// Create a registry over explicit [`World`](crate::core::World),
    /// [`Machines`](crate::core::machine::Machines), and [`PersistenceStore`] handles.
    pub fn with_runtime(
        world: Arc<crate::core::World>,
        machines: Arc<crate::core::machine::Machines>,
        persistence_store: Arc<PersistenceStore>,
    ) -> Self {
        #[cfg(feature = "scripting")]
        let script_host =
            crate::scripting::ScriptHost::with_runtime(crate::template::TemplateRuntime {
                world: Arc::clone(&world),
                machines: Arc::clone(&machines),
                persistence_store: Arc::clone(&persistence_store),
            });
        Self {
            mocks: Arc::new(DashMap::new()),
            insertion_seq: Arc::new(DashMap::new()),
            insertion_counter: Arc::new(AtomicU64::new(FIRST_REGISTERED)),
            runtime_counter: Arc::new(AtomicU64::new(FIRST_REGISTERED)),
            #[cfg(feature = "har")]
            recordings: Arc::new(DashMap::new()),
            scope_manager: Arc::new(ScopeManager::new()),
            enabled: Arc::new(AtomicBool::new(true)),
            call_tracking: Arc::new(DashMap::new()),
            tracked_mock_count: Arc::new(AtomicUsize::new(0)),
            match_counts: Arc::new(DashMap::new()),
            remaining_uses: Arc::new(DashMap::new()),
            chaos_counters: Arc::new(DashMap::new()),
            global_chaos: Arc::new(ArcSwapOption::empty()),
            unmatched: Arc::new(DashMap::new()),
            unmatched_total: Arc::new(AtomicU64::new(0)),
            unmatched_dropped: Arc::new(AtomicU64::new(0)),
            max_unmatched: DEFAULT_MAX_UNMATCHED,
            max_tracked_calls: 100, // Default: track up to 100 calls per mock
            persistence_store,
            routing_snapshot: Arc::new(ArcSwap::from_pointee(RoutingSnapshot::unbuilt())),
            snapshot_epoch: Arc::new(AtomicU64::new(1)),
            snapshot_rebuild_lock: Arc::new(Mutex::new(())),
            global_vars: Arc::new(RwLock::new(None)),
            world,
            machines,
            invariants: Arc::new(RwLock::new(Vec::new())),
            load_issues: Arc::new(RwLock::new(Vec::new())),
            streaming_conns: Arc::new(crate::streaming::StreamingConnections::default()),
            #[cfg(feature = "graphql")]
            apq: Arc::new(crate::graphql::ApqStore::new()),
            #[cfg(feature = "mcp")]
            mcp_sessions: Arc::new(crate::mcp::McpSessionStore::new()),
            #[cfg(feature = "scripting")]
            script_host: Arc::new(script_host),
        }
    }

    /// Bundle of this registry's stateful runtime handles for binding around
    /// template evaluation via [`crate::template::ScopedTemplateRuntime`].
    #[must_use]
    pub fn template_runtime(&self) -> crate::template::TemplateRuntime {
        crate::template::TemplateRuntime {
            world: Arc::clone(&self.world),
            machines: Arc::clone(&self.machines),
            persistence_store: Arc::clone(&self.persistence_store),
        }
    }

    /// The declared state machines owned by this registry.
    pub fn machines(&self) -> &Arc<crate::core::machine::Machines> {
        &self.machines
    }

    /// Register declarative formal invariants on this registry.
    ///
    /// Replaces any existing invariant with the same `id` so hot-reloads remain
    /// idempotent.
    pub fn add_invariants(
        &self,
        invariants: impl IntoIterator<Item = crate::config::InvariantConfig>,
    ) {
        let mut stored = self.invariants.write();
        for inv in invariants {
            if let Some(existing) = stored.iter_mut().find(|held| held.id == inv.id) {
                *existing = inv;
            } else {
                stored.push(inv);
            }
        }
    }

    /// Return all declarative formal invariants registered on this registry.
    #[must_use]
    pub fn invariants(&self) -> Vec<crate::config::InvariantConfig> {
        self.invariants.read().clone()
    }

    /// The persistence store owned by this registry.
    pub fn persistence_store(&self) -> &Arc<PersistenceStore> {
        &self.persistence_store
    }

    /// Live streaming-connection tracker shared with the serve layer.
    pub fn streaming_connections(&self) -> Arc<crate::streaming::StreamingConnections> {
        Arc::clone(&self.streaming_conns)
    }

    /// Automatic Persisted Queries (APQ) store scoped to this registry.
    #[cfg(feature = "graphql")]
    #[must_use]
    pub fn apq_store(&self) -> &Arc<crate::graphql::ApqStore> {
        &self.apq
    }

    /// Registry-scoped MCP session store shared across `serve: mcp` and `match.mcp` mocks.
    #[cfg(feature = "mcp")]
    #[must_use]
    pub fn mcp_sessions(&self) -> &Arc<crate::mcp::McpSessionStore> {
        &self.mcp_sessions
    }

    /// The host owning the engines behind `.js`/`.mjs` mock files.
    /// Use it to tune [`crate::scripting::ScriptEngineConfig`] before loading.
    #[cfg(feature = "scripting")]
    pub fn script_host(&self) -> &Arc<crate::scripting::ScriptHost> {
        &self.script_host
    }

    /// Set global variables that will be cascaded into all loaded mock collections.
    /// These are the lowest-priority vars, shadowed by collection-level and mock-level vars.
    pub fn set_global_vars(&self, vars: Option<serde_json::Map<String, serde_json::Value>>) {
        *self.global_vars.write() = vars;
    }

    /// Get the current global variables
    pub fn global_vars(&self) -> Option<serde_json::Map<String, serde_json::Value>> {
        self.global_vars.read().clone()
    }

    /// Create a registry with the given mocks
    pub fn with_mocks(mocks: Vec<MockDefinition>) -> Self {
        let registry = Self::new();
        for mock in mocks {
            registry.add_mock(mock);
        }
        registry
    }

    /// Load mock collections from a directory
    ///
    /// Scans the given directory for mock definition files and loads all mock definitions.
    /// Also scans for scenario files in the scenarios subdirectory.
    /// Returns the number of mocks loaded.
    pub async fn load_from_directory(
        &self,
        dir_path: impl AsRef<std::path::Path>,
    ) -> crate::Result<usize> {
        self.load_from_directory_with(dir_path, DirLoadOptions::default())
            .await
    }

    /// [`Self::load_from_directory`] with explicit options.
    ///
    /// `load_scripts: false` silently leaves `.js`/`.mjs` files to another
    /// runtime — the NAPI addon uses it because Node loads script mocks
    /// itself (V8), so the embedded engine must not double-load them.
    // Takes `AsRef<Path>` rather than `&str` so a caller holding a real path —
    // the NAPI addon does — never has to round-trip it through UTF-8.
    pub async fn load_from_directory_with(
        &self,
        dir_path: impl AsRef<std::path::Path>,
        options: DirLoadOptions,
    ) -> crate::Result<usize> {
        let path = dir_path.as_ref();

        if !path.exists() {
            return Ok(0); // Directory doesn't exist, no mocks to load
        }

        if !path.is_dir() {
            return Err(crate::mp_err!("{} is not a directory", path.display()));
        }

        self.load_issues.write().clear();

        // Read directory entries
        let entries = crate::fs::list(path)
            .await
            .map_err(|e| crate::mp_err!("Failed to read directory {}: {e}", path.display()))?;

        // Collect all mock collection files (JSON, YAML), HAR files, and scripts
        let mut collection_files = Vec::new();
        let mut har_files = Vec::new();
        let mut script_files = Vec::new();
        let mut spec_files = Vec::new();
        for entry_path in entries {
            if crate::config::is_records_path(&entry_path) {
                // Read by the collection that names it.
            } else if crate::config::is_har_path(&entry_path) {
                har_files.push(entry_path);
            } else if let Some(ext) = entry_path.extension().and_then(|s| s.to_str()) {
                if is_openapi_document(&entry_path) || is_mcp_document(&entry_path) {
                    spec_files.push(entry_path);
                } else if matches!(ext, "json" | "yaml" | "yml") {
                    collection_files.push(entry_path);
                } else if matches!(ext, "js" | "mjs" | "ts" | "mts") {
                    script_files.push(entry_path);
                } else if matches!(ext, "graphql" | "gql") {
                    spec_files.push(entry_path);
                }
            }
        }

        if !options.load_scripts {
            script_files.clear();
        }

        #[cfg(not(feature = "spec"))]
        if !spec_files.is_empty() {
            tracing::warn!(
                ignored = spec_files.len(),
                directory = %path.display(),
                "spec files ignored; build with the `spec` feature to serve .graphql \
                 schemas and .openapi.yaml documents"
            );
            spec_files.clear();
        }

        #[cfg(not(feature = "scripting"))]
        if !script_files.is_empty() {
            tracing::warn!(
                ignored = script_files.len(),
                directory = %path.display(),
                "script mock files ignored; build with the `scripting` feature to load .js/.mjs mocks"
            );
            for file in &script_files {
                self.record_load_issue(
                    file.display(),
                    Some(file),
                    &"built without the `scripting` feature",
                );
            }
            script_files.clear();
        }

        // Parse every collection before registering any of them: a `serve:`
        // mock resolves against the world, and the world is not complete until
        // every collection's `world:` block and every schema has been read.
        let parsed_collections =
            futures_util::future::join_all(collection_files.iter().map(async |file| {
                use crate::config::MockCollectionConfig;
                if options.skip_unknown_keys {
                    MockCollectionConfig::from_file_telling(file, &mut Vec::new()).await
                } else {
                    MockCollectionConfig::from_file(file).await
                }
            }))
            .await;

        let mut collections = Vec::with_capacity(parsed_collections.len());
        for (i, result) in parsed_collections.into_iter().enumerate() {
            let Some(file) = collection_files.get(i) else {
                continue;
            };
            match result {
                Ok(collection) if collection.enabled => {
                    collections.push((file.clone(), collection));
                }
                Ok(_) => {}
                Err(_) if is_beside_mocks(file).await => {
                    tracing::debug!(file = %file.display(), "no mock file");
                }
                Err(e) => {
                    tracing::warn!(file = %file.display(), error = %e, "failed to parse mock collection");
                    self.record_load_issue(file.display(), Some(file), &e);
                }
            }
        }

        // World phase: settings and schemas, from collections first so a
        // `world.counts` is in force before anything seeds, then the schemas
        // dropped bare in the directory.
        // Forgotten once, then redeclared from every collection: a machine
        // deleted from a file has to stop existing, and a machine in the file
        // beside it must not be collateral.
        self.machines.forget_declarations();
        self.invariants.write().clear();
        for (file, collection) in &collections {
            self.apply_collection_machines(collection);
            if !collection.invariants.is_empty() {
                self.add_invariants(collection.invariants.clone());
            }
            if let Err(e) = self.apply_collection_world(collection, file).await {
                tracing::warn!(file = %file.display(), error = %e, "failed to build the world");
                self.record_load_issue(file.display(), Some(file), &e);
            }
        }

        #[cfg(feature = "spec")]
        for file in &spec_files {
            match self.load_schema_file(file).await {
                Ok(entities) => {
                    tracing::debug!(file = %file.display(), entities, "loaded a schema");
                }
                Err(e) => {
                    tracing::warn!(file = %file.display(), error = %e, "failed to load schema");
                    self.record_load_issue(file.display(), Some(file), &e);
                }
            }
        }

        #[cfg_attr(not(feature = "spec"), allow(unused_variables))]
        let any_serve = collections
            .iter()
            .any(|(_, collection)| collection.mocks.iter().any(|mock| mock.serve.is_some()));

        // Register phase: `serve:` can now resolve.
        let collection_results = futures_util::future::join_all(collections.into_iter().map(
            |(file, collection)| async move {
                let mocks = self.collection_mocks(collection, &file).await;
                (file, mocks)
            },
        ))
        .await;

        // Load all HAR files in parallel
        let har_tasks: Vec<_> = har_files.iter().map(|path| self.har_mocks(path)).collect();

        let har_results = futures_util::future::join_all(har_tasks).await;

        // Sum up loaded counts and log errors for collection files
        let mut loaded_count = 0;
        for (file, result) in collection_results {
            match result {
                Ok(mocks) => {
                    loaded_count += self.add_file_mocks(mocks, &file);
                }
                Err(e) => {
                    tracing::warn!(file = %file.display(), error = %e, "failed to load mock collection");
                    self.record_load_issue(file.display(), Some(&file), &e);
                }
            }
        }

        // Sum up loaded counts and log errors for HAR files
        for (file, result) in har_files.iter().zip(har_results) {
            match result {
                Ok(mocks) => {
                    loaded_count += self.add_file_mocks(mocks, file);
                }
                Err(e) => {
                    tracing::warn!(file = %file.display(), error = %e, "failed to load HAR file");
                    self.record_load_issue(file.display(), Some(file), &e);
                }
            }
        }

        // A schema that nobody serves is almost always a mistake — most often
        // a `serve:` that was never written — so say so rather than starting
        // a server that answers nothing.
        #[cfg(feature = "spec")]
        if !self.world.is_empty() && !any_serve {
            tracing::warn!(
                entities = self.world.entities().len(),
                "the world has entities but no mock serves them; add a mock with \
                 `serve: graphql` and a `match.url` saying where the API answers"
            );
        }

        // Load script files in parallel (each gets its own engine)
        #[cfg(feature = "scripting")]
        {
            let script_tasks: Vec<_> = script_files
                .iter()
                .map(|file| self.load_script_file(file, Some(path)))
                .collect();
            for (i, result) in futures_util::future::join_all(script_tasks)
                .await
                .into_iter()
                .enumerate()
            {
                match result {
                    Ok(count) => {
                        loaded_count += count;
                    }
                    Err(e) => {
                        if let Some(file) = script_files.get(i) {
                            tracing::warn!(file = %file.display(), error = %e, "failed to load script mocks");
                            self.record_load_issue(file.display(), Some(file), &e);
                        }
                    }
                }
            }
        }

        Ok(loaded_count)
    }

    /// Load a single `.js`/`.mjs` mock script file. `root` bounds what
    /// the script may import (defaults to the file's parent directory).
    #[cfg(feature = "scripting")]
    pub async fn load_script_file(
        &self,
        path: &std::path::Path,
        root: Option<&std::path::Path>,
    ) -> crate::Result<usize> {
        let definitions = self.script_host.load_file(path, root).await?;
        Ok(self.add_file_mocks(definitions, path))
    }

    /// Inputs the loaders skipped since the last directory load began.
    #[must_use]
    pub fn load_issues(&self) -> Vec<LoadIssue> {
        self.load_issues.read().clone()
    }

    fn record_load_issue(
        &self,
        subject: impl std::fmt::Display,
        file: Option<&std::path::Path>,
        error: &impl std::fmt::Display,
    ) {
        self.load_issues.write().push(LoadIssue {
            subject: subject.to_string(),
            file: file.map(|f| f.display().to_string()),
            message: error.to_string(),
        });
    }

    /// The entity world this registry serves.
    ///
    /// Shared with templates, scripts and the HTTP API: a write through any
    /// one of them is visible to the others, and to every spec-derived route.
    pub fn world(&self) -> &Arc<crate::core::World> {
        &self.world
    }

    /// Read a schema file into the world.
    ///
    /// Registers no mocks. A schema declares *entities*; where they are served
    /// is a mock's business, because a schema file has nowhere to write down
    /// that it lives behind `https://api.example.com` rather than on localhost.
    #[cfg(feature = "spec")]
    pub async fn load_schema_file(&self, path: &std::path::Path) -> crate::Result<usize> {
        let loaded = crate::spec::load_schema_file(path, &self.world, false).await?;
        self.report_schema_load(path, &loaded);
        Ok(loaded.entities)
    }

    /// Say what reading a schema cost, rather than letting it pass silently.
    ///
    /// A document with three unreadable `$ref`s is still worth serving, and a
    /// schema an item path could not key is still worth knowing about — but
    /// neither is worth discovering from a wrong answer later.
    #[cfg(feature = "spec")]
    fn report_schema_load(&self, path: &std::path::Path, loaded: &crate::spec::source::SchemaLoad) {
        for defect in &loaded.repaired {
            tracing::warn!(file = %path.display(), defect = %defect, "repaired a malformed schema");
        }
        for defect in &loaded.defects {
            tracing::warn!(file = %path.display(), defect = %defect, "could not read part of the document");
            self.record_load_issue(path.display(), Some(path), defect);
        }
        for skipped in &loaded.skipped {
            tracing::warn!(file = %path.display(), skipped = %skipped, "a path addresses something the world cannot hold");
        }
        for conflict in &loaded.conflicts {
            tracing::warn!(
                file = %path.display(),
                conflict = %conflict,
                "a write could not be carried onto the rebuilt world"
            );
        }
    }

    /// Load a single mock file: a collection, or a script with handlers.
    ///
    /// Runs the collection's `world:` block first, because a `serve:` mock in
    /// the same file resolves against the world that block populates. Loading
    /// one collection in isolation therefore rebuilds the world's store; the
    /// directory loader batches the phase across every file instead.
    pub async fn load_collection_file(&self, path: &std::path::Path) -> crate::Result<usize> {
        use crate::config::MockCollectionConfig;

        #[cfg(feature = "scripting")]
        if crate::config::is_script_path(path) {
            return Box::pin(self.load_script_file(path, None)).await;
        }
        #[cfg(not(feature = "scripting"))]
        if crate::config::is_script_path(path) {
            crate::config::ensure_supported(path)?;
        }

        let collection = MockCollectionConfig::from_file(path)
            .await
            .map_err(|e| crate::mp_err!("Failed to parse {}: {}", path.display(), e))?;

        self.load_collection(collection, path).await
    }

    /// Load an already-parsed [`MockCollectionConfig`](crate::config::MockCollectionConfig) associated with `path`.
    ///
    /// Avoids double-parsing when a caller needs to inspect the unlowered
    /// collection configuration before registering it into this registry.
    pub async fn load_collection(
        &self,
        collection: crate::config::MockCollectionConfig,
        path: &std::path::Path,
    ) -> crate::Result<usize> {
        // Only load if collection is enabled
        if !collection.enabled {
            return Ok(0);
        }

        self.apply_collection_machines(&collection);
        if !collection.invariants.is_empty() {
            self.add_invariants(collection.invariants.clone());
        }
        self.apply_collection_world(&collection, path).await?;
        self.register_collection(collection, path).await
    }

    /// Install the machines a collection declares, for templates to read.
    ///
    /// Beside the world rather than inside it: a machine is not an entity's
    /// idea, and a collection with no `world:` block at all can still declare
    /// one and drive routes with it.
    fn apply_collection_machines(&self, collection: &crate::config::MockCollectionConfig) {
        let Some(declared) = &collection.machines else {
            return;
        };
        for (name, declared) in declared {
            match crate::config::machine_of(declared) {
                Ok(built) => self.machines.declare(name.as_str(), built),
                Err(e) => {
                    tracing::warn!(machine = %name, error = %e, "machine not declared");
                    self.record_load_issue(format_args!("machine {name}"), None, &e);
                }
            }
        }
    }

    /// Populate the world from a collection's `world:` block.
    ///
    /// Settings first, then schemas: both rebuild the store, and applying the
    /// counts before seeding avoids building a census twice.
    #[cfg(feature = "spec")]
    async fn apply_collection_world(
        &self,
        collection: &crate::config::MockCollectionConfig,
        path: &std::path::Path,
    ) -> crate::Result<()> {
        let Some(config) = &collection.world else {
            return Ok(());
        };

        let config_dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
        let records = match &config.records {
            Some(records) => records.read(config_dir).await?,
            None => crate::core::world::store::Records::new(),
        };
        let settings = config.settings(records, config_dir, collection.machines.as_ref())?;
        self.world.configure(&settings, path)?;

        for schema in &config.schemas {
            let resolved = config_dir.join(schema);
            let loaded =
                crate::spec::load_schema_file(&resolved, &self.world, config.lenient).await?;
            self.report_schema_load(&resolved, &loaded);
        }

        self.world
            .define_types(&path.to_string_lossy(), &config.types, &config.relations)
            .map_err(|e| crate::mp_err!("{}: world.types: {e}", path.display()))?;

        // After the schemas, not before: a rule is judged against the world it
        // was meant to describe, and settings are applied first.
        for rejected in self.world.rejected_overrides() {
            tracing::warn!(
                file = %path.display(),
                rejected = %rejected,
                "a `world.fields` rule was not applied"
            );
        }

        Ok(())
    }

    #[cfg(not(feature = "spec"))]
    #[allow(clippy::unused_self)]
    fn apply_collection_world(
        &self,
        collection: &crate::config::MockCollectionConfig,
        path: &std::path::Path,
    ) -> impl std::future::Future<Output = crate::Result<()>> {
        if collection.world.is_some() {
            tracing::warn!(
                file = %path.display(),
                "`world:` ignored; build with the `spec` feature to load schemas"
            );
        }
        std::future::ready(Ok(()))
    }

    /// Register a parsed collection's mocks, expanding any `serve:` against
    /// the world.
    async fn register_collection(
        &self,
        collection: crate::config::MockCollectionConfig,
        path: &std::path::Path,
    ) -> crate::Result<usize> {
        let mocks = self.collection_mocks(collection, path).await?;
        Ok(self.add_file_mocks(mocks, path))
    }

    async fn collection_mocks(
        &self,
        collection: crate::config::MockCollectionConfig,
        path: &std::path::Path,
    ) -> crate::Result<Vec<MockDefinition>> {
        let definitions = self.lower_collection(collection, path).await?;
        for def in &definitions {
            Self::validate_mock_templates(def)?;
        }
        Ok(definitions)
    }

    /// Add the mocks of a file, and none in the place of another file's.
    ///
    /// Recordings number their mocks, so files that never knew of each other have the
    /// same ids. The mocks of the later file get its name before theirs.
    fn add_file_mocks(&self, mocks: Vec<MockDefinition>, path: &std::path::Path) -> usize {
        let source = path.to_string_lossy().to_string();
        let whole = |file: &str| std::path::Path::new(file).canonicalize().ok();
        let mut same: FxHashMap<String, bool> = FxHashMap::default();
        let mut is_of_another = |id: &str| {
            let Some(other) = self
                .get_mock(id)
                .and_then(|known| known.source_file.clone())
            else {
                return false;
            };
            // One file can be written in two ways, and replaces itself.
            !*same.entry(other).or_insert_with_key(|other| {
                *other == source || whole(other).is_some_and(|file| Some(file) == whole(&source))
            })
        };

        let count = mocks.len();
        let mut renamed = 0;
        for mut mock in mocks {
            if is_of_another(&mock.id) {
                let mut id = format!("{}-{}", name_of_file(path), mock.id);
                while is_of_another(&id) {
                    id.push_str("-2");
                }
                mock.id = id.into();
                renamed += 1;
            }
            mock.source_file = Some(source.clone());
            self.add_mock(mock);
        }
        if renamed > 0 {
            tracing::warn!(
                file = %path.display(),
                mocks = renamed,
                "another file has mocks with these ids, so they have the name of the file before theirs"
            );
        }
        count
    }

    /// The definitions `collection` stands for, without registering them. Its
    /// machines and world are set up on the way, since `serve:` needs them.
    pub(super) async fn preview_collection(
        &self,
        collection: crate::config::MockCollectionConfig,
        path: &std::path::Path,
    ) -> crate::Result<Vec<MockDefinition>> {
        self.apply_collection_machines(&collection);
        self.apply_collection_world(&collection, path).await?;
        self.lower_collection(collection, path).await
    }

    /// Add one mock, written as in a mock file. A `serve:` mock becomes the
    /// routes of what it serves.
    pub async fn add_mock_config(
        &self,
        config: crate::config::MockConfig,
    ) -> crate::Result<String> {
        let id = config.id.to_string();
        let global_vars = self.global_vars.read().clone();
        let collection = crate::config::MockCollectionConfig {
            mocks: vec![config],
            ..crate::config::MockCollectionConfig::default()
        };
        let definitions = collection
            .into_mock_definitions_with_context(self.lower_context(None, global_vars.as_ref()))
            .await?;
        for mock in &definitions {
            Self::validate_mock_templates(mock)?;
        }
        for mock in definitions {
            self.add_mock(mock);
        }
        Ok(id)
    }

    fn lower_context<'a>(
        &'a self,
        config_dir: Option<&'a std::path::Path>,
        global_vars: Option<&'a serde_json::Map<String, serde_json::Value>>,
    ) -> crate::config::CollectionLowerContext<'a> {
        crate::config::CollectionLowerContext {
            config_dir,
            global_vars,
            world: Some(&self.world),
            #[cfg(feature = "mcp")]
            mcp_sessions: Some(&self.mcp_sessions),
            template_runtime: Some(self.template_runtime()),
        }
    }

    async fn lower_collection(
        &self,
        collection: crate::config::MockCollectionConfig,
        path: &std::path::Path,
    ) -> crate::Result<Vec<MockDefinition>> {
        // Extract the directory of the config file for resolving relative paths
        let config_dir = path.parent();

        // Read global vars for cascading
        let global_vars = self.global_vars.read().clone();

        collection
            .into_mock_definitions_with_context(
                self.lower_context(config_dir, global_vars.as_ref()),
            )
            .await
            .map_err(|e| crate::mp_err!("Failed to convert mocks from {}: {}", path.display(), e))
    }

    /// Without the `har` feature, a recording among the mocks is an error.
    #[cfg(not(feature = "har"))]
    async fn load_har_file(&self, path: impl AsRef<std::path::Path>) -> crate::Result<usize> {
        std::future::ready(Err(crate::config::har_is_off(path.as_ref()))).await
    }

    /// Load a single HAR file (`.har`, `.har.gz`, or `.har.zip`) with default options.
    #[cfg(feature = "har")]
    pub async fn load_har_file(&self, path: impl AsRef<std::path::Path>) -> crate::Result<usize> {
        self.load_har_file_with_options(path, crate::config::HarLoadOptions::default())
            .await
    }

    /// Load a single HAR file (`.har`, `.har.gz`, or `.har.zip`) with explicit options.
    #[cfg(feature = "har")]
    pub async fn load_har_file_with_options(
        &self,
        path: impl AsRef<std::path::Path>,
        options: crate::config::HarLoadOptions,
    ) -> crate::Result<usize> {
        let path = path.as_ref();
        let mocks = self.har_mocks_with_options(path, options).await?;
        Ok(self.add_file_mocks(mocks, path))
    }

    #[cfg(not(feature = "har"))]
    async fn har_mocks(&self, path: &std::path::Path) -> crate::Result<Vec<MockDefinition>> {
        std::future::ready(Err(crate::config::har_is_off(path))).await
    }

    #[cfg(feature = "har")]
    async fn har_mocks(&self, path: &std::path::Path) -> crate::Result<Vec<MockDefinition>> {
        self.har_mocks_with_options(path, crate::config::HarLoadOptions::default())
            .await
    }

    #[cfg(feature = "har")]
    async fn har_mocks_with_options(
        &self,
        path: &std::path::Path,
        options: crate::config::HarLoadOptions,
    ) -> crate::Result<Vec<MockDefinition>> {
        let loader = crate::config::HarLoader::with_options(options);
        let mock_configs = loader
            .load_from_file(path)
            .await
            .map_err(|e| crate::mp_err!("Failed to load HAR file {}: {}", path.display(), e))?;

        let mut mocks = Vec::with_capacity(mock_configs.len());
        for config in mock_configs {
            mocks.push(
                config
                    .into_mock_definition()
                    .await
                    .map_err(|e| crate::mp_err!("Failed to convert HAR entry to mock: {e}"))?,
            );
        }
        Ok(mocks)
    }

    /// Load mocks from raw HAR bytes (plain JSON, `.har.gz`, or `.har.zip`) without touching disk.
    #[cfg(feature = "har")]
    pub async fn load_har_bytes(
        &self,
        bytes: &[u8],
        options: crate::config::HarLoadOptions,
    ) -> crate::Result<usize> {
        let loader = crate::config::HarLoader::with_options(options);
        let configs = loader.load_from_bytes(bytes).await?;
        let count = configs.len();
        for config in configs {
            let def = config
                .into_mock_definition()
                .await
                .map_err(|e| crate::mp_err!("Failed to convert HAR entry to mock: {e}"))?;
            self.add_mock(def);
        }
        Ok(count)
    }

    /// Check if the mock system is enabled
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Enable the mock system
    pub fn enable(&self) {
        self.enabled.store(true, Ordering::Relaxed);
    }

    /// Disable the mock system
    pub fn disable(&self) {
        self.enabled.store(false, Ordering::Relaxed);
    }

    /// Load mocks from a YAML collection in memory. Files that it names, such as
    /// `world.schemas`, are looked for in the working directory.
    pub async fn load_yaml_str(&self, yaml: &str) -> crate::Result<usize> {
        let collection = crate::config::MockCollectionConfig::from_yaml(yaml)?;
        self.load_inline(collection, yaml).await
    }

    /// Load mocks from a JSON collection in memory, as [`Self::load_yaml_str`] does.
    pub async fn load_json_str(&self, json: &str) -> crate::Result<usize> {
        let collection = crate::config::MockCollectionConfig::from_json(json)?;
        self.load_inline(collection, json).await
    }

    async fn load_inline(
        &self,
        collection: crate::config::MockCollectionConfig,
        text: &str,
    ) -> crate::Result<usize> {
        if !collection.enabled {
            return Ok(0);
        }
        self.apply_collection_machines(&collection);
        if !collection.invariants.is_empty() {
            self.add_invariants(collection.invariants.clone());
        }
        // The world replaces what a file told it when that file is loaded again,
        // so two collections must not have one name.
        let name = format!("inline-{:x}", crate::template::hash_template(text));
        self.apply_collection_world(&collection, std::path::Path::new(&name))
            .await?;
        let global_vars = self.global_vars.read().clone();
        let defs = collection
            .into_mock_definitions_with_context(crate::config::CollectionLowerContext {
                config_dir: None,
                global_vars: global_vars.as_ref(),
                world: Some(&self.world),
                #[cfg(feature = "mcp")]
                mcp_sessions: Some(&self.mcp_sessions),
                template_runtime: Some(self.template_runtime()),
            })
            .await?;
        for def in &defs {
            Self::validate_mock_templates(def)?;
        }
        let count = defs.len();
        for def in defs {
            self.add_mock(def);
        }
        Ok(count)
    }

    /// Load mocks from an in-memory HAR JSON string without touching disk.
    #[cfg(feature = "har")]
    pub async fn load_har_str(
        &self,
        har: &str,
        options: crate::config::HarLoadOptions,
    ) -> crate::Result<usize> {
        let loader = crate::config::HarLoader::with_options(options);
        let configs = loader.load_from_str(har).await?;
        let count = configs.len();
        for config in configs {
            let def = config
                .into_mock_definition()
                .await
                .map_err(|e| crate::mp_err!("Failed to convert HAR entry to mock: {e}"))?;
            self.add_mock(def);
        }
        Ok(count)
    }

    /// Add a mock definition to the registry
    pub fn add_mock(&self, mock: MockDefinition) {
        // Registration order is the tiebreak among equal-priority mocks
        // (first registered matches first, MSW semantics) — DashMap
        // iteration order is arbitrary, so record an explicit sequence.
        let seq = self.insertion_counter.fetch_add(1, Ordering::Relaxed);
        self.add_mock_at(mock, seq);
    }

    /// Add handlers while a test runs, MSW's `server.use(...)`. They come before
    /// all others, those of a later call before those of an earlier one, and
    /// among themselves in the order given. Returns their ids.
    pub fn add_runtime_mocks(&self, mocks: Vec<MockDefinition>) -> Vec<LeanString> {
        let count = mocks.len() as u64;
        let first = self.runtime_counter.fetch_sub(count, Ordering::Relaxed) - count;
        (first..)
            .zip(mocks)
            .map(|(seq, mut mock)| {
                mock.priority = RUNTIME_PRIORITY;
                mock.scope = Some(RUNTIME_SCOPE.into());
                let id = mock.id.clone();
                self.add_mock_at(mock, seq);
                id
            })
            .collect()
    }

    /// Remove what [`Self::add_runtime_mocks`] added and restore the others, MSW's
    /// `server.resetHandlers()`. Returns the ids of the removed ones.
    pub fn reset_runtime_mocks(&self) -> Vec<LeanString> {
        let gone: Vec<LeanString> = self
            .get_mocks_by_scope(RUNTIME_SCOPE)
            .iter()
            .map(|mock| mock.id.clone())
            .collect();
        for id in &gone {
            self.remove_mock(id);
        }
        self.restore_handlers();
        gone
    }

    fn add_mock_at(&self, mock: MockDefinition, seq: u64) {
        self.insertion_seq.insert(mock.id.clone(), seq);
        if let Some(budget) = mock.times {
            self.remaining_uses
                .insert(mock.id.clone(), Arc::new(AtomicU32::new(budget)));
        } else {
            self.remaining_uses.remove(&mock.id);
        }
        self.mocks.insert(mock.id.clone(), Arc::new(mock));
        self.invalidate_snapshot();
    }

    /// Remove a mock definition by ID.
    ///
    /// Live WS/SSE connections served by the removed mock are closed
    /// (WS close 1001, SSE stream end): a reload replaces the
    /// definition, and connections must not keep running on the stale
    /// handler.
    pub fn remove_mock(&self, id: &str) -> Option<Arc<MockDefinition>> {
        let result = self.mocks.remove(id).map(|(_, v)| v);
        if result.is_some() {
            self.insertion_seq.remove(id);
            self.remaining_uses.remove(id);
            self.chaos_counters.remove(id);
            self.invalidate_snapshot();
            self.streaming_conns.close_mock(id);
        }
        result
    }

    /// Get a mock definition by ID
    pub fn get_mock(&self, id: &str) -> Option<Arc<MockDefinition>> {
        self.mocks.get(id).map(|r| Arc::clone(r.value()))
    }

    /// Get all mock definitions
    pub fn get_all_mocks(&self) -> Vec<Arc<MockDefinition>> {
        self.mocks.iter().map(|r| Arc::clone(r.value())).collect()
    }

    /// All mock definitions in registration order (`listHandlers()` shows
    /// handlers as the user wrote them; the DashMap iterates arbitrarily).
    pub fn get_all_mocks_in_registration_order(&self) -> Vec<Arc<MockDefinition>> {
        let mut mocks: Vec<(u64, Arc<MockDefinition>)> = self
            .mocks
            .iter()
            .map(|r| {
                let seq = self
                    .insertion_seq
                    .get(r.key())
                    .map_or(u64::MAX, |s| *s.value());
                (seq, Arc::clone(r.value()))
            })
            .collect();
        mocks.sort_by_key(|(seq, _)| *seq);
        mocks.into_iter().map(|(_, mock)| mock).collect()
    }

    /// Get all enabled mock definitions sorted by priority (highest first)
    /// Uses an internal cache to avoid re-sorting on every request.
    /// Cache is invalidated when mocks are added, removed, enabled, or disabled.
    pub fn get_enabled_mocks(&self) -> Vec<Arc<MockDefinition>> {
        (*self.get_enabled_mocks_arc()).clone()
    }

    /// Hot-path variant: returns the shared `Arc<Vec<..>>` directly, so callers
    /// on the request path clone only a refcount instead of the whole Vec.
    pub fn get_enabled_mocks_arc(&self) -> Arc<Vec<Arc<MockDefinition>>> {
        let snap = self.snapshot();
        Arc::clone(&snap.all_sorted_defs)
    }

    /// Bump the snapshot epoch so the next read rebuilds the routing snapshot.
    #[inline]
    fn invalidate_snapshot(&self) {
        self.snapshot_epoch.fetch_add(1, Ordering::Release);
    }

    /// Return the current wait-free routing snapshot, rebuilding lazily on
    /// epoch change under a single-flight lock.
    #[inline]
    pub(crate) fn snapshot(&self) -> arc_swap::Guard<Arc<RoutingSnapshot>> {
        let live_epoch = self.snapshot_epoch.load(Ordering::Acquire);
        let guard = self.routing_snapshot.load();
        if guard.epoch == live_epoch {
            return guard;
        }
        drop(guard);
        self.rebuild_snapshot();
        self.routing_snapshot.load()
    }

    /// Single-flight snapshot rebuild.
    #[cold]
    fn rebuild_snapshot(&self) {
        let _rebuild_guard = self.snapshot_rebuild_lock.lock();
        let epoch = self.snapshot_epoch.load(Ordering::Acquire);
        if self.routing_snapshot.load().epoch == epoch {
            return;
        }

        let (mut mocks, mut disabled): (Vec<_>, Vec<_>) = self
            .mocks
            .iter()
            .map(|r| Arc::clone(r.value()))
            .partition(|m| m.enabled);
        disabled.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));

        // Sort by priority (highest first), then registration order
        // (first registered wins ties — MSW handler-order semantics).
        mocks.sort_by(|a, b| {
            let seq_a = self
                .insertion_seq
                .get(&a.id)
                .map_or(u64::MAX, |entry| *entry.value());
            let seq_b = self
                .insertion_seq
                .get(&b.id)
                .map_or(u64::MAX, |entry| *entry.value());
            b.priority
                .cmp(&a.priority)
                .then_with(|| seq_a.cmp(&seq_b))
                .then_with(|| a.id.cmp(&b.id))
        });

        let mut snapshot = RoutingSnapshot::build(
            epoch,
            mocks,
            |id| {
                if let Some(existing) = self.match_counts.get(id) {
                    Arc::clone(existing.value())
                } else {
                    let counter = Arc::new(AtomicU64::new(0));
                    Arc::clone(
                        self.match_counts
                            .entry(id.clone())
                            .or_insert(counter)
                            .value(),
                    )
                }
            },
            |mock| {
                let budget = mock.times?;
                if let Some(existing) = self.remaining_uses.get(&mock.id) {
                    Some(Arc::clone(existing.value()))
                } else {
                    let counter = Arc::new(AtomicU32::new(budget));
                    Some(Arc::clone(
                        self.remaining_uses
                            .entry(mock.id.clone())
                            .or_insert(counter)
                            .value(),
                    ))
                }
            },
        );
        snapshot.disabled_defs = disabled;
        self.routing_snapshot.store(Arc::new(snapshot));
    }

    /// Try to find an exact host-agnostic match via the routing snapshot.
    /// O(1) wait-free lookup, zero allocation.
    pub fn try_exact_match(
        &self,
        method: &http::Method,
        path: &str,
    ) -> Option<Arc<MockDefinition>> {
        let snap = self.snapshot();
        let slot = method_bucket_index(method);
        let bucket = snap.buckets.get(slot)?;
        let hash = exact_path_hash("", path);
        let indices = bucket.exact_path.get(&hash)?;
        for &idx in indices {
            if let Some(entry) = snap.all_sorted.get(idx as usize)
                && entry
                    .remaining_uses
                    .as_ref()
                    .is_none_or(|r| r.load(Ordering::Acquire) > 0)
                && entry.mock.request.host.is_none()
                && !entry.is_conditional
                && entry.mock.request_transforms.is_none()
                && (slot < 7
                    || entry.mock.request.methods.is_empty()
                    || entry.mock.request.methods.contains(method))
                && entry
                    .mock
                    .request
                    .url_patterns
                    .iter()
                    .any(|p| matches!(p, crate::types::UrlPattern::Exact(s) if s == path))
            {
                return Some(Arc::clone(&entry.mock));
            }
        }
        None
    }

    /// Combined fast-path lookup: returns an exact host-agnostic match when no
    /// conditional mocks exist.
    pub fn try_exact_match_simple(
        &self,
        method: &http::Method,
        path: &str,
    ) -> Option<Arc<MockDefinition>> {
        let snap = self.snapshot();
        if snap.has_conditional_mocks {
            return None;
        }
        let slot = method_bucket_index(method);
        let bucket = snap.buckets.get(slot)?;
        let hash = exact_path_hash("", path);
        let indices = bucket.exact_path.get(&hash)?;
        for &idx in indices {
            if let Some(entry) = snap.all_sorted.get(idx as usize)
                && entry
                    .remaining_uses
                    .as_ref()
                    .is_none_or(|r| r.load(Ordering::Acquire) > 0)
                && entry.mock.request.host.is_none()
                && !entry.is_conditional
                && entry.mock.request_transforms.is_none()
                && (slot < 7
                    || entry.mock.request.methods.is_empty()
                    || entry.mock.request.methods.contains(method))
                && entry
                    .mock
                    .request
                    .url_patterns
                    .iter()
                    .any(|p| matches!(p, crate::types::UrlPattern::Exact(s) if s == path))
            {
                return Some(Arc::clone(&entry.mock));
            }
        }
        None
    }

    /// Check if any enabled mock has conditional matchers (headers, body, query, graphql).
    pub fn has_conditional_mocks(&self) -> bool {
        self.snapshot().has_conditional_mocks
    }

    /// Whether any enabled mock matches on or reads the request body.
    pub fn needs_request_body(&self) -> bool {
        self.snapshot().has_body_dependent_mocks()
    }

    /// Whether any enabled mock depends on the request body (body/GraphQL matcher,
    /// template referencing `body`/`body_json`, handler needing `body`, streaming,
    /// or upstream patching).
    pub fn has_body_dependent_mocks(&self) -> bool {
        self.snapshot().has_body_dependent_mocks()
    }

    /// Whether any enabled mock reads or matches request headers.
    pub fn needs_request_headers(&self) -> bool {
        self.snapshot().has_header_dependent_mocks
    }

    /// Whether any enabled mock pins a host matcher.
    pub fn has_host_dependent_mocks(&self) -> bool {
        self.snapshot().has_host_dependent_mocks
    }

    /// Whether any enabled mock has an `UrlPattern::HrefRegex` pattern.
    pub fn has_href_regex_mocks(&self) -> bool {
        self.snapshot().has_href_regex_mocks
    }

    /// Aggregate host scope of all currently enabled mocks.
    ///
    /// Embedders (browsers, selective-MITM proxies) use this to avoid
    /// intercepting or TLS-terminating traffic for unrelated hosts.
    pub fn intercept_scope(&self) -> crate::types::HostScope {
        self.snapshot().host_scope.clone()
    }

    /// Wait-free check whether a request to `host` could match any enabled mock.
    #[inline]
    pub fn should_intercept_host(&self, host: &str) -> bool {
        self.snapshot().host_scope.matches_host(host)
    }

    /// Wait-free check whether any mock currently has call tracking enabled.
    #[inline]
    pub fn has_any_call_tracking(&self) -> bool {
        self.tracked_mock_count.load(Ordering::Relaxed) > 0
    }

    /// Clear all mocks from the registry (closing live WS/SSE connections and MCP sessions)
    pub fn clear(&self) {
        self.mocks.clear();
        self.insertion_seq.clear();
        self.remaining_uses.clear();
        self.chaos_counters.clear();
        self.invariants.write().clear();
        self.invalidate_snapshot();
        self.streaming_conns.close_all();
        #[cfg(feature = "mcp")]
        self.mcp_sessions.clear();
    }

    /// Get the number of mocks in the registry
    pub fn len(&self) -> usize {
        self.mocks.len()
    }

    /// Check if the registry is empty
    pub fn is_empty(&self) -> bool {
        self.mocks.is_empty()
    }

    /// Update a mock definition
    pub fn update_mock(&self, mock: MockDefinition) -> crate::Result<()> {
        if !self.mocks.contains_key(&mock.id) {
            return Err(crate::mp_err!("Mock with ID '{}' not found", mock.id));
        }
        if let Some(budget) = mock.times {
            self.remaining_uses
                .insert(mock.id.clone(), Arc::new(AtomicU32::new(budget)));
        } else {
            self.remaining_uses.remove(&mock.id);
        }
        self.mocks.insert(mock.id.clone(), Arc::new(mock));
        self.invalidate_snapshot();
        Ok(())
    }

    /// Enable a specific mock by ID.
    ///
    /// If the mock has a `times`/`once` budget whose remaining uses reached 0,
    /// re-enabling restores the remaining uses back to its configured budget.
    pub fn enable_mock(&self, id: &str) -> crate::Result<()> {
        let mut invalidated = false;
        {
            let Some(mut entry) = self.mocks.get_mut(id) else {
                return Err(crate::mp_err!("Mock with ID '{id}' not found"));
            };
            if let Some(budget) = entry.value().times {
                if let Some(rem) = self.remaining_uses.get(id) {
                    let _ = rem.compare_exchange(0, budget, Ordering::AcqRel, Ordering::Acquire);
                } else {
                    self.remaining_uses
                        .insert(entry.key().clone(), Arc::new(AtomicU32::new(budget)));
                }
            }
            if !entry.value().enabled {
                let mut mock = (**entry.value()).clone();
                mock.enabled = true;
                *entry.value_mut() = Arc::new(mock);
                invalidated = true;
            }
        }
        if invalidated {
            self.invalidate_snapshot();
        }
        Ok(())
    }

    /// Disable a specific mock by ID
    pub fn disable_mock(&self, id: &str) -> crate::Result<()> {
        let arc_mock = self.mocks.get(id).map(|r| Arc::clone(r.value()));

        if let Some(arc_mock) = arc_mock {
            let mut mock = (*arc_mock).clone();
            mock.enabled = false;
            self.mocks.insert(id.into(), Arc::new(mock));
            self.invalidate_snapshot();
            Ok(())
        } else {
            Err(crate::mp_err!("Mock with ID '{id}' not found"))
        }
    }

    // ===== Wait-Free `times` Budget Management =====

    /// Inspect remaining uses for a `times` mock (`None` for unlimited mocks).
    #[must_use]
    pub fn remaining_uses(&self, id: &str) -> Option<u32> {
        self.remaining_uses
            .get(id)
            .map(|r| r.load(Ordering::Acquire))
    }

    /// Disable a mock ONLY if its `remaining_uses` counter is still the exact
    /// same `Arc` instance (preventing a stale `RoutingSnapshot` from disabling
    /// a freshly replaced mock with the same ID) AND its value is currently `0`.
    ///
    /// Serialized per mock key with [`Self::refund_use`] so a concurrent fall-through
    /// refund can never be clobbered by an exhaustion disable.
    pub(crate) fn disable_if_exhausted(&self, id: &str, counter: &Arc<AtomicU32>) {
        let mut disabled = false;
        if let Some(mut entry) = self.mocks.get_mut(id)
            && self
                .remaining_uses
                .get(id)
                .is_some_and(|r| Arc::ptr_eq(r.value(), counter) && r.load(Ordering::Acquire) == 0)
            && entry.value().enabled
        {
            let mut mock = (**entry.value()).clone();
            mock.enabled = false;
            *entry.value_mut() = Arc::new(mock);
            disabled = true;
        }
        if disabled {
            self.invalidate_snapshot();
        }
    }

    /// Refund one consumed use to a `times` mock (e.g., on MSW fall-through),
    /// clamped to `times`, and re-enable the mock if it had been disabled
    /// on exhaustion.
    pub fn refund_use(&self, id: &str) {
        let mut reenabled = false;
        if let Some(mut entry) = self.mocks.get_mut(id) {
            if let Some(budget) = entry.value().times {
                if let Some(rem) = self.remaining_uses.get(id) {
                    let _ = rem.try_update(Ordering::AcqRel, Ordering::Acquire, |v| {
                        (v < budget).then_some(v.saturating_add(1))
                    });
                } else {
                    self.remaining_uses
                        .insert(entry.key().clone(), Arc::new(AtomicU32::new(budget)));
                }
            }
            if !entry.value().enabled && entry.value().times.is_none_or(|b| b > 0) {
                let mut mock = (**entry.value()).clone();
                mock.enabled = true;
                *entry.value_mut() = Arc::new(mock);
                reenabled = true;
            }
        }
        if reenabled {
            self.invalidate_snapshot();
        }
    }

    /// Restore all limited (`times`) mocks back to their configured match budgets
    /// and re-enable any that were disabled on exhaustion.
    pub fn restore_handlers(&self) {
        let mut changed = false;
        for mut entry in self.mocks.iter_mut() {
            let Some(budget) = entry.value().times else {
                continue;
            };
            if let Some(rem) = self.remaining_uses.get(entry.key()) {
                rem.store(budget, Ordering::Release);
            } else {
                self.remaining_uses
                    .insert(entry.key().clone(), Arc::new(AtomicU32::new(budget)));
            }
            if !entry.value().enabled {
                let mut mock = (**entry.value()).clone();
                mock.enabled = true;
                *entry.value_mut() = Arc::new(mock);
                changed = true;
            }
        }
        if changed {
            self.invalidate_snapshot();
        }
    }

    // ===== Deterministic Seeded Chaos Control =====

    /// Install a runtime global chaos profile that overrides per-mock chaos
    /// profiles until cleared with [`Self::clear_global_chaos`].
    pub fn set_global_chaos(&self, profile: crate::types::ChaosProfile) {
        self.global_chaos.store(Some(Arc::new(profile)));
    }

    /// Remove any runtime global chaos override, reverting to per-mock / collection chaos.
    pub fn clear_global_chaos(&self) {
        self.global_chaos.store(None);
    }

    /// Return the currently installed runtime global chaos profile, if any.
    #[must_use]
    pub fn global_chaos(&self) -> Option<Arc<crate::types::ChaosProfile>> {
        self.global_chaos.load_full()
    }

    /// Wait-free check whether a runtime global chaos override is currently active.
    #[must_use]
    #[inline]
    pub fn has_global_chaos(&self) -> bool {
        self.global_chaos.load().is_some()
    }

    /// Reset all per-mock chaos sequence counters back to `0` so the next hits
    /// replay the exact same deterministic chaos sequence bit-for-bit.
    pub fn reset_chaos(&self) {
        for entry in self.chaos_counters.iter() {
            entry.value().store(0, Ordering::Release);
        }
    }

    /// Atomically claim and return the next chaos sequence number for `mock_id`.
    #[must_use]
    pub fn next_chaos_seq(&self, mock_id: &LeanString) -> u64 {
        if let Some(counter) = self.chaos_counters.get(mock_id) {
            return counter.fetch_add(1, Ordering::Relaxed);
        }
        let counter = self
            .chaos_counters
            .entry(mock_id.clone())
            .or_insert_with(|| Arc::new(AtomicU64::new(0)));
        counter.fetch_add(1, Ordering::Relaxed)
    }

    /// Evaluate the active chaos profile (runtime global override or mock-level)
    /// for one hit of `mock`. Returns `None` with zero allocations when no chaos
    /// is configured.
    #[must_use]
    pub fn evaluate_chaos_for_mock(
        &self,
        mock: &MockDefinition,
    ) -> Option<super::chaos::ChaosDecision> {
        let global = self.global_chaos.load();
        if let Some(ref profile) = *global {
            let seq = self.next_chaos_seq(&mock.id);
            return Some(super::chaos::evaluate_chaos(profile, mock.id.as_str(), seq));
        }
        let profile = mock.chaos.as_ref()?;
        let seq = self.next_chaos_seq(&mock.id);
        Some(super::chaos::evaluate_chaos(profile, mock.id.as_str(), seq))
    }

    // ===== Recording Methods =====

    /// Add a recorded interaction
    #[cfg(feature = "har")]
    pub fn add_recording(&self, id: String, interaction: RecordedInteraction) {
        self.recordings.insert(id, interaction);
    }

    /// Get all recordings
    #[cfg(feature = "har")]
    pub fn get_all_recordings(&self) -> Vec<RecordedInteraction> {
        self.recordings.iter().map(|r| r.value().clone()).collect()
    }

    /// Get count of recordings
    #[cfg(feature = "har")]
    pub fn recordings_count(&self) -> usize {
        self.recordings.len()
    }

    /// Clear all recordings
    #[cfg(feature = "har")]
    pub fn clear_recordings(&self) {
        self.recordings.clear();
    }

    /// Create a new scope for test isolation
    pub fn create_scope(
        &self,
        id: LeanString,
        ttl: Option<std::time::Duration>,
    ) -> crate::Result<ScopeInfo> {
        self.scope_manager.create_scope(id, ttl)
    }

    /// Delete a scope and all its associated mocks
    pub fn delete_scope(&self, scope_id: &str) -> crate::Result<usize> {
        // First delete all mocks in this scope
        let mocks_deleted = self.remove_mocks_by_scope(scope_id);

        // Then delete the scope itself
        self.scope_manager.delete_scope(scope_id)?;

        Ok(mocks_deleted)
    }

    /// Get scope information (including mock count)
    pub fn get_scope_info(&self, scope_id: &str) -> Option<ScopeInfo> {
        let mut info = self.scope_manager.get_scope(scope_id)?;

        // Count mocks in this scope
        info.mock_count = self
            .mocks
            .iter()
            .filter(|entry| entry.value().scope.as_deref() == Some(scope_id))
            .count();

        Some(info)
    }

    /// List all scopes
    pub fn list_scopes(&self) -> Vec<LeanString> {
        self.scope_manager.list_scopes()
    }

    /// Get all mocks belonging to a specific scope
    pub fn get_mocks_by_scope(&self, scope_id: &str) -> Vec<Arc<MockDefinition>> {
        self.mocks
            .iter()
            .filter_map(|entry| {
                let mock = entry.value();
                if mock.scope.as_deref() == Some(scope_id) {
                    Some(Arc::clone(mock))
                } else {
                    None
                }
            })
            .collect()
    }

    /// Remove all mocks belonging to a specific scope
    /// Returns the number of mocks removed
    pub fn remove_mocks_by_scope(&self, scope_id: &str) -> usize {
        let mock_ids: Vec<LeanString> = self
            .mocks
            .iter()
            .filter_map(|entry| {
                if entry.value().scope.as_deref() == Some(scope_id) {
                    Some(entry.key().clone())
                } else {
                    None
                }
            })
            .collect();

        let count = mock_ids.len();
        for id in mock_ids {
            self.mocks.remove(&id);
            self.insertion_seq.remove(&id);
            self.remaining_uses.remove(&id);
            self.chaos_counters.remove(&id);
            if self.call_tracking.remove(&id).is_some() {
                self.tracked_mock_count.fetch_sub(1, Ordering::Relaxed);
            }
            self.streaming_conns.close_mock(&id);
        }

        if count > 0 {
            self.invalidate_snapshot();
        }

        count
    }

    /// Cleanup expired scopes and their mocks
    /// Returns the number of scopes cleaned up
    pub fn cleanup_expired_scopes(&self) -> usize {
        let expired_scopes = self.scope_manager.cleanup_expired();
        let count = expired_scopes.len();

        // Delete mocks for each expired scope
        for scope_id in expired_scopes {
            self.remove_mocks_by_scope(&scope_id);
        }

        count
    }

    /// Check if a scope exists
    pub fn scope_exists(&self, scope_id: &str) -> bool {
        self.scope_manager.exists(scope_id)
    }

    // ===== Call Tracking Methods =====

    /// Enable call tracking for a specific mock
    /// max_calls parameter limits how many calls to store (prevents memory leak)
    pub fn enable_call_tracking(&self, mock_id: &str, max_calls: Option<usize>) {
        let max = max_calls.unwrap_or(self.max_tracked_calls);
        // Insert empty deque to enable tracking for this mock
        let prev = self
            .call_tracking
            .insert(mock_id.into(), VecDeque::with_capacity(max));
        if prev.is_none() {
            self.tracked_mock_count.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Disable call tracking for a specific mock
    pub fn disable_call_tracking(&self, mock_id: &str) {
        if self.call_tracking.remove(mock_id).is_some() {
            self.tracked_mock_count.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Check if call tracking is enabled for a mock
    pub fn is_call_tracking_enabled(&self, mock_id: &str) -> bool {
        self.has_any_call_tracking() && self.call_tracking.contains_key(mock_id)
    }

    /// Record a call to a mock (only if tracking is enabled for this mock)
    pub fn record_call(&self, mock_id: &str, call: MockCall) {
        if let Some(mut calls) = self.call_tracking.get_mut(mock_id) {
            // Get the max limit from the deque's capacity (set during enable_call_tracking)
            let max_limit = calls.capacity().max(1); // At least 1

            // Limit to max to prevent unbounded memory growth
            // O(1) pop_front instead of O(n) Vec::remove(0)
            while calls.len() >= max_limit {
                calls.pop_front();
            }
            calls.push_back(call);
        }
    }

    /// Get all calls for a specific mock
    pub fn get_calls(&self, mock_id: &str) -> Option<Vec<MockCall>> {
        self.call_tracking
            .get(mock_id)
            .map(|v| v.value().iter().cloned().collect())
    }

    /// How many recorded calls are currently *retained* for a mock.
    ///
    /// Bounded by the tracking window (100 by default), so it stops rising once
    /// the buffer is full and is zero when tracking was never enabled. For
    /// assertions use [`MockRegistry::match_count`].
    pub fn get_call_count(&self, mock_id: &str) -> usize {
        self.call_tracking.get(mock_id).map_or(0, |v| v.len())
    }

    // ===== Match Counting (always on) =====

    /// Total times a mock has served a request since the last reset.
    pub fn match_count(&self, mock_id: &str) -> u64 {
        self.match_counts
            .get(mock_id)
            .map_or(0, |c| c.load(Ordering::Relaxed))
    }

    /// Match counts for every mock that has served at least one request.
    pub fn match_counts(&self) -> Vec<(String, u64)> {
        let mut counts: Vec<(String, u64)> = self
            .match_counts
            .iter()
            .filter_map(|entry| {
                let count = entry.value().load(Ordering::Relaxed);
                (count > 0).then(|| (entry.key().to_string(), count))
            })
            .collect();
        counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        counts
    }

    /// Requests served across every mock since the last reset.
    pub fn total_match_count(&self) -> u64 {
        self.match_counts
            .iter()
            .map(|entry| entry.value().load(Ordering::Relaxed))
            .sum()
    }

    /// Reset every match count — call between tests.
    ///
    /// Zeroes shared counters in-place so live `RoutingSnapshot` entries stay
    /// synchronized without requiring a snapshot rebuild.
    pub fn reset_match_counts(&self) {
        for entry in self.match_counts.iter() {
            entry.value().store(0, Ordering::Relaxed);
        }
    }

    /// Assert how many times a mock served a request.
    ///
    /// # Errors
    /// Returns [`VerifyError`] when the actual count does not satisfy `expected`.
    pub fn verify(&self, mock_id: &str, expected: Expected) -> Result<u64, VerifyError> {
        let actual = self.match_count(mock_id);
        if expected.satisfied_by(actual) {
            Ok(actual)
        } else {
            Err(VerifyError {
                mock_id: mock_id.to_string(),
                expected,
                actual,
                known_mock: self.get_mock(mock_id).is_some(),
            })
        }
    }

    // ===== Coverage =====

    /// Which mocks served a request and which never did.
    ///
    /// Reports the mocks currently registered, so counts left behind by a mock
    /// that was removed (a hot reload, a dropped scope) do not appear — a
    /// coverage report names files a reader can go and fix.
    pub fn coverage(&self) -> CoverageReport {
        let mut served = Vec::new();
        let mut unused = Vec::new();
        let missing = self.machines.unreached();
        let mut unreached_states: Vec<String> = missing
            .states
            .iter()
            .map(|(machine, state)| format!("{machine}.{state}"))
            .collect();
        let mut untaken_edges: Vec<String> = missing
            .edges
            .iter()
            .map(|(machine, state, event)| format!("{machine}.{state} --{event}->"))
            .collect();
        unreached_states.sort_unstable();
        untaken_edges.sort_unstable();

        for mock in self.get_all_mocks() {
            let entry = MockCoverage {
                mock_id: mock.id.to_string(),
                count: self.match_count(mock.id.as_str()),
                priority: mock.priority,
                enabled: mock.enabled,
                source_file: mock.source_file.clone(),
            };
            if entry.count > 0 {
                served.push(entry);
            } else {
                unused.push(entry);
            }
        }

        served.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| a.mock_id.cmp(&b.mock_id))
        });
        unused.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then_with(|| a.mock_id.cmp(&b.mock_id))
        });

        let total_matches = served.iter().map(|m| m.count).sum();
        CoverageReport {
            served,
            unused,
            total_matches,
            unreached_states,
            untaken_edges,
        }
    }

    // ===== Unmatched Requests =====

    /// Record a request that matched no mock, keyed by its request line.
    ///
    /// Repeats of the same line fold into one entry: a replay run that polls a
    /// missing endpoint would otherwise fill the report with one path.
    pub fn record_unmatched(&self, method: &str, path: &str, query: Option<&str>) {
        self.unmatched_total.fetch_add(1, Ordering::Relaxed);

        let line = request_line(method, path, query);
        let now = jiff::Timestamp::now();

        if let Some(mut entry) = self.unmatched.get_mut(&line) {
            entry.count += 1;
            entry.last_seen = now;
            return;
        }

        // Approximate: a racing insert can overshoot the cap by the number of
        // threads missing at once. Bounding memory is the point, not exactness.
        if self.unmatched.len() >= self.max_unmatched {
            self.unmatched_dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }

        self.unmatched.insert(
            line,
            UnmatchedRequest {
                method: method.to_string(),
                path: path.to_string(),
                query: query.map(ToString::to_string),
                count: 1,
                first_seen: now,
                last_seen: now,
            },
        );
    }

    /// Every distinct request line that matched no mock, most frequent first.
    ///
    /// Carries no explanation: mocks reload, so a stored one goes stale. Post a
    /// line back to the inspector to find out why it missed.
    pub fn unmatched_requests(&self) -> UnmatchedReport {
        let mut requests: Vec<UnmatchedRequest> =
            self.unmatched.iter().map(|e| e.value().clone()).collect();
        requests.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| a.method.cmp(&b.method))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.query.cmp(&b.query))
        });

        UnmatchedReport {
            requests,
            total: self.unmatched_total.load(Ordering::Relaxed),
            dropped: self.unmatched_dropped.load(Ordering::Relaxed),
        }
    }

    /// Forget every unmatched request — call between tests.
    pub fn reset_unmatched(&self) {
        self.unmatched.clear();
        self.unmatched_total.store(0, Ordering::Relaxed);
        self.unmatched_dropped.store(0, Ordering::Relaxed);
    }

    /// Clear all recorded calls for a specific mock (keeps tracking enabled)
    pub fn clear_calls(&self, mock_id: &str) {
        if let Some(mut calls) = self.call_tracking.get_mut(mock_id) {
            calls.clear();
        }
    }

    /// Clear all call tracking data (disable tracking for all mocks)
    pub fn clear_all_call_tracking(&self) {
        self.call_tracking.clear();
        self.tracked_mock_count.store(0, Ordering::Relaxed);
    }

    /// Get all mock IDs that have call tracking enabled
    pub fn get_tracked_mock_ids(&self) -> Vec<String> {
        self.call_tracking
            .iter()
            .map(|entry| entry.key().to_string())
            .collect()
    }

    // ===== Persistence Store Methods =====

    /// Get access to the persistence store for debugging/inspection
    pub fn get_persistence_store(&self) -> Arc<PersistenceStore> {
        Arc::clone(&self.persistence_store)
    }

    // ===== Hot Reload Methods =====

    /// Get all mock IDs that were loaded from a specific source file
    pub fn get_mocks_by_source(&self, source_file: &str) -> Vec<LeanString> {
        // Normalize the source path for comparison (try to canonicalize, fallback to as-is)
        let source_path = std::path::Path::new(source_file);
        let normalized_source = source_path
            .canonicalize()
            .ok()
            .and_then(|p| p.to_str().map(std::string::ToString::to_string))
            .unwrap_or_else(|| source_file.to_string());

        self.mocks
            .iter()
            .filter_map(|entry| {
                let mock = entry.value();

                if let Some(mock_source) = &mock.source_file {
                    // Try exact match first
                    if mock_source == source_file || mock_source == &normalized_source {
                        return Some(mock.id.clone());
                    }

                    // Try canonicalizing the stored path and compare
                    if let Ok(canonical_mock) = std::path::Path::new(mock_source).canonicalize()
                        && let Some(canonical_str) = canonical_mock.to_str()
                        && (canonical_str == source_file || canonical_str == normalized_source)
                    {
                        return Some(mock.id.clone());
                    }
                }

                None
            })
            .collect()
    }

    /// Reload a single file incrementally
    ///
    /// This removes all mocks from the given file and reloads them.
    /// Returns the number of mocks loaded.
    pub async fn reload_file(&self, path: &std::path::Path) -> crate::Result<usize> {
        let path_str = path.to_string_lossy().to_string();

        // Get all mocks from this file
        let existing_ids = self.get_mocks_by_source(&path_str);

        // Remove all existing mocks from this file
        for id in &existing_ids {
            self.remove_mock(id);
        }

        // An OpenAPI document carries an ordinary data extension, so it has to
        // be recognised by name before `.yaml` is read as a mock collection.
        #[cfg(feature = "spec")]
        if is_openapi_document(path) || is_mcp_document(path) {
            return self.reload_schema_file(path).await;
        }

        if crate::config::is_records_path(path) {
            return self.reload_records_file(path).await;
        }

        if crate::config::is_har_path(path) {
            return self.load_har_file(path).await;
        }

        // Check file extension to determine how to load it
        if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
            match ext {
                "json" | "yaml" | "yml" => self.load_collection_file(path).await,
                #[cfg(feature = "scripting")]
                "js" | "mjs" | "ts" | "mts" => {
                    let definitions = self.script_host.reload_file(path).await?;
                    Ok(self.add_file_mocks(definitions, path))
                }
                #[cfg(feature = "spec")]
                "graphql" | "gql" | "graphqls" => self.reload_schema_file(path).await,
                _ => Err(crate::mp_err!("Unsupported file extension: {ext}")),
            }
        } else {
            Err(crate::mp_err!("File has no extension"))
        }
    }

    /// Read the collections beside a records file again that take theirs from it.
    async fn reload_records_file(&self, path: &std::path::Path) -> crate::Result<usize> {
        let Some(dir) = path.parent() else {
            return Ok(0);
        };
        let entries = crate::fs::list(dir)
            .await
            .map_err(|e| crate::mp_err!("Failed to read directory {}: {e}", dir.display()))?;
        for candidate in entries {
            let is_collection = candidate
                .extension()
                .is_some_and(|ext| ext == "json" || ext == "yaml" || ext == "yml")
                && !crate::config::is_records_path(&candidate);
            if !is_collection {
                continue;
            }
            let Ok(collection) = crate::config::MockCollectionConfig::from_file(&candidate).await
            else {
                continue;
            };
            let named = collection
                .world
                .as_ref()
                .and_then(|world| world.records.as_ref());
            if let Some(crate::config::parser::RecordsConfig::File(name)) = named
                && dir.join(name) == path
            {
                self.apply_collection_world(&collection, &candidate).await?;
            }
        }
        // Routes read the records of the world as it is; there are none to add.
        Ok(0)
    }

    /// Re-read a schema and rebuild the routes bound to it.
    ///
    /// Reading the schema alone is not enough: entity *data* is read through
    /// the world on every request, so live routes pick that up, but the
    /// executable schema is built once from the SDL. A renamed field would
    /// otherwise keep serving under its old name until restart.
    ///
    /// Only collections that actually carry a `serve:` are re-registered, and
    /// only in the schema's own directory — a schema in one tree cannot be
    /// bound by a collection the loader never looked at.
    #[cfg(feature = "spec")]
    async fn reload_schema_file(&self, path: &std::path::Path) -> crate::Result<usize> {
        let entities = self.load_schema_file(path).await?;
        tracing::debug!(file = %path.display(), entities, "reloaded a schema");

        let Some(dir) = path.parent() else {
            return Ok(0);
        };
        let Ok(entries) = crate::fs::list(dir).await else {
            return Ok(0);
        };

        let mut reloaded = 0;
        for candidate in entries {
            if !candidate
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e, "json" | "yaml" | "yml"))
            {
                continue;
            }

            let Ok(collection) = crate::config::MockCollectionConfig::from_file(&candidate).await
            else {
                continue;
            };
            if !collection.enabled || collection.mocks.iter().all(|mock| mock.serve.is_none()) {
                continue;
            }

            for id in self.get_mocks_by_source(&candidate.to_string_lossy()) {
                self.remove_mock(&id);
            }
            match self.register_collection(collection, &candidate).await {
                Ok(count) => reloaded += count,
                Err(e) => {
                    tracing::warn!(file = %candidate.display(), error = %e, "failed to rebind after a schema reload");
                }
            }
        }

        Ok(reloaded)
    }

    /// Remove all mocks from a specific source file
    ///
    /// Returns the number of mocks removed.
    pub fn remove_file_mocks(&self, source_file: &str) -> usize {
        let ids = self.get_mocks_by_source(source_file);
        let count = ids.len();
        for id in ids {
            self.remove_mock(&id);
        }
        #[cfg(feature = "scripting")]
        {
            let path = std::path::Path::new(source_file);
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e, "js" | "mjs" | "ts" | "mts"))
            {
                self.script_host.unload_file(path);
            }
        }
        count
    }

    /// Validate templates in a mock definition
    ///
    /// This validates template syntax after conversion to MockDefinition,
    /// to catch errors during config load rather than at runtime.
    fn validate_mock_templates(mock: &crate::engine::types::MockDefinition) -> crate::Result<()> {
        // Check if the response body is a template
        if let crate::engine::types::BodySource::Template {
            source: template, ..
        } = &mock.response.body
            && let Err(e) = crate::template::validate_template(template)
        {
            return Err(crate::mp_err!(
                "Mock '{}': Template validation failed: {}",
                mock.id,
                e
            ));
        }

        Ok(())
    }
}

impl Default for MockRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Pre-parsed, reusable bundle of mock definitions parsed once in memory and
/// cheaply loaded into multiple [`MockRegistry`] instances (e.g. parallel
/// browser contexts or eval workers).
#[derive(Debug, Clone, Default)]
pub struct MockPack {
    definitions: Vec<MockDefinition>,
}

impl MockPack {
    /// Wrap pre-built [`MockDefinition`]s into a reusable pack.
    #[must_use]
    pub fn new(definitions: Vec<MockDefinition>) -> Self {
        Self { definitions }
    }

    /// Parse a YAML mock collection in memory into a reusable [`MockPack`].
    pub async fn from_yaml(yaml: &str) -> crate::Result<Self> {
        let collection = crate::config::MockCollectionConfig::from_yaml(yaml)?;
        if !collection.enabled {
            return Ok(Self::default());
        }
        let defs = collection
            .into_mock_definitions_in(None, None, None)
            .await?;
        for def in &defs {
            MockRegistry::validate_mock_templates(def)?;
        }
        Ok(Self { definitions: defs })
    }

    /// Parse a JSON mock collection in memory into a reusable [`MockPack`].
    pub async fn from_json(json: &str) -> crate::Result<Self> {
        let collection = crate::config::MockCollectionConfig::from_json(json)?;
        if !collection.enabled {
            return Ok(Self::default());
        }
        let defs = collection
            .into_mock_definitions_in(None, None, None)
            .await?;
        for def in &defs {
            MockRegistry::validate_mock_templates(def)?;
        }
        Ok(Self { definitions: defs })
    }

    /// Parse a HAR archive in memory into a reusable [`MockPack`].
    #[cfg(feature = "har")]
    pub async fn from_har(
        har: &str,
        options: crate::config::HarLoadOptions,
    ) -> crate::Result<Self> {
        let loader = crate::config::HarLoader::with_options(options);
        let configs = loader.load_from_str(har).await?;
        let mut definitions = Vec::with_capacity(configs.len());
        for config in configs {
            definitions.push(
                config
                    .into_mock_definition()
                    .await
                    .map_err(|e| crate::mp_err!("Failed to convert HAR entry to mock: {e}"))?,
            );
        }
        Ok(Self { definitions })
    }

    /// Number of mocks in the pack.
    #[must_use]
    pub fn len(&self) -> usize {
        self.definitions.len()
    }

    /// Whether the pack contains no mocks.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.definitions.is_empty()
    }

    /// Borrow the underlying mock definitions.
    #[must_use]
    pub fn definitions(&self) -> &[MockDefinition] {
        &self.definitions
    }

    /// Load all definitions from this pack into `registry`.
    pub fn load_into(&self, registry: &MockRegistry) -> usize {
        for def in &self.definitions {
            registry.add_mock(def.clone());
        }
        self.definitions.len()
    }

    /// Build a fresh [`MockRegistry`] pre-populated with this pack.
    #[must_use]
    pub fn into_registry(self) -> MockRegistry {
        MockRegistry::with_mocks(self.definitions)
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use super::*;
    use crate::engine::types::{BodySource, RequestMatcher, ResponseGenerator};
    use http::{Method, StatusCode};
    use smallvec::smallvec;

    fn create_test_mock(id: &str, priority: u32, enabled: bool) -> MockDefinition {
        MockDefinition {
            id: id.into(),
            priority,
            enabled,
            times: None,
            chaos: None,
            scope: None,
            source_file: None,
            request_transforms: None,
            request: RequestMatcher {
                host: None,
                methods: smallvec![Method::GET],
                url_patterns: smallvec![],
                header_matchers: smallvec![],
                query_matchers: smallvec![],
                body_matcher: None,
                graphql_matcher: None,
                mcp_matcher: None,
                ai_matcher: None,
            },
            response: ResponseGenerator::new(StatusCode::OK, BodySource::inline("{}")),
            vars: None,
            streaming: None,
        }
    }

    fn create_test_mock_with_scope(
        id: &str,
        priority: u32,
        enabled: bool,
        scope: Option<LeanString>,
    ) -> MockDefinition {
        MockDefinition {
            id: id.into(),
            priority,
            enabled,
            times: None,
            chaos: None,
            scope,
            source_file: None,
            request_transforms: None,
            request: RequestMatcher {
                host: None,
                methods: smallvec![Method::GET],
                url_patterns: smallvec![],
                header_matchers: smallvec![],
                query_matchers: smallvec![],
                body_matcher: None,
                graphql_matcher: None,
                mcp_matcher: None,
                ai_matcher: None,
            },
            response: ResponseGenerator::new(StatusCode::OK, BodySource::inline("{}")),
            vars: None,
            streaming: None,
        }
    }

    fn handler_body(needs: crate::types::ContextNeeds) -> BodySource {
        BodySource::handler_with_needs(
            std::sync::Arc::new(|_ctx| {
                Box::pin(async {
                    Ok(crate::types::DynamicResponse::body_only(
                        bytes::Bytes::from_static(b"{}"),
                    ))
                })
            }),
            needs,
        )
    }

    fn exact_mock(id: &str, path: &str, body: BodySource) -> MockDefinition {
        let mut mock = create_test_mock(id, 100, true);
        mock.request.url_patterns = smallvec![crate::types::UrlPattern::Exact(path.to_string())];
        mock.response = ResponseGenerator::new(StatusCode::OK, body);
        mock
    }

    #[test]
    fn handler_mocks_do_not_disable_the_exact_index() {
        let registry = MockRegistry::with_mocks(vec![
            exact_mock("inline", "/a", BodySource::inline("{}")),
            exact_mock(
                "handler",
                "/b",
                handler_body(crate::types::ContextNeeds::ALL),
            ),
        ]);

        // A handler matches on method+path like any other mock; treating it as
        // conditional used to bail the O(1) path for every mock in the process.
        assert!(!registry.has_conditional_mocks());
        assert!(
            registry
                .try_exact_match_simple(&Method::GET, "/a")
                .is_some_and(|m| m.id == "inline")
        );
        assert!(
            registry
                .try_exact_match_simple(&Method::GET, "/b")
                .is_some_and(|m| m.id == "handler")
        );
    }

    #[test]
    fn declared_handler_needs_narrow_body_marshalling() {
        let registry = MockRegistry::with_mocks(vec![exact_mock(
            "handler",
            "/b",
            handler_body(crate::types::ContextNeeds::headers_only()),
        )]);
        assert!(!registry.needs_request_body());
        assert!(registry.needs_request_headers());

        let opaque = MockRegistry::with_mocks(vec![exact_mock(
            "foreign",
            "/b",
            BodySource::foreign_handler(std::sync::Arc::new(|_ctx| {
                Box::pin(async {
                    Ok(crate::types::DynamicResponse::body_only(
                        bytes::Bytes::from_static(b"{}"),
                    ))
                })
            })),
        )]);
        assert!(opaque.needs_request_body());
    }

    /// A retired `once` mock must not keep matching from the exact index.
    /// It did: invalidation bumped the index version to exactly what a rebuild
    /// would store, so as soon as anything refreshed the sorted cache the stale
    /// index read as current.
    #[test]
    fn retired_once_mock_leaves_the_exact_index() {
        for body in [
            BodySource::inline("{}"),
            handler_body(crate::types::ContextNeeds::ALL),
        ] {
            let mut once_mock = exact_mock("once", "/api/once", body.clone());
            once_mock.times = Some(1);
            let fallback = exact_mock("fallback", "/api/once", body);

            let registry = MockRegistry::with_mocks(vec![once_mock, fallback]);
            let matcher = crate::engine::matcher::MockMatcher::new(registry);
            let hm = http::HeaderMap::new();

            let first = matcher
                .find_match(&Method::GET, "/api/once", None, &hm, None)
                .map(|m| m.mock.id.to_string());
            assert_eq!(first.as_deref(), Some("once"));

            // The NAPI lane keeps walking the chain after the first hit, and
            // that walk takes the slow path, which refreshes the sorted cache.
            let _ = matcher.find_match_excluding(
                &Method::GET,
                "/api/once",
                None,
                &hm,
                None,
                &["once".to_string()],
            );

            let second = matcher
                .find_match(&Method::GET, "/api/once", None, &hm, None)
                .map(|m| m.mock.id.to_string());
            assert_eq!(second.as_deref(), Some("fallback"));
        }
    }

    #[test]
    fn test_new_registry() {
        let registry = MockRegistry::new();
        assert!(registry.is_enabled());
        assert!(registry.is_empty());
        assert_eq!(registry.len(), 0);
    }

    #[test]
    fn test_registry_with_mocks() {
        let mocks = vec![
            create_test_mock("mock1", 100, true),
            create_test_mock("mock2", 200, true),
        ];
        let registry = MockRegistry::with_mocks(mocks);

        assert_eq!(registry.len(), 2);
        assert!(registry.get_mock("mock1").is_some());
        assert!(registry.get_mock("mock2").is_some());
    }

    #[test]
    fn test_enable_disable() {
        let registry = MockRegistry::new();

        assert!(registry.is_enabled());

        registry.disable();
        assert!(!registry.is_enabled());

        registry.enable();
        assert!(registry.is_enabled());
    }

    #[test]
    fn test_add_mock() {
        let registry = MockRegistry::new();
        let mock = create_test_mock("test", 100, true);

        registry.add_mock(mock);
        assert_eq!(registry.len(), 1);
        assert!(registry.get_mock("test").is_some());
    }

    #[test]
    fn test_remove_mock() {
        let registry = MockRegistry::new();
        let mock = create_test_mock("test", 100, true);

        registry.add_mock(mock);
        assert_eq!(registry.len(), 1);

        let removed = registry.remove_mock("test");
        assert!(removed.is_some());
        assert_eq!(registry.len(), 0);

        let not_found = registry.remove_mock("nonexistent");
        assert!(not_found.is_none());
    }

    #[test]
    fn test_get_mock() {
        let registry = MockRegistry::new();
        let mock = create_test_mock("test", 100, true);

        registry.add_mock(mock);

        let retrieved = registry.get_mock("test");
        assert!(retrieved.is_some());
        assert_eq!(retrieved.unwrap().id, "test");

        let not_found = registry.get_mock("nonexistent");
        assert!(not_found.is_none());
    }

    #[test]
    fn test_get_all_mocks() {
        let registry = MockRegistry::new();
        registry.add_mock(create_test_mock("mock1", 100, true));
        registry.add_mock(create_test_mock("mock2", 200, true));
        registry.add_mock(create_test_mock("mock3", 150, true));

        let all_mocks = registry.get_all_mocks();
        assert_eq!(all_mocks.len(), 3);
    }

    #[test]
    fn test_get_enabled_mocks() {
        let registry = MockRegistry::new();
        registry.add_mock(create_test_mock("mock1", 100, true));
        registry.add_mock(create_test_mock("mock2", 200, false));
        registry.add_mock(create_test_mock("mock3", 150, true));

        let enabled = registry.get_enabled_mocks();
        assert_eq!(enabled.len(), 2);

        // Should be sorted by priority (highest first)
        assert_eq!(enabled[0].id, "mock3");
        assert_eq!(enabled[0].priority, 150);
        assert_eq!(enabled[1].id, "mock1");
        assert_eq!(enabled[1].priority, 100);
    }

    #[test]
    fn test_clear() {
        let registry = MockRegistry::new();
        registry.add_mock(create_test_mock("mock1", 100, true));
        registry.add_mock(create_test_mock("mock2", 200, true));

        assert_eq!(registry.len(), 2);

        registry.clear();
        assert_eq!(registry.len(), 0);
        assert!(registry.is_empty());
    }

    #[test]
    fn test_update_mock() {
        let registry = MockRegistry::new();
        registry.add_mock(create_test_mock("test", 100, true));

        let updated = create_test_mock("test", 200, false);
        let result = registry.update_mock(updated);
        assert!(result.is_ok());

        let retrieved = registry.get_mock("test").unwrap();
        assert_eq!(retrieved.priority, 200);
        assert!(!retrieved.enabled);
    }

    #[test]
    fn test_update_nonexistent_mock() {
        let registry = MockRegistry::new();
        let mock = create_test_mock("nonexistent", 100, true);

        let result = registry.update_mock(mock);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("not found"));
    }

    #[test]
    fn test_enable_disable_mock() {
        let registry = MockRegistry::new();
        registry.add_mock(create_test_mock("test", 100, true));

        let result = registry.disable_mock("test");
        assert!(result.is_ok());
        assert!(!registry.get_mock("test").unwrap().enabled);

        let result = registry.enable_mock("test");
        assert!(result.is_ok());
        assert!(registry.get_mock("test").unwrap().enabled);
    }

    #[test]
    fn test_enable_disable_nonexistent_mock() {
        let registry = MockRegistry::new();

        let result = registry.enable_mock("nonexistent");
        assert!(result.is_err());

        let result = registry.disable_mock("nonexistent");
        assert!(result.is_err());
    }

    #[test]
    fn test_priority_sorting() {
        let registry = MockRegistry::new();
        registry.add_mock(create_test_mock("low", 10, true));
        registry.add_mock(create_test_mock("high", 1000, true));
        registry.add_mock(create_test_mock("medium", 100, true));

        let enabled = registry.get_enabled_mocks();
        assert_eq!(enabled[0].id, "high");
        assert_eq!(enabled[1].id, "medium");
        assert_eq!(enabled[2].id, "low");
    }

    // ===== Scope Tests =====

    #[test]
    fn test_create_scope() {
        let registry = MockRegistry::new();

        let info = registry.create_scope("test-scope".into(), None).unwrap();
        assert_eq!(info.id, "test-scope");
        assert!(info.expires_at.is_none());
        assert_eq!(info.mock_count, 0);
    }

    #[test]
    fn test_create_scope_with_ttl() {
        let registry = MockRegistry::new();

        let ttl = std::time::Duration::from_hours(1);
        let info = registry
            .create_scope("test-scope".into(), Some(ttl))
            .unwrap();

        assert_eq!(info.id, "test-scope");
        assert!(info.expires_at.is_some());
    }

    #[test]
    fn test_delete_scope() {
        let registry = MockRegistry::new();

        registry.create_scope("test-scope".into(), None).unwrap();
        assert!(registry.scope_exists("test-scope"));

        let count = registry.delete_scope("test-scope").unwrap();
        assert_eq!(count, 0); // No mocks in the scope
        assert!(!registry.scope_exists("test-scope"));
    }

    #[test]
    fn test_delete_scope_with_mocks() {
        let registry = MockRegistry::new();

        // Create scope
        registry.create_scope("test-scope".into(), None).unwrap();

        // Add mocks to scope
        registry.add_mock(create_test_mock_with_scope(
            "mock1",
            100,
            true,
            Some("test-scope".into()),
        ));
        registry.add_mock(create_test_mock_with_scope(
            "mock2",
            200,
            true,
            Some("test-scope".into()),
        ));
        registry.add_mock(create_test_mock("mock3", 150, true)); // Not in scope

        assert_eq!(registry.len(), 3);

        // Delete scope and its mocks
        let count = registry.delete_scope("test-scope").unwrap();
        assert_eq!(count, 2); // 2 mocks deleted
        assert_eq!(registry.len(), 1); // Only mock3 remains
        assert!(registry.get_mock("mock3").is_some());
        assert!(registry.get_mock("mock1").is_none());
        assert!(registry.get_mock("mock2").is_none());
    }

    #[test]
    fn test_get_scope_info() {
        let registry = MockRegistry::new();

        registry.create_scope("test-scope".into(), None).unwrap();
        registry.add_mock(create_test_mock_with_scope(
            "mock1",
            100,
            true,
            Some("test-scope".into()),
        ));
        registry.add_mock(create_test_mock_with_scope(
            "mock2",
            200,
            true,
            Some("test-scope".into()),
        ));

        let info = registry.get_scope_info("test-scope").unwrap();
        assert_eq!(info.id, "test-scope");
        assert_eq!(info.mock_count, 2);
    }

    #[test]
    fn test_list_scopes() {
        let registry = MockRegistry::new();

        assert_eq!(registry.list_scopes().len(), 0);

        registry.create_scope("scope1".into(), None).unwrap();
        registry.create_scope("scope2".into(), None).unwrap();

        let scopes = registry.list_scopes();
        assert_eq!(scopes.len(), 2);
        assert!(scopes.contains(&LeanString::from("scope1")));
        assert!(scopes.contains(&LeanString::from("scope2")));
    }

    #[test]
    fn test_get_mocks_by_scope() {
        let registry = MockRegistry::new();

        registry.create_scope("scope1".into(), None).unwrap();
        registry.add_mock(create_test_mock_with_scope(
            "mock1",
            100,
            true,
            Some("scope1".into()),
        ));
        registry.add_mock(create_test_mock_with_scope(
            "mock2",
            200,
            true,
            Some("scope1".into()),
        ));
        registry.add_mock(create_test_mock("mock3", 150, true)); // No scope

        let scope_mocks = registry.get_mocks_by_scope("scope1");
        assert_eq!(scope_mocks.len(), 2);
        assert!(scope_mocks.iter().any(|m| m.id == "mock1"));
        assert!(scope_mocks.iter().any(|m| m.id == "mock2"));
    }

    #[test]
    fn test_cleanup_expired_scopes() {
        let registry = MockRegistry::new();

        // Create scope with very short TTL
        registry
            .create_scope("expired".into(), Some(std::time::Duration::from_nanos(1)))
            .unwrap();
        registry.add_mock(create_test_mock_with_scope(
            "mock1",
            100,
            true,
            Some("expired".into()),
        ));

        // Create scope without TTL
        registry.create_scope("permanent".into(), None).unwrap();
        registry.add_mock(create_test_mock_with_scope(
            "mock2",
            200,
            true,
            Some("permanent".into()),
        ));

        assert_eq!(registry.len(), 2);

        // Sleep to ensure expiry
        std::thread::sleep(std::time::Duration::from_millis(10));

        // Cleanup expired scopes
        let cleaned = registry.cleanup_expired_scopes();
        assert_eq!(cleaned, 1);

        // Verify expired scope and its mock are gone
        assert!(!registry.scope_exists("expired"));
        assert!(registry.get_mock("mock1").is_none());

        // Verify permanent scope and its mock remain
        assert!(registry.scope_exists("permanent"));
        assert!(registry.get_mock("mock2").is_some());
        assert_eq!(registry.len(), 1);
    }
}
