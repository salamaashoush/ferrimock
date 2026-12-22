//! Registry-scoped MCP session store, endpoint policy, RAII guards, and dynamic
//! catalog merging.
//!
//! Peer of [`crate::graphql::ApqStore`] and [`crate::core::World`] on
//! [`crate::engine::MockRegistry`]: all `serve: mcp` mounts AND higher-priority
//! `match.mcp` overrides share the exact same [`McpSessionStore`], partitioned
//! by `(normalized_host, path)`.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use dashmap::DashMap;
use lean_string::LeanString;
use parking_lot::{Mutex, RwLock};
use serde_json::Value;
use tokio::sync::{Notify, broadcast, oneshot, watch};
use uuid::Uuid;

use crate::config::mcp::{McpAuthConfig, McpServeOptions, McpSessionsConfig};
use crate::mcp::modern::WaitingCall;
use crate::mcp::protocol::{
    McpPromptDef, McpResourceDef, McpResourceTemplateDef, McpTaskState, McpTaskStatus, McpToolDef,
};
use crate::types::{SseMessage, normalize_host};

const MAX_WAITING_CALLS: usize = 1024;

/// Partition key isolating MCP sessions & policies per `(host, path)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct McpEndpointKey {
    /// Normalized host (`None` for host-agnostic endpoints).
    pub host: Option<LeanString>,
    /// Endpoint path (e.g. `"/mcp"`).
    pub path: LeanString,
}

impl McpEndpointKey {
    #[must_use]
    pub fn new(host: Option<&str>, path: impl Into<LeanString>) -> Self {
        let norm_host = host
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(|h| LeanString::from(normalize_host(h).as_ref()));
        Self {
            host: norm_host,
            path: path.into(),
        }
    }

    /// Host-agnostic key for fallback lookup.
    #[must_use]
    pub fn host_agnostic(&self) -> Self {
        Self {
            host: None,
            path: self.path.clone(),
        }
    }
}

/// Bounded ring buffer of session SSE events for `Last-Event-ID` replay.
#[derive(Debug)]
pub struct EventRingBuffer {
    capacity: usize,
    entries: VecDeque<(u64, SseMessage)>,
}

impl EventRingBuffer {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            entries: VecDeque::with_capacity(cap),
        }
    }

    pub fn push(&mut self, seq: u64, msg: SseMessage) {
        if self.entries.len() >= self.capacity {
            let _ = self.entries.pop_front();
        }
        self.entries.push_back((seq, msg));
    }

    /// Return every buffered event strictly after numeric sequence `last_seq`.
    #[must_use]
    pub fn events_since(&self, last_seq: u64) -> Vec<(u64, SseMessage)> {
        self.entries
            .iter()
            .filter(|(seq, _)| *seq > last_seq)
            .cloned()
            .collect()
    }

    /// Return every buffered event strictly after `last_event_id`.
    #[must_use]
    pub fn events_after(&self, last_event_id: &str) -> Vec<(u64, SseMessage)> {
        let trimmed = last_event_id.trim();
        if let Ok(last_seq) = trimmed.parse::<u64>() {
            return self.events_since(last_seq);
        }
        if let Some(pos) = self
            .entries
            .iter()
            .position(|(_, msg)| msg.id.as_deref() == Some(trimmed))
        {
            return self.entries.iter().skip(pos + 1).cloned().collect();
        }
        Vec::new()
    }
}

/// Error returned when cancelling an MCP task fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpTaskCancelError {
    /// No task exists with the given ID.
    NotFound,
    /// Task is already in a terminal state (`Completed`, `Failed`, or `Cancelled`).
    AlreadyTerminal(McpTaskStatus),
}

/// Per-session store of MCP 2025-11-25 asynchronous tasks (`tasks/*`).
#[derive(Debug, Default)]
pub struct McpTaskStore {
    tasks: DashMap<String, McpTaskState>,
}

impl McpTaskStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, task: McpTaskState) {
        self.tasks.insert(task.task_id.clone(), task);
    }

    #[must_use]
    pub fn get(&self, task_id: &str) -> Option<McpTaskState> {
        self.tasks.get(task_id).map(|e| e.value().clone())
    }

    #[must_use]
    pub fn list(&self) -> Vec<McpTaskState> {
        let mut out: Vec<McpTaskState> = self.tasks.iter().map(|e| e.value().clone()).collect();
        out.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        out
    }

    /// Cancel a non-terminal task (`Working` or `InputRequired`).
    ///
    /// Terminal tasks (`Completed`, `Failed`, `Cancelled`) are immutable and
    /// return `Err(McpTaskCancelError::AlreadyTerminal(status))`.
    pub fn cancel(&self, task_id: &str) -> Result<McpTaskState, McpTaskCancelError> {
        let mut entry = self
            .tasks
            .get_mut(task_id)
            .ok_or(McpTaskCancelError::NotFound)?;
        if entry.status.is_terminal() {
            return Err(McpTaskCancelError::AlreadyTerminal(entry.status));
        }
        entry.status = McpTaskStatus::Cancelled;
        entry.last_updated_at = jiff::Timestamp::now().to_string();
        Ok(entry.value().clone())
    }
}

/// Live state for a single MCP session (`Mcp-Session-Id`).
pub struct McpSession {
    pub id: String,
    pub protocol_version: RwLock<String>,
    pub next_event_id: AtomicU64,
    pub next_server_req_id: AtomicU64,
    pub event_ring: Mutex<EventRingBuffer>,
    pub broadcast_tx: broadcast::Sender<(u64, SseMessage)>,
    pub pending_requests: DashMap<String, oneshot::Sender<Value>>,
    pub subscriptions: DashMap<String, ()>,
    pub tasks: McpTaskStore,
    pub initialized: AtomicBool,
    pub closed: AtomicBool,
    pub close_notify: Notify,
}

impl McpSession {
    #[must_use]
    pub fn new(id: String, protocol_version: String, buffer_size: usize) -> Self {
        let (broadcast_tx, _) = broadcast::channel(buffer_size.max(32));
        Self {
            id,
            protocol_version: RwLock::new(protocol_version),
            next_event_id: AtomicU64::new(0),
            next_server_req_id: AtomicU64::new(1),
            event_ring: Mutex::new(EventRingBuffer::new(buffer_size)),
            broadcast_tx,
            pending_requests: DashMap::new(),
            subscriptions: DashMap::new(),
            tasks: McpTaskStore::new(),
            initialized: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            close_notify: Notify::new(),
        }
    }

    /// Whether the client has sent `notifications/initialized` for this session.
    #[must_use]
    pub fn is_initialized(&self) -> bool {
        self.initialized.load(Ordering::Acquire)
    }

    /// Record that the client completed the `notifications/initialized` handshake.
    pub fn mark_initialized(&self) {
        self.initialized.store(true, Ordering::Release);
    }

    /// Return all buffered SSE events strictly after `last_seq`.
    #[must_use]
    pub fn events_since(&self, last_seq: u64) -> Vec<(u64, SseMessage)> {
        self.event_ring.lock().events_since(last_seq)
    }

    /// Record an event with a monotonic id, store it in the replay ring, and
    /// broadcast it to any live `GET` SSE subscribers.
    ///
    /// Holds `event_ring` across ID allocation, ring push, and non-blocking
    /// broadcast send so sequence IDs are strictly monotonic in both the ring
    /// and the broadcast channel under concurrent publishers.
    pub fn record_and_broadcast(&self, mut msg: SseMessage) -> SseMessage {
        let mut ring = self.event_ring.lock();
        let seq = self.next_event_id.fetch_add(1, Ordering::SeqCst) + 1;
        msg.id = Some(seq.to_string());
        ring.push(seq, msg.clone());
        let _ = self.broadcast_tx.send((seq, msg.clone()));
        msg
    }

    #[must_use]
    pub fn next_server_request_id(&self, prefix: &str) -> String {
        let n = self.next_server_req_id.fetch_add(1, Ordering::SeqCst);
        format!("{prefix}-{n}")
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.close_notify.notify_waiters();
        let keys: Vec<String> = self
            .pending_requests
            .iter()
            .map(|e| e.key().clone())
            .collect();
        for key in keys {
            let _ = self.pending_requests.remove(&key);
        }
    }
}

/// Active endpoint policy installed by a `serve: mcp` mount (or default standalone policy).
#[derive(Debug, Clone)]
pub struct McpEndpointPolicy {
    pub server_name: String,
    pub server_version: String,
    pub protocol_version: Option<String>,
    pub instructions: Option<String>,
    pub sessions: McpSessionsConfig,
    pub auth: Option<McpAuthConfig>,
    pub page_size: Option<usize>,
    pub allowed_origins: Vec<String>,
    pub validate_strict: bool,
    pub base_tools: Vec<McpToolDef>,
    pub base_resources: Vec<McpResourceDef>,
    pub base_resource_templates: Vec<McpResourceTemplateDef>,
    pub base_prompts: Vec<McpPromptDef>,
}

impl Default for McpEndpointPolicy {
    fn default() -> Self {
        Self {
            server_name: "ferrimock-mcp".to_string(),
            server_version: "1.0.0".to_string(),
            protocol_version: None,
            instructions: None,
            // Permissive default for standalone `match.mcp` without `serve: mcp`
            sessions: McpSessionsConfig {
                enabled: true,
                required: false,
                event_buffer_size: 256,
            },
            auth: None,
            page_size: None,
            allowed_origins: Vec::new(),
            validate_strict: false,
            base_tools: Vec::new(),
            base_resources: Vec::new(),
            base_resource_templates: Vec::new(),
            base_prompts: Vec::new(),
        }
    }
}

impl McpEndpointPolicy {
    #[must_use]
    pub fn from_serve_options(opts: &McpServeOptions, validate_strict: bool) -> Self {
        Self {
            server_name: opts.server_name.clone(),
            server_version: opts.server_version.clone(),
            protocol_version: opts.protocol_version.clone(),
            instructions: opts.instructions.clone(),
            sessions: opts.sessions.clone(),
            auth: opts.auth.clone(),
            page_size: opts.page_size,
            allowed_origins: opts.allowed_origins.clone(),
            validate_strict,
            base_tools: opts.tools.iter().map(McpToolDef::from).collect(),
            base_resources: opts.resources.iter().map(McpResourceDef::from).collect(),
            base_resource_templates: opts
                .resource_templates
                .iter()
                .map(McpResourceTemplateDef::from)
                .collect(),
            base_prompts: opts.prompts.iter().map(McpPromptDef::from).collect(),
        }
    }
}

/// Dynamic capability entries contributed by a higher-priority `match.mcp` mock
/// so `tools/list`, `resources/list`, `resources/templates/list`, and
/// `prompts/list` automatically reflect registered overrides.
#[derive(Debug, Clone, Default)]
pub struct McpCatalogContribution {
    pub mock_id: LeanString,
    pub tools: Vec<McpToolDef>,
    pub resources: Vec<McpResourceDef>,
    pub resource_templates: Vec<McpResourceTemplateDef>,
    pub prompts: Vec<McpPromptDef>,
}

impl McpCatalogContribution {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
            && self.resources.is_empty()
            && self.resource_templates.is_empty()
            && self.prompts.is_empty()
    }
}

struct McpEndpointBucket {
    sessions: DashMap<String, Arc<McpSession>>,
    policy: RwLock<Option<(u64, Arc<McpEndpointPolicy>)>>,
    contributions: DashMap<u64, McpCatalogContribution>,
}

impl Default for McpEndpointBucket {
    fn default() -> Self {
        Self {
            sessions: DashMap::new(),
            policy: RwLock::new(None),
            contributions: DashMap::new(),
        }
    }
}

/// RAII guard for an installed [`McpEndpointPolicy`].
///
/// Dropping this guard (e.g., when a `serve: mcp` mock is removed or hot-reloaded)
/// clears the policy only if it still owns the current generation.
pub struct McpEndpointGuard {
    store: Arc<McpSessionStore>,
    key: McpEndpointKey,
    generation: u64,
}

impl Drop for McpEndpointGuard {
    fn drop(&mut self) {
        if let Some(bucket) = self.store.endpoints.get(&self.key) {
            let mut slot = bucket.policy.write();
            if slot
                .as_ref()
                .is_some_and(|(cur_gen, _)| *cur_gen == self.generation)
            {
                *slot = None;
            }
        }
        self.store.catalog_changed.send_replace(());
    }
}

/// RAII guard for a dynamic catalog contribution registered by a `match.mcp` mock.
///
/// Dropping this guard removes the mock's entries from `*/list` automatically.
pub struct McpCatalogContributor {
    store: Arc<McpSessionStore>,
    key: McpEndpointKey,
    contribution_id: u64,
}

impl Drop for McpCatalogContributor {
    fn drop(&mut self) {
        if let Some(bucket) = self.store.endpoints.get(&self.key) {
            let _ = bucket.contributions.remove(&self.contribution_id);
        }
        self.store.catalog_changed.send_replace(());
    }
}

/// Registry-scoped store of live MCP sessions, active endpoint policies, and
/// dynamically merged capability catalogs.
pub struct McpSessionStore {
    endpoints: DashMap<McpEndpointKey, Arc<McpEndpointBucket>>,
    next_id: AtomicU64,
    default_policy: Arc<McpEndpointPolicy>,
    /// Calls that asked their client for input, oldest first.
    waiting: Mutex<VecDeque<(String, WaitingCall)>>,
    catalog_changed: watch::Sender<()>,
}

impl Default for McpSessionStore {
    fn default() -> Self {
        Self::new()
    }
}

impl McpSessionStore {
    #[must_use]
    pub fn new() -> Self {
        Self {
            endpoints: DashMap::new(),
            next_id: AtomicU64::new(1),
            default_policy: Arc::new(McpEndpointPolicy::default()),
            waiting: Mutex::new(VecDeque::new()),
            catalog_changed: watch::Sender::new(()),
        }
    }

    fn bucket_or_create(&self, key: &McpEndpointKey) -> Arc<McpEndpointBucket> {
        if let Some(existing) = self.endpoints.get(key) {
            return Arc::clone(existing.value());
        }
        Arc::clone(
            self.endpoints
                .entry(key.clone())
                .or_insert_with(|| Arc::new(McpEndpointBucket::default()))
                .value(),
        )
    }

    fn lookup_bucket(&self, host: Option<&str>, path: &str) -> Option<Arc<McpEndpointBucket>> {
        let exact_key = McpEndpointKey::new(host, path);
        if let Some(b) = self.endpoints.get(&exact_key) {
            return Some(Arc::clone(b.value()));
        }
        if exact_key.host.is_some() {
            let any_host = exact_key.host_agnostic();
            if let Some(b) = self.endpoints.get(&any_host) {
                return Some(Arc::clone(b.value()));
            }
        }
        None
    }

    /// Install an endpoint policy for `key`, returning an RAII [`McpEndpointGuard`].
    #[must_use]
    pub fn register_policy(
        self: &Arc<Self>,
        key: McpEndpointKey,
        policy: McpEndpointPolicy,
    ) -> McpEndpointGuard {
        let generation = self.next_id.fetch_add(1, Ordering::SeqCst);
        let bucket = self.bucket_or_create(&key);
        *bucket.policy.write() = Some((generation, Arc::new(policy)));
        self.catalog_changed.send_replace(());
        McpEndpointGuard {
            store: Arc::clone(self),
            key,
            generation,
        }
    }

    /// Register dynamic catalog entries from a higher-priority `match.mcp` mock.
    #[must_use]
    pub fn register_catalog(
        self: &Arc<Self>,
        key: McpEndpointKey,
        contribution: McpCatalogContribution,
    ) -> McpCatalogContributor {
        let contribution_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let bucket = self.bucket_or_create(&key);
        bucket.contributions.insert(contribution_id, contribution);
        self.catalog_changed.send_replace(());
        McpCatalogContributor {
            store: Arc::clone(self),
            key,
            contribution_id,
        }
    }

    /// Resolve active policy for `(host, path)` (host-specific beats host-agnostic,
    /// falling back to the permissive standalone policy).
    #[must_use]
    pub fn policy_for(&self, host: Option<&str>, path: &str) -> Arc<McpEndpointPolicy> {
        let exact_key = McpEndpointKey::new(host, path);
        if let Some(b) = self.endpoints.get(&exact_key)
            && let Some((_, policy)) = b.policy.read().as_ref()
        {
            return Arc::clone(policy);
        }
        if exact_key.host.is_some()
            && let Some(b) = self.endpoints.get(&exact_key.host_agnostic())
            && let Some((_, policy)) = b.policy.read().as_ref()
        {
            return Arc::clone(policy);
        }
        Arc::clone(&self.default_policy)
    }

    /// Whether an endpoint with a handler of its own answers at `(host, path)`.
    #[must_use]
    pub fn is_mounted(&self, host: Option<&str>, path: &str) -> bool {
        self.matching_buckets(host, path)
            .iter()
            .any(|bucket| bucket.policy.read().is_some())
    }

    /// Wakes whenever a tool, resource or prompt may have come or gone.
    #[must_use]
    pub fn catalog_changes(&self) -> watch::Receiver<()> {
        self.catalog_changed.subscribe()
    }

    /// Keep a call until its client answers. Clients are free not to, so the
    /// oldest one goes when there are too many.
    pub(crate) fn wait_for_input(&self, state: String, call: WaitingCall) {
        let mut waiting = self.waiting.lock();
        if waiting.len() >= MAX_WAITING_CALLS {
            waiting.pop_front();
        }
        waiting.push_back((state, call));
    }

    pub(crate) fn take_waiting(&self, state: &str) -> Option<WaitingCall> {
        let mut waiting = self.waiting.lock();
        let at = waiting.iter().position(|(known, _)| known == state)?;
        waiting.remove(at).map(|(_, call)| call)
    }

    /// Whether an endpoint at `path` was mounted for exactly this host.
    #[must_use]
    pub fn is_mounted_for_host(&self, host: Option<&str>, path: &str) -> bool {
        let key = McpEndpointKey::new(host, path);
        key.host.is_some()
            && self
                .endpoints
                .get(&key)
                .is_some_and(|b| b.policy.read().is_some() || !b.contributions.is_empty())
    }

    /// Create and store a new MCP session under `(host, path)`.
    #[must_use]
    pub fn create_session(
        &self,
        host: Option<&str>,
        path: &str,
        protocol_version: String,
    ) -> Arc<McpSession> {
        let policy = self.policy_for(host, path);
        let target_key = self.resolve_session_key(host, path);
        let bucket = self.bucket_or_create(&target_key);
        let sid = Uuid::new_v4().to_string();
        let session = Arc::new(McpSession::new(
            sid.clone(),
            protocol_version,
            policy.sessions.event_buffer_size,
        ));
        bucket.sessions.insert(sid, Arc::clone(&session));
        session
    }

    /// Look up an existing session by `session_id`.
    #[must_use]
    pub fn get_session(
        &self,
        host: Option<&str>,
        path: &str,
        session_id: &str,
    ) -> Option<Arc<McpSession>> {
        let exact_key = McpEndpointKey::new(host, path);
        if let Some(b) = self.endpoints.get(&exact_key)
            && let Some(s) = b.sessions.get(session_id)
        {
            return Some(Arc::clone(s.value()));
        }
        if exact_key.host.is_some()
            && let Some(b) = self.endpoints.get(&exact_key.host_agnostic())
            && let Some(s) = b.sessions.get(session_id)
        {
            return Some(Arc::clone(s.value()));
        }
        None
    }

    /// Remove and return a session by `session_id` (used on `DELETE /mcp`).
    #[must_use]
    pub fn remove_session(
        &self,
        host: Option<&str>,
        path: &str,
        session_id: &str,
    ) -> Option<Arc<McpSession>> {
        let exact_key = McpEndpointKey::new(host, path);
        if let Some(b) = self.endpoints.get(&exact_key)
            && let Some((_, s)) = b.sessions.remove(session_id)
        {
            return Some(s);
        }
        if exact_key.host.is_some()
            && let Some(b) = self.endpoints.get(&exact_key.host_agnostic())
            && let Some((_, s)) = b.sessions.remove(session_id)
        {
            return Some(s);
        }
        None
    }

    /// Merge base `serve: mcp` tools with dynamic `match.mcp` catalog contributions.
    ///
    /// Overrides with the same tool name enrich/replace metadata; new tools are appended.
    #[must_use]
    pub fn merged_tools(&self, host: Option<&str>, path: &str) -> Vec<McpToolDef> {
        let policy = self.policy_for(host, path);
        let mut out = policy.base_tools.clone();
        for bucket in self.matching_buckets(host, path) {
            let mut contribs: Vec<(u64, McpCatalogContribution)> = bucket
                .contributions
                .iter()
                .map(|e| (*e.key(), e.value().clone()))
                .collect();
            contribs.sort_by_key(|(id, _)| *id);
            for (_, contrib) in contribs {
                for tool in contrib.tools {
                    if let Some(existing) = out.iter_mut().find(|t| t.name == tool.name) {
                        if tool.title.is_some() {
                            existing.title = tool.title;
                        }
                        if tool.description.is_some() {
                            existing.description = tool.description;
                        }
                        if tool.output_schema.is_some() {
                            existing.output_schema = tool.output_schema;
                        }
                        if tool.annotations.is_some() {
                            existing.annotations = tool.annotations;
                        }
                        if tool.execution.is_some() {
                            existing.execution = tool.execution;
                        }
                        // Only replace input_schema if the override provided a non-empty properties schema
                        if tool
                            .input_schema
                            .get("properties")
                            .and_then(Value::as_object)
                            .is_some_and(|p| !p.is_empty())
                        {
                            existing.input_schema = tool.input_schema;
                        }
                    } else {
                        out.push(tool);
                    }
                }
            }
        }
        out
    }

    /// Look up the effective `inputSchema` for a tool (checking merged catalog).
    #[must_use]
    pub fn tool_input_schema(
        &self,
        host: Option<&str>,
        path: &str,
        tool_name: &str,
    ) -> Option<Value> {
        self.merged_tools(host, path)
            .into_iter()
            .find(|t| t.name == tool_name)
            .map(|t| t.input_schema)
    }

    /// Merge base resources with dynamic `match.mcp` contributions.
    #[must_use]
    pub fn merged_resources(&self, host: Option<&str>, path: &str) -> Vec<McpResourceDef> {
        let policy = self.policy_for(host, path);
        let mut out = policy.base_resources.clone();
        for bucket in self.matching_buckets(host, path) {
            let mut contribs: Vec<(u64, McpCatalogContribution)> = bucket
                .contributions
                .iter()
                .map(|e| (*e.key(), e.value().clone()))
                .collect();
            contribs.sort_by_key(|(id, _)| *id);
            for (_, contrib) in contribs {
                for res in contrib.resources {
                    if let Some(existing) = out.iter_mut().find(|r| r.uri == res.uri) {
                        if res.description.is_some() {
                            existing.description = res.description;
                        }
                        if res.mime_type.is_some() {
                            existing.mime_type = res.mime_type;
                        }
                    } else {
                        out.push(res);
                    }
                }
            }
        }
        out
    }

    /// Merge base resource URI templates with dynamic `match.mcp` contributions.
    #[must_use]
    pub fn merged_resource_templates(
        &self,
        host: Option<&str>,
        path: &str,
    ) -> Vec<McpResourceTemplateDef> {
        let policy = self.policy_for(host, path);
        let mut out = policy.base_resource_templates.clone();
        for bucket in self.matching_buckets(host, path) {
            let mut contribs: Vec<(u64, McpCatalogContribution)> = bucket
                .contributions
                .iter()
                .map(|e| (*e.key(), e.value().clone()))
                .collect();
            contribs.sort_by_key(|(id, _)| *id);
            for (_, contrib) in contribs {
                for tmpl in contrib.resource_templates {
                    if let Some(existing) =
                        out.iter_mut().find(|t| t.uri_template == tmpl.uri_template)
                    {
                        if tmpl.description.is_some() {
                            existing.description = tmpl.description;
                        }
                        if tmpl.mime_type.is_some() {
                            existing.mime_type = tmpl.mime_type;
                        }
                    } else {
                        out.push(tmpl);
                    }
                }
            }
        }
        out
    }

    /// Merge base prompts with dynamic `match.mcp` contributions.
    #[must_use]
    pub fn merged_prompts(&self, host: Option<&str>, path: &str) -> Vec<McpPromptDef> {
        let policy = self.policy_for(host, path);
        let mut out = policy.base_prompts.clone();
        for bucket in self.matching_buckets(host, path) {
            let mut contribs: Vec<(u64, McpCatalogContribution)> = bucket
                .contributions
                .iter()
                .map(|e| (*e.key(), e.value().clone()))
                .collect();
            contribs.sort_by_key(|(id, _)| *id);
            for (_, contrib) in contribs {
                for prompt in contrib.prompts {
                    if let Some(existing) = out.iter_mut().find(|p| p.name == prompt.name) {
                        if prompt.description.is_some() {
                            existing.description = prompt.description;
                        }
                        if !prompt.arguments.is_empty() {
                            existing.arguments = prompt.arguments;
                        }
                    } else {
                        out.push(prompt);
                    }
                }
            }
        }
        out
    }

    /// Close all live MCP sessions and clear all endpoint state (called by `MockRegistry::clear`).
    pub fn clear(&self) {
        for entry in &self.endpoints {
            for sess in &entry.value().sessions {
                sess.value().close();
            }
            entry.value().sessions.clear();
            *entry.value().policy.write() = None;
            entry.value().contributions.clear();
        }
        self.endpoints.clear();
        self.waiting.lock().clear();
        self.catalog_changed.send_replace(());
    }

    fn resolve_session_key(&self, host: Option<&str>, path: &str) -> McpEndpointKey {
        let exact_key = McpEndpointKey::new(host, path);
        if let Some(b) = self.endpoints.get(&exact_key)
            && b.policy.read().is_some()
        {
            return exact_key;
        }
        let any_host = exact_key.host_agnostic();
        if let Some(b) = self.endpoints.get(&any_host)
            && b.policy.read().is_some()
        {
            return any_host;
        }
        if self.lookup_bucket(host, path).is_some() {
            return exact_key;
        }
        any_host
    }

    fn matching_buckets(&self, host: Option<&str>, path: &str) -> Vec<Arc<McpEndpointBucket>> {
        let exact_key = McpEndpointKey::new(host, path);
        let mut out = Vec::new();
        if exact_key.host.is_some() {
            let any_host = exact_key.host_agnostic();
            if let Some(b) = self.endpoints.get(&any_host) {
                out.push(Arc::clone(b.value()));
            }
        }
        if let Some(b) = self.endpoints.get(&exact_key) {
            out.push(Arc::clone(b.value()));
        }
        out
    }
}
