//! Request/response recording and playback system

use super::filters;
use super::formats;
use super::har;
use super::mocks::{mocks_of, write_files};
use super::redact;
use super::session;
use super::store::Store;

// Re-export public types
pub use super::types::{RecordedInteraction, RecordedSseEvent, RecordingSession};
pub use filters::RecordingFilterOptions;
pub use formats::RecordingFormat;

use super::types::{RecordedRequest, RecordedResponse};
use crate::Result;
use crate::config::MockCollectionConfig;
use bytes::Bytes;
use http::{HeaderMap, Method, StatusCode};
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Notify;
use uuid::Uuid;

/// One request and its answer, as they went over the wire.
#[derive(Debug, Clone, Default)]
pub struct Exchange {
    pub method: Method,
    /// Whom it was sent to, such as `https://api.example.com`, where that is known.
    pub origin: Option<String>,
    pub path: String,
    pub query: Option<String>,
    pub request_headers: HeaderMap,
    pub request_body: Option<Bytes>,
    pub status: StatusCode,
    pub response_headers: HeaderMap,
    pub response_body: Bytes,
    /// The events of an answer that was a stream of them.
    pub sse_events: Option<Vec<RecordedSseEvent>>,
    pub duration: Duration,
}

/// Mock recorder for capturing requests and responses
///
/// What it is given it keeps in a journal next to the file it is to write, which is
/// written at the end. A process that is killed leaves the journal behind, and
/// [`load_interactions`](super::load_interactions) reads that as well.
pub struct MockRecorder {
    session_id: String,
    session_name: String,
    storage_dir: PathBuf,
    format: RecordingFormat,
    /// The file that is written to, by its own name, and whether what is in it stays.
    target: Option<(PathBuf, bool)>,
    store: Arc<Store>,
    file_path: Arc<parking_lot::Mutex<Option<PathBuf>>>,
    filter_options: Arc<RecordingFilterOptions>,
    /// The last interactions, for the export that an error sets off.
    context: Arc<parking_lot::Mutex<VecDeque<RecordedInteraction>>>,
    /// What was handed over and is not kept yet.
    pending: Arc<Pending>,
}

#[derive(Default)]
struct Pending {
    count: AtomicUsize,
    done: Notify,
}

struct PendingOne(Arc<Pending>);

impl Pending {
    fn begin(self: &Arc<Self>) -> PendingOne {
        self.count.fetch_add(1, Ordering::AcqRel);
        PendingOne(Arc::clone(self))
    }

    async fn settled(&self) {
        loop {
            let done = self.done.notified();
            tokio::pin!(done);
            done.as_mut().enable();
            if self.count.load(Ordering::Acquire) == 0 {
                return;
            }
            done.await;
        }
    }
}

impl Drop for PendingOne {
    fn drop(&mut self) {
        if self.0.count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.done.notify_waiters();
        }
    }
}

impl MockRecorder {
    /// Create a new mock recorder
    pub fn new(session_name: impl Into<String>, storage_dir: impl Into<PathBuf>) -> Self {
        Self::with_format(session_name, storage_dir, RecordingFormat::Json)
    }

    /// Create a new mock recorder with a specific format
    pub fn with_format(
        session_name: impl Into<String>,
        storage_dir: impl Into<PathBuf>,
        format: RecordingFormat,
    ) -> Self {
        Self::with_filters(
            session_name,
            storage_dir,
            format,
            RecordingFilterOptions::default(),
        )
    }

    /// Create a new mock recorder with filter options
    pub fn with_filters(
        session_name: impl Into<String>,
        storage_dir: impl Into<PathBuf>,
        format: RecordingFormat,
        filter_options: RecordingFilterOptions,
    ) -> Self {
        Self {
            session_id: Uuid::new_v4().to_string(),
            session_name: session_name.into(),
            storage_dir: storage_dir.into(),
            format,
            target: None,
            store: Arc::new(Store::new()),
            file_path: Arc::default(),
            filter_options: Arc::new(filter_options),
            context: Arc::default(),
            pending: Arc::default(),
        }
    }

    /// A recorder that writes to `file` itself, as a cassette is, instead of to a file of
    /// its own in a folder. With `keep`, what was in it stays and this is added.
    #[must_use]
    pub fn into_file(
        file: &Path,
        keep: bool,
        format: RecordingFormat,
        filter_options: RecordingFilterOptions,
    ) -> Self {
        let name = file.file_stem().map(|name| name.to_string_lossy());
        let folder = file
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        Self {
            target: Some((file.to_path_buf(), keep)),
            ..Self::with_filters(name.unwrap_or_default(), folder, format, filter_options)
        }
    }

    fn file(&self, format: RecordingFormat) -> PathBuf {
        if let Some((file, _)) = &self.target {
            return file.clone();
        }
        // A name is one, whatever is in it.
        let name: String = self
            .session_name
            .chars()
            .map(|c| {
                if matches!(c, ' ' | '/' | '\\' | ':') {
                    '-'
                } else {
                    c
                }
            })
            .collect();
        let id = self.session_id.split('-').next().unwrap_or_default();
        self.storage_dir
            .join(format!("{name}-{id}.{}", format.extension()))
    }

    /// Initialize the recording file (call when starting recording session)
    ///
    /// The file is there from then on, as a recording of nothing.
    pub async fn init_file(&self) -> Result<PathBuf> {
        tokio::fs::create_dir_all(&self.storage_dir).await?;
        let path = self.file(self.format);
        if self.target.is_none() {
            self.write(&path, self.format, &[]).await?;
        }
        self.store.journal(&path)?;
        *self.file_path.lock() = Some(path.clone());
        Ok(path)
    }

    /// Finalize the recording file (call when ending recording session)
    pub async fn finalize_file(&self) -> Result<()> {
        let Some(path) = self.file_path.lock().clone() else {
            return Ok(());
        };
        self.pending.settled().await;
        let interactions = self.store.all()?;
        self.write(&path, self.format, &interactions).await?;
        self.store.close()
    }

    /// Write a recording of these to `path`: whole or not at all.
    async fn write(
        &self,
        path: &Path,
        format: RecordingFormat,
        interactions: &[RecordedInteraction],
    ) -> Result<()> {
        let is_kept = self.target.as_ref().is_some_and(|(_, keep)| *keep) && path.exists();
        let content = match format {
            RecordingFormat::Har => {
                let known = if is_kept {
                    let known = tokio::fs::read_to_string(path).await?;
                    let mut known: serde_json::Value = serde_json::from_str(&known)?;
                    match known
                        .pointer_mut("/log/entries")
                        .map(serde_json::Value::take)
                    {
                        Some(serde_json::Value::Array(entries)) => entries,
                        _ => Vec::new(),
                    }
                } else {
                    Vec::new()
                };
                serde_json::to_string_pretty(&self.har_log(known, interactions)?)?
            }
            format => {
                let mut known = if is_kept {
                    MockCollectionConfig::from_file(path.to_path_buf()).await?
                } else {
                    self.empty_collection()
                };
                let prefix = self.id_prefix();
                let first = known
                    .mocks
                    .iter()
                    .filter_map(|mock| mock.id.strip_prefix(prefix.as_str())?.parse::<usize>().ok())
                    .max()
                    .unwrap_or(0)
                    + 1;
                let strip_delay = self.filter_options.strip_delay;
                let (mocks, files) = mocks_of(interactions, &prefix, first, strip_delay, None);
                write_files(&self.storage_dir, &files).await?;
                known.mocks.extend(mocks);
                match format {
                    RecordingFormat::Yaml => crate::yaml::to_string(&known)?,
                    _ => serde_json::to_string_pretty(&known)?,
                }
            }
        };
        let mut unfinished = path.as_os_str().to_owned();
        unfinished.push(".tmp");
        tokio::fs::write(&unfinished, content).await?;
        tokio::fs::rename(&unfinished, path).await?;
        Ok(())
    }

    /// Whether the exchange is one that is asked for.
    fn is_wanted(&self, path: &str, status: StatusCode, duration: Duration) -> bool {
        let wanted = &self.filter_options;
        let is_error = status.is_client_error() || status.is_server_error();
        wanted
            .filter_url
            .as_ref()
            .is_none_or(|url| url.is_match(path))
            && !wanted.exclude_patterns.iter().any(|url| url.is_match(path))
            && (!wanted.capture_errors_only || is_error)
            && (wanted.capture_errors_only || !wanted.capture_success_only || status.is_success())
            && wanted.min_duration.is_none_or(|least| duration >= least)
    }

    /// Record a request/response interaction
    #[allow(clippy::too_many_arguments)]
    // A host awaits it, as it did when this wrote the file itself.
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl)]
    pub async fn record(
        &self,
        method: &Method,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        request_body: Option<&Bytes>,
        status: StatusCode,
        response_headers: &HeaderMap,
        response_body: &Bytes,
        duration: Duration,
    ) -> Result<String> {
        self.record_exchange(Exchange {
            method: method.clone(),
            origin: None,
            path: uri.to_owned(),
            query: query.map(str::to_owned),
            request_headers: headers.clone(),
            request_body: request_body.cloned(),
            status,
            response_headers: response_headers.clone(),
            response_body: response_body.clone(),
            sse_events: None,
            duration,
        })
    }

    /// Record a `text/event-stream` (SSE) request/response interaction with its
    /// parsed events and raw wire bytes.
    #[allow(clippy::too_many_arguments)]
    // A host awaits it, as it did when this wrote the file itself.
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl)]
    pub async fn record_sse(
        &self,
        method: &Method,
        uri: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        request_body: Option<&Bytes>,
        status: StatusCode,
        response_headers: &HeaderMap,
        raw_body: &Bytes,
        sse_events: Vec<RecordedSseEvent>,
        duration: Duration,
    ) -> Result<String> {
        self.record_exchange(Exchange {
            method: method.clone(),
            origin: None,
            path: uri.to_owned(),
            query: query.map(str::to_owned),
            request_headers: headers.clone(),
            request_body: request_body.cloned(),
            status,
            response_headers: response_headers.clone(),
            response_body: raw_body.clone(),
            sse_events: (!sse_events.is_empty()).then_some(sse_events),
            duration,
        })
    }

    /// Record `exchange` off the thread that answers a client. A recording that ends waits
    /// for it, from this call on.
    pub fn record_soon(self: &Arc<Self>, exchange: Exchange) {
        let pending = self.pending.begin();
        let recorder = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let (method, path) = (exchange.method.clone(), exchange.path.clone());
            if let Err(error) = recorder.record_exchange(exchange) {
                tracing::warn!("recording {method} {path} failed: {error}");
            }
            drop(pending);
        });
    }

    /// Record an exchange, and answer with its id, which is empty if it is not one that is
    /// asked for.
    ///
    /// # Errors
    ///
    /// When the journal cannot be written.
    pub fn record_exchange(&self, exchange: Exchange) -> Result<String> {
        if !self.is_wanted(&exchange.path, exchange.status, exchange.duration) {
            return Ok(String::new());
        }
        let id = Uuid::new_v4().to_string();
        let is_error = exchange.status.is_client_error() || exchange.status.is_server_error();
        let mut interaction = interaction_of(id.clone(), exchange);
        if self.filter_options.redact {
            redact::redact(&mut interaction);
        }
        self.note_context(&interaction, is_error);
        self.store.append(interaction)?;
        Ok(id)
    }

    /// Keep it for an error that may come, or export what came before this one.
    fn note_context(&self, interaction: &RecordedInteraction, is_error: bool) {
        let most = self.filter_options.error_context_requests;
        if !self.filter_options.auto_export_on_error || most == 0 {
            return;
        }
        let mut context = self.context.lock();
        if context.len() >= most {
            context.pop_front();
        }
        context.push_back(interaction.clone());
        if !is_error {
            return;
        }
        let interactions: Vec<RecordedInteraction> = context.drain(..).collect();
        drop(context);
        tracing::warn!(
            "Error detected (status {}), auto-exporting recording with context",
            interaction.response.status
        );
        let export = Self::with_filters(
            session::create_export_session_name(&self.session_name),
            &self.storage_dir,
            self.format,
            (*self.filter_options).clone(),
        );
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let pending = self.pending.begin();
        runtime.spawn(async move {
            let path = export.file(export.format);
            let written = match tokio::fs::create_dir_all(&export.storage_dir).await {
                Ok(()) => export.write(&path, export.format, &interactions).await,
                Err(error) => Err(error.into()),
            };
            if let Err(error) = written {
                tracing::error!("Failed to auto-export error context: {error}");
            }
            drop(pending);
        });
    }

    /// Detect if a request is GraphQL and extract operation details
    pub(super) fn detect_graphql_request(
        uri: &str,
        method: &str,
        request_body: Option<&str>,
    ) -> Option<crate::config::GraphQLMatchConfig> {
        use crate::config::GraphQLMatchConfig;
        use crate::config::matcher::IntrospectionMatchConfig;
        use rustc_hash::FxHashMap;

        // 1. Check if it's a GraphQL endpoint (POST to /graphql or similar)
        if method != "POST" || !uri.to_lowercase().contains("graphql") {
            return None;
        }

        // 2. Parse request body as JSON
        let request_body = request_body?;
        let body_json: serde_json::Value = serde_json::from_str(request_body).ok()?;

        // 3. Check if it has a "query" field (required for GraphQL)
        let query = body_json.get("query")?.as_str()?;

        // 4. Extract operation name (optional)
        let operation_name = body_json
            .get("operationName")
            .and_then(|v| v.as_str())
            .map(String::from);

        // 5. Detect operation type from query string
        let query_trimmed = query.trim();
        let operation_type = if query_trimmed.starts_with("query")
            || query_trimmed.starts_with("query ")
        {
            Some("query")
        } else if query_trimmed.starts_with("mutation") || query_trimmed.starts_with("mutation ") {
            Some("mutation")
        } else if query_trimmed.starts_with("subscription")
            || query_trimmed.starts_with("subscription ")
        {
            Some("subscription")
        } else if query_trimmed.contains("__schema") || query_trimmed.contains("__type") {
            // Introspection query without explicit type
            None
        } else {
            // Assume query if no explicit type (GraphQL default)
            Some("query")
        };

        // 6. Check for introspection
        let introspection = if query.contains("__schema") {
            Some(IntrospectionMatchConfig::String("schema".to_string()))
        } else if query.contains("__type") {
            Some(IntrospectionMatchConfig::String("type".to_string()))
        } else {
            None
        };

        // 7. Extract variables (convert to FxHashMap<String, serde_json::Value>)
        let variables = if let Some(vars) = body_json.get("variables").and_then(|v| v.as_object()) {
            vars.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        } else {
            FxHashMap::default()
        };

        // 8. Build GraphQLMatchConfig based on what we found
        if introspection.is_some() {
            // Introspection query
            Some(GraphQLMatchConfig::Structured {
                operation: None,
                query: None,
                mutation: None,
                subscription: None,
                introspection,
                variables,
            })
        } else if let Some(op_name) = operation_name {
            // Has operation name - use structured syntax
            Some(GraphQLMatchConfig::Structured {
                operation: None,
                query: if operation_type == Some("query") {
                    Some(op_name.clone())
                } else {
                    None
                },
                mutation: if operation_type == Some("mutation") {
                    Some(op_name.clone())
                } else {
                    None
                },
                subscription: if operation_type == Some("subscription") {
                    Some(op_name)
                } else {
                    None
                },
                introspection: None,
                variables,
            })
        } else {
            // No operation name - use boolean syntax (match any GraphQL of this type)
            // Any GraphQL operation type gets boolean match syntax
            Some(GraphQLMatchConfig::Boolean(true))
        }
    }

    /// Detect if a request is an MCP JSON-RPC 2.0 invocation and build a structured `match.mcp`.
    #[must_use]
    pub fn detect_mcp_request(
        method: &str,
        request_body: Option<&str>,
    ) -> Option<crate::config::mcp::McpMatchConfig> {
        use crate::config::mcp::{McpMatchConfig, McpMatchStructured};
        use rustc_hash::FxHashMap;
        use serde_json::Value;

        if !method.eq_ignore_ascii_case("POST") {
            return None;
        }
        let body_json: Value = serde_json::from_str(request_body?).ok()?;
        let obj = body_json.as_object()?;
        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return None;
        }
        let rpc_method = obj.get("method").and_then(Value::as_str)?;
        let params = obj.get("params");

        match rpc_method {
            "tools/call" => {
                let tool = params
                    .and_then(|p| p.get("name"))
                    .and_then(Value::as_str)?
                    .to_string();
                let arguments: FxHashMap<String, Value> = params
                    .and_then(|p| p.get("arguments"))
                    .and_then(Value::as_object)
                    .map_or_default(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
                Some(McpMatchConfig::Structured(Box::new(McpMatchStructured {
                    tool: Some(tool),
                    arguments,
                    ..McpMatchStructured::default()
                })))
            }
            "resources/read" => {
                let resource = params
                    .and_then(|p| p.get("uri"))
                    .and_then(Value::as_str)?
                    .to_string();
                Some(McpMatchConfig::Structured(Box::new(McpMatchStructured {
                    resource: Some(resource),
                    ..McpMatchStructured::default()
                })))
            }
            "prompts/get" => {
                let prompt = params
                    .and_then(|p| p.get("name"))
                    .and_then(Value::as_str)?
                    .to_string();
                let arguments: FxHashMap<String, Value> = params
                    .and_then(|p| p.get("arguments"))
                    .and_then(Value::as_object)
                    .map_or_default(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
                Some(McpMatchConfig::Structured(Box::new(McpMatchStructured {
                    prompt: Some(prompt),
                    arguments,
                    ..McpMatchStructured::default()
                })))
            }
            "initialize"
            | "ping"
            | "tools/list"
            | "resources/list"
            | "resources/templates/list"
            | "resources/subscribe"
            | "resources/unsubscribe"
            | "prompts/list"
            | "logging/setLevel"
            | "completion/complete"
            | "tasks/list"
            | "tasks/get"
            | "tasks/result"
            | "tasks/cancel" => Some(McpMatchConfig::Simple(rpc_method.to_string())),
            other if other.starts_with("notifications/") => {
                Some(McpMatchConfig::Simple(other.to_string()))
            }
            _ => None,
        }
    }

    /// Parse recorded MCP JSON or SSE frames into a structured [`crate::config::mcp::McpResponseConfig`].
    pub(super) fn extract_mcp_response_config(
        mcp_match: &crate::config::mcp::McpMatchConfig,
        response_body: &str,
        sse_events: Option<&[RecordedSseEvent]>,
        strip_delay: bool,
    ) -> Option<crate::config::mcp::McpResponseConfig> {
        use crate::config::DurationSpec;
        use crate::config::mcp::{
            McpLogConfig, McpMatchConfig, McpProgressStepConfig, McpResponseConfig,
            McpRpcErrorConfig,
        };
        use serde_json::Value;

        #[derive(Clone, Copy)]
        enum Kind {
            ToolCall,
            ResourceRead,
            PromptGet,
            Lifecycle,
        }

        let kind = match mcp_match {
            McpMatchConfig::Structured(s) if s.tool.is_some() => Kind::ToolCall,
            McpMatchConfig::Structured(s) if s.resource.is_some() => Kind::ResourceRead,
            McpMatchConfig::Structured(s) if s.prompt.is_some() => Kind::PromptGet,
            _ => Kind::Lifecycle,
        };

        let apply_rpc_payload = |cfg: &mut McpResponseConfig, rpc: &Value| -> bool {
            if let Some(err) = rpc.get("error").and_then(Value::as_object) {
                let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("MCP error")
                    .to_string();
                let data = err.get("data").cloned();
                cfg.error = Some(McpRpcErrorConfig {
                    code,
                    message,
                    data,
                });
                return true;
            }

            let Some(res) = rpc.get("result") else {
                return false;
            };

            match kind {
                Kind::ToolCall => {
                    cfg.is_error = res.get("isError").and_then(Value::as_bool).unwrap_or(false);
                    cfg.structured_content = res.get("structuredContent").cloned();
                    if let Some(blocks) = res.get("content").and_then(Value::as_array) {
                        if blocks.len() == 1
                            && let Some(first) = blocks.first()
                            && first.as_object().is_some_and(|o| o.len() == 2)
                            && first.get("type").and_then(Value::as_str) == Some("text")
                            && let Some(text) = first.get("text").and_then(Value::as_str)
                        {
                            cfg.text = Some(text.to_string());
                        } else if !blocks.is_empty() {
                            cfg.content = Some(blocks.clone());
                        }
                    }
                }
                Kind::ResourceRead => {
                    if let Some(item) = res
                        .get("contents")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                    {
                        cfg.uri = item.get("uri").and_then(Value::as_str).map(str::to_string);
                        cfg.mime_type = item
                            .get("mimeType")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        cfg.resource_text =
                            item.get("text").and_then(Value::as_str).map(str::to_string);
                        cfg.resource_blob =
                            item.get("blob").and_then(Value::as_str).map(str::to_string);
                    } else {
                        cfg.raw_result = Some(res.clone());
                    }
                }
                Kind::PromptGet => {
                    cfg.description = res
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    cfg.messages = res.get("messages").and_then(Value::as_array).cloned();
                }
                Kind::Lifecycle => {
                    cfg.raw_result = Some(res.clone());
                }
            }
            true
        };

        if let Some(events) = sse_events.filter(|e| !e.is_empty()) {
            let mut cfg = McpResponseConfig::default();
            let mut saw_any = false;

            for ev in events {
                let Ok(val) = serde_json::from_str::<Value>(ev.data.trim()) else {
                    continue;
                };
                let delay = (!strip_delay && ev.delay_ms > 0)
                    .then(|| DurationSpec::from(Duration::from_millis(ev.delay_ms)));

                match val.get("method").and_then(Value::as_str) {
                    Some("notifications/message") => {
                        let params = val.get("params");
                        let level = params
                            .and_then(|p| p.get("level"))
                            .and_then(Value::as_str)
                            .unwrap_or("info")
                            .to_string();
                        let logger = params
                            .and_then(|p| p.get("logger"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let data = params
                            .and_then(|p| p.get("data"))
                            .cloned()
                            .unwrap_or(Value::Null);
                        cfg.logs.push(McpLogConfig {
                            level,
                            logger,
                            data,
                            delay,
                        });
                        saw_any = true;
                    }
                    Some("notifications/progress") => {
                        if let Some(params) = val.get("params")
                            && let Some(progress) = params.get("progress").and_then(Value::as_f64)
                        {
                            let total = params.get("total").and_then(Value::as_f64);
                            let message = params
                                .get("message")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            cfg.progress.push(McpProgressStepConfig {
                                progress,
                                total,
                                message,
                                delay,
                            });
                            saw_any = true;
                        }
                    }
                    None => {
                        if apply_rpc_payload(&mut cfg, &val) {
                            saw_any = true;
                        }
                    }
                    Some(_) => {}
                }
            }

            return saw_any.then_some(cfg);
        }

        let parsed: Value = serde_json::from_str(response_body.trim()).ok()?;
        let mut cfg = McpResponseConfig::default();
        apply_rpc_payload(&mut cfg, &parsed).then_some(cfg)
    }

    /// Filter out framing and volatile MCP session headers (such as `mcp-session-id`).
    pub(super) fn mcp_extra_headers(
        headers: &[(String, String)],
    ) -> rustc_hash::FxHashMap<String, String> {
        headers
            .iter()
            .filter(|(k, _)| {
                let lower = k.to_ascii_lowercase();
                !matches!(
                    lower.as_str(),
                    "content-type"
                        | "content-length"
                        | "transfer-encoding"
                        | "connection"
                        | "cache-control"
                        | "keep-alive"
                        | "content-encoding"
                        | "date"
                        | "mcp-session-id"
                )
            })
            .cloned()
            .collect()
    }

    /// Detect OpenAI Chat, OpenAI Responses, Anthropic Messages, or Google Gemini LLM
    /// requests and build a structured `match.ai` matcher.
    #[must_use]
    pub fn detect_ai_request(
        uri: &str,
        query: Option<&str>,
        method: &str,
        request_body: Option<&str>,
    ) -> Option<crate::config::ai::AiMatchConfig> {
        use crate::ai::request::AiRequestInfo;
        use crate::config::ai::AiMatchConfig;
        use serde_json::Value;

        if !method.eq_ignore_ascii_case("POST") {
            return None;
        }
        let body_json: Value = serde_json::from_str(request_body?).ok()?;
        if !body_json.is_object() {
            return None;
        }

        let info = AiRequestInfo::extract(uri, query, Some(&body_json));
        let protocol = info.inferred_protocol?;

        let lower_uri = uri.to_ascii_lowercase();
        let has_known_ai_path = lower_uri.contains("/chat/completions")
            || lower_uri.contains("/responses")
            || lower_uri.contains("/messages")
            || lower_uri.contains(":generatecontent")
            || lower_uri.contains(":streamgeneratecontent");
        if !has_known_ai_path && info.model.is_none() {
            return None;
        }

        let tool_result = info
            .tool_results
            .first()
            .and_then(|tr| tr.name.clone().or_else(|| tr.call_id.clone()));

        Some(AiMatchConfig {
            protocol: Some(protocol),
            model: info.model,
            prompt: info.prompt,
            system: None,
            tool_result,
            has_tool_result: info.has_tool_result.then_some(true),
            stream: Some(info.stream),
        })
    }

    /// Build a declarative `SseConfig` from recorded SSE events.
    pub(super) fn build_sse_config(
        events: &[RecordedSseEvent],
        strip_delay: bool,
    ) -> crate::config::streaming::SseConfig {
        use crate::config::streaming::{SseConfig, SseEventConfig, SseEventFull};

        let event_configs = events
            .iter()
            .map(|ev| {
                let delay = if strip_delay || ev.delay_ms == 0 {
                    None
                } else {
                    Some(format!("{}ms", ev.delay_ms))
                };
                SseEventConfig::Full(SseEventFull {
                    event: ev.event.clone(),
                    id: ev.id.clone(),
                    retry: ev.retry,
                    delay,
                    data: Some(serde_json::Value::String(ev.data.clone())),
                    template: None,
                })
            })
            .collect();

        SseConfig {
            retry: None,
            keep_alive: None,
            repeat: None,
            close_after: Some(true),
            upstream: None,
            events: event_configs,
        }
    }

    /// Filter out framing/SSE-owned headers so `sse:` mocks only carry custom extra headers.
    pub(super) fn sse_extra_headers(
        headers: &[(String, String)],
    ) -> rustc_hash::FxHashMap<String, String> {
        headers
            .iter()
            .filter(|(k, _)| {
                let lower = k.to_ascii_lowercase();
                !matches!(
                    lower.as_str(),
                    "content-type"
                        | "content-length"
                        | "transfer-encoding"
                        | "connection"
                        | "cache-control"
                        | "keep-alive"
                        | "content-encoding"
                        | "date"
                )
            })
            .cloned()
            .collect()
    }

    /// Get the number of recorded interactions
    pub fn count(&self) -> usize {
        self.store.count()
    }

    /// Every interaction, in the order they were asked for.
    pub fn get_all(&self) -> Vec<RecordedInteraction> {
        self.store.all().unwrap_or_else(|error| {
            tracing::error!("the journal of the recording cannot be read: {error}");
            Vec::new()
        })
    }

    /// Get a specific interaction by ID
    pub fn get(&self, id: &str) -> Option<RecordedInteraction> {
        self.get_all().into_iter().find(|known| known.id == id)
    }

    /// Get filter options
    pub fn filter_options(&self) -> &RecordingFilterOptions {
        &self.filter_options
    }

    /// Get the recording format
    pub fn get_format(&self) -> RecordingFormat {
        self.format
    }

    /// Get the current file path (if file has been initialized)
    // A host awaits it, as it did when this wrote the file itself.
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl)]
    pub async fn get_file_path(&self) -> Option<PathBuf> {
        self.file_path.lock().clone()
    }

    /// Clear all recorded interactions
    pub fn clear(&self) {
        if let Err(error) = self.store.clear() {
            tracing::error!("the journal of the recording cannot be emptied: {error}");
        }
    }

    /// Save what was recorded so far to a file of that format
    pub async fn save(&self, format: RecordingFormat) -> Result<PathBuf> {
        tokio::fs::create_dir_all(&self.storage_dir).await?;
        self.pending.settled().await;
        let path = self.file(format);
        self.write(&path, format, &self.store.all()?).await?;
        Ok(path)
    }

    /// Build a [`MockCollectionConfig`] from all recorded interactions. A body with a file
    /// of its own is there once the recording is written.
    #[must_use]
    pub fn to_mock_collection(&self) -> MockCollectionConfig {
        let strip_delay = self.filter_options.strip_delay;
        MockCollectionConfig {
            mocks: mocks_of(&self.get_all(), &self.id_prefix(), 1, strip_delay, None).0,
            ..self.empty_collection()
        }
    }

    /// What the ids of this session begin with. A registry has one mock for an id, so
    /// recordings that are loaded together must not share theirs.
    fn id_prefix(&self) -> String {
        format!("{}-", self.session_name.replace(' ', "-"))
    }

    fn empty_collection(&self) -> MockCollectionConfig {
        MockCollectionConfig {
            name: Some(format!("Recording: {}", self.session_name)),
            description: Some(format!(
                "Auto-generated from recording session {} at {}",
                self.session_id,
                crate::rfc3339::with_utc_offset(jiff::Timestamp::now())
            )),
            enabled: true,
            ..MockCollectionConfig::default()
        }
    }

    /// A HAR of these entries and of what was recorded, preserving `_sseEvents`.
    fn har_log(
        &self,
        mut entries: Vec<serde_json::Value>,
        interactions: &[RecordedInteraction],
    ) -> Result<serde_json::Value> {
        for interaction in interactions {
            entries.push(har::to_har_entry_json(interaction)?);
        }
        Ok(serde_json::json!({
            "log": {
                "version": "1.2",
                "creator": {
                    "name": crate::core::app_name(),
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "entries": entries,
                "comment": format!("Recording session: {} ({})", self.session_name, self.session_id),
            }
        }))
    }

    /// Load a recording session from disk
    pub async fn load(path: impl AsRef<Path>) -> Result<RecordingSession> {
        session::load_session(path).await
    }
}

fn interaction_of(id: String, exchange: Exchange) -> RecordedInteraction {
    let (response_body, response_headers) =
        decoded(exchange.response_body, &exchange.response_headers);
    let events = exchange.sse_events.filter(|events| !events.is_empty());
    let (mut body, base64) = super::types::as_text(&response_body);
    if body.is_empty()
        && let Some(events) = &events
    {
        body = super::types::format_sse_events(events);
    }
    let request_body = exchange.request_body.as_deref().map(super::types::as_text);
    let (request_body, is_request_base64) =
        request_body.map_or((None, false), |(text, base64)| (Some(text), base64));

    let now = jiff::Timestamp::now();
    let took = jiff::SignedDuration::try_from(exchange.duration).unwrap_or_default();
    RecordedInteraction {
        id,
        // When it was asked, which is not when the answer was over.
        timestamp: now.checked_sub(took).unwrap_or(now),
        request: RecordedRequest {
            method: exchange.method.to_string(),
            origin: exchange.origin,
            uri: exchange.path,
            query: exchange.query,
            headers: header_list(&exchange.request_headers),
            body: request_body,
            base64: is_request_base64,
        },
        response: RecordedResponse {
            status: exchange.status.as_u16(),
            headers: response_headers,
            body,
            base64,
        },
        duration: exchange.duration,
        sse_events: events,
    }
}

fn header_list(headers: &HeaderMap) -> Vec<(String, String)> {
    let text = |value: &http::HeaderValue| {
        // As a client reads one that is not ASCII.
        value
            .as_bytes()
            .iter()
            .map(|&byte| char::from(byte))
            .collect()
    };
    headers
        .iter()
        .map(|(name, value)| (name.to_string(), text(value)))
        .collect()
}

/// The body without its compression, and the headers that then describe it. One that is
/// compressed in a way this does not know stays as it is, and so do its headers.
fn decoded(body: Bytes, headers: &HeaderMap) -> (Bytes, Vec<(String, String)>) {
    let mut list = header_list(headers);
    let encoding = headers.get(http::header::CONTENT_ENCODING);
    let encoding = encoding.and_then(|encoding| encoding.to_str().ok());
    let read = |mut from: Box<dyn Read + '_>| {
        let mut plain = Vec::new();
        from.read_to_end(&mut plain).ok().map(|_| plain)
    };
    let plain = match encoding.map(str::trim) {
        Some("gzip" | "x-gzip") => read(Box::new(flate2::read::MultiGzDecoder::new(&body[..]))),
        // It is to be in a zlib wrapper, which not every server knew.
        Some("deflate") => read(Box::new(flate2::read::ZlibDecoder::new(&body[..])))
            .or_else(|| read(Box::new(flate2::read::DeflateDecoder::new(&body[..])))),
        _ => None,
    };
    let Some(plain) = plain else {
        return (body, list);
    };
    list.retain(|(name, _)| !name.eq_ignore_ascii_case("content-encoding"));
    for (name, value) in &mut list {
        if name.eq_ignore_ascii_case("content-length") {
            *value = plain.len().to_string();
        }
    }
    (plain.into(), list)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::wildcard_enum_match_arm,
    clippy::match_wildcard_for_single_variants,
    clippy::clone_on_ref_ptr,
    clippy::cast_sign_loss,
    clippy::option_if_let_else,
    clippy::manual_let_else
)]
mod tests {
    use super::*;
    use ::har::{Har, Spec};
    use tempfile::TempDir;

    #[test]
    fn test_json_header_serialization() {
        // Test that the JSON header includes the name field
        let session_name = "test-session";
        let session_id = "test-id";

        let header = serde_json::json!({
          "name": format!("Recording: {}", session_name),
          "description": format!("Auto-generated from recording session {}", session_id),
          "enabled": true,
          "mocks": []
        });

        let json_str = serde_json::to_string_pretty(&header).unwrap();

        println!("Generated JSON:\n{json_str}");

        // Verify name is present in the JSON string
        assert!(
            json_str.contains("\"name\""),
            "JSON should contain 'name' field"
        );
        assert!(
            json_str.contains("Recording: test-session"),
            "JSON should contain session name"
        );

        // Verify we can find the closing bracket
        assert!(
            json_str.rfind(']').is_some(),
            "JSON should contain ']' bracket"
        );
    }

    #[tokio::test]
    async fn test_init_and_finalize_file() {
        // Test that init_file and finalize_file create a valid JSON file with name
        let temp_dir = TempDir::new().unwrap();
        let recorder =
            MockRecorder::with_format("test-session", temp_dir.path(), RecordingFormat::Json);

        // Initialize the file
        let file_path = recorder.init_file().await.unwrap();

        // Finalize the file
        recorder.finalize_file().await.unwrap();

        // Read the file and check its contents
        let content = tokio::fs::read_to_string(&file_path).await.unwrap();

        println!("Generated file content:\n{content}");

        // Parse as JSON
        let json_value: serde_json::Value = serde_json::from_str(&content).unwrap();

        // Check if name field exists
        assert!(
            json_value.get("name").is_some(),
            "JSON should have 'name' field"
        );

        let name = json_value.get("name").unwrap();
        println!("Name field value: {name:?}");

        assert!(!name.is_null(), "Name should not be null");
        assert_eq!(
            name.as_str().unwrap(),
            "Recording: test-session",
            "Name should match session name"
        );
    }

    #[tokio::test]
    async fn test_record_interaction() {
        let temp_dir = TempDir::new().unwrap();
        let recorder = MockRecorder::new("test-session", temp_dir.path());

        let method = Method::GET;
        let uri = "/api/test";
        let query = Some("foo=bar");
        let headers = HeaderMap::new();
        let req_body = Bytes::from("test request");
        let status = StatusCode::OK;
        let resp_headers = HeaderMap::new();
        let resp_body = Bytes::from("test response");
        let duration = Duration::from_millis(100);

        let id = recorder
            .record(
                &method,
                uri,
                query,
                &headers,
                Some(&req_body),
                status,
                &resp_headers,
                &resp_body,
                duration,
            )
            .await
            .unwrap();

        assert_eq!(recorder.count(), 1);

        let interaction = recorder.get(&id).unwrap();
        assert_eq!(interaction.request.method, "GET");
        assert_eq!(interaction.request.uri, "/api/test");
        assert_eq!(interaction.request.query, Some("foo=bar".to_string()));
        assert_eq!(interaction.response.status, 200);
        assert_eq!(interaction.response.body, "test response");
        assert_eq!(interaction.duration, duration);
    }

    #[tokio::test]
    async fn test_save_and_load_json() {
        let temp_dir = TempDir::new().unwrap();
        let recorder = MockRecorder::new("test-session", temp_dir.path());

        // Record some interactions
        let req_body = Bytes::from("request");
        recorder
            .record(
                &Method::GET,
                "/api/test",
                None,
                &HeaderMap::new(),
                Some(&req_body),
                StatusCode::OK,
                &HeaderMap::new(),
                &Bytes::from("response 1"),
                Duration::from_millis(50),
            )
            .await
            .unwrap();

        // Save as JSON (now saves as mock collection format)
        let file_path = recorder.save(RecordingFormat::Json).await.unwrap();
        assert!(file_path.exists());

        // Load as mock collection
        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        let collection: crate::config::MockCollectionConfig =
            serde_json::from_str(&content).unwrap();

        assert!(collection.name.is_some());
        assert_eq!(collection.mocks.len(), 1);
        let first_mock_urls = &collection.mocks[0].match_config.as_ref().unwrap().urls;
        assert_eq!(first_mock_urls[0], "exact:/api/test");
    }

    #[tokio::test]
    async fn test_save_and_load_yaml() {
        let temp_dir = TempDir::new().unwrap();
        let recorder = MockRecorder::new("test-yaml", temp_dir.path());

        recorder
            .record(
                &Method::POST,
                "/api/create",
                None,
                &HeaderMap::new(),
                Some(&Bytes::from(r#"{"name":"test"}"#)),
                StatusCode::CREATED,
                &HeaderMap::new(),
                &Bytes::from(r#"{"id":"123"}"#),
                Duration::from_millis(100),
            )
            .await
            .unwrap();

        // Save as YAML (now saves as mock collection format)
        let file_path = recorder.save(RecordingFormat::Yaml).await.unwrap();
        assert!(file_path.exists());

        // Load as mock collection
        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        let collection: crate::config::MockCollectionConfig =
            crate::yaml::from_str(&content).unwrap();

        assert!(collection.name.is_some());
        assert_eq!(collection.mocks.len(), 1);
        let first_mock_methods = &collection.mocks[0].match_config.as_ref().unwrap().methods;
        assert_eq!(first_mock_methods[0], "POST");
    }

    #[tokio::test]
    async fn test_save_yaml_format() {
        let temp_dir = TempDir::new().unwrap();
        let recorder = MockRecorder::new("export-test", temp_dir.path());

        // Record multiple interactions
        recorder
            .record(
                &Method::GET,
                "/api/users",
                None,
                &HeaderMap::new(),
                None,
                StatusCode::OK,
                &HeaderMap::new(),
                &Bytes::from(r#"{"users":[]}"#),
                Duration::from_millis(50),
            )
            .await
            .unwrap();

        recorder
            .record(
                &Method::GET,
                "/api/files",
                None,
                &HeaderMap::new(),
                None,
                StatusCode::OK,
                &HeaderMap::new(),
                &Bytes::from(r#"{"files":[]}"#),
                Duration::from_millis(75),
            )
            .await
            .unwrap();

        // Save as YAML format
        let output_path = recorder.save(RecordingFormat::Yaml).await.unwrap();

        assert!(output_path.exists());

        // Verify the content
        let content = tokio::fs::read_to_string(&output_path).await.unwrap();
        println!("=== Saved YAML ===\n{content}\n=== End ===");

        assert!(content.contains("export-test"));
        assert!(content.contains("/api/users"));
        assert!(content.contains("/api/files"));

        // Verify it can be parsed back
        let parsed: crate::config::MockCollectionConfig =
            crate::yaml::from_str(&content).expect("YAML should be valid and parseable");
        assert_eq!(parsed.mocks.len(), 2);
    }

    #[tokio::test]
    async fn test_clear_interactions() {
        let temp_dir = TempDir::new().unwrap();
        let recorder = MockRecorder::new("clear-test", temp_dir.path());

        recorder
            .record(
                &Method::GET,
                "/api/test",
                None,
                &HeaderMap::new(),
                None,
                StatusCode::OK,
                &HeaderMap::new(),
                &Bytes::from("test"),
                Duration::from_millis(10),
            )
            .await
            .unwrap();

        assert_eq!(recorder.count(), 1);

        recorder.clear();
        assert_eq!(recorder.count(), 0);
    }

    #[tokio::test]
    async fn test_har_format_save() {
        let temp_dir = TempDir::new().unwrap();
        let recorder = MockRecorder::new("har-test", temp_dir.path());

        // Record some interactions
        recorder
            .record(
                &Method::GET,
                "/api/users/123",
                Some("fields=name,email"),
                &HeaderMap::new(),
                None,
                StatusCode::OK,
                &HeaderMap::new(),
                &Bytes::from(r#"{"id":"123","name":"Test User"}"#),
                Duration::from_millis(50),
            )
            .await
            .unwrap();

        recorder
            .record(
                &Method::POST,
                "/api/files",
                None,
                &HeaderMap::new(),
                Some(&Bytes::from(r#"{"name":"test.txt"}"#)),
                StatusCode::CREATED,
                &HeaderMap::new(),
                &Bytes::from(r#"{"id":"456","name":"test.txt"}"#),
                Duration::from_millis(100),
            )
            .await
            .unwrap();

        // Save as HAR format
        let file_path = recorder.save(RecordingFormat::Har).await.unwrap();
        assert!(file_path.exists());
        assert_eq!(file_path.extension().unwrap(), "har");

        // Load and verify HAR structure
        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        let har: Har = crate::config::har::parse_har(&content).unwrap();

        // Extract log from Spec enum
        let log = match &har.log {
            Spec::V1_2(log) => log,
            _ => panic!("Expected V1_2 spec"),
        };

        assert_eq!(log.creator.name, crate::core::app_name());
        assert_eq!(log.entries.len(), 2);

        // Find entries by URL (order might not be preserved due to DashMap)
        let get_entry = log
            .entries
            .iter()
            .find(|e| e.request.url.contains("/api/users/123"))
            .unwrap();
        let post_entry = log
            .entries
            .iter()
            .find(|e| e.request.url.contains("/api/files"))
            .unwrap();

        // Verify GET entry
        assert_eq!(get_entry.request.method, "GET");
        assert!(get_entry.request.url.contains("/api/users/123"));
        assert!(get_entry.request.url.contains("fields=name,email"));
        assert_eq!(get_entry.response.status, 200);
        assert_eq!(get_entry.response.status_text, "OK");
        assert!(
            get_entry
                .response
                .content
                .text
                .as_ref()
                .unwrap()
                .contains("Test User")
        );

        // Verify POST entry
        assert_eq!(post_entry.request.method, "POST");
        assert!(post_entry.request.url.contains("/api/files"));
        assert_eq!(post_entry.response.status, 201);
        assert_eq!(post_entry.response.status_text, "Created");
        assert!(post_entry.request.post_data.is_some());
    }

    #[tokio::test]
    async fn test_har_streaming_format() {
        let temp_dir = TempDir::new().unwrap();
        let recorder =
            MockRecorder::with_format("har-stream", temp_dir.path(), RecordingFormat::Har);

        // Initialize file for streaming
        let file_path = recorder.init_file().await.unwrap();

        // Record multiple interactions
        for i in 0..3 {
            recorder
                .record(
                    &Method::GET,
                    &format!("/api/test/{i}"),
                    None,
                    &HeaderMap::new(),
                    None,
                    StatusCode::OK,
                    &HeaderMap::new(),
                    &Bytes::from(format!(r#"{{"id":{i}}}"#)),
                    Duration::from_millis(10),
                )
                .await
                .unwrap();

            // Give async task time to write
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Finalize the file
        recorder.finalize_file().await.unwrap();

        // Verify the HAR file
        assert!(file_path.exists());
        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        let har: Har = crate::config::har::parse_har(&content).unwrap();

        // Extract log from Spec enum
        let log = match &har.log {
            Spec::V1_2(log) => log,
            _ => panic!("Expected V1_2 spec"),
        };

        assert_eq!(log.entries.len(), 3);
        assert_eq!(log.entries[0].request.url, "/api/test/0");
        assert_eq!(log.entries[1].request.url, "/api/test/1");
        assert_eq!(log.entries[2].request.url, "/api/test/2");
    }

    #[tokio::test]
    async fn test_har_with_headers() {
        let temp_dir = TempDir::new().unwrap();
        let recorder = MockRecorder::new("har-headers", temp_dir.path());

        let mut req_headers = HeaderMap::new();
        req_headers.insert("authorization", "Bearer token123".parse().unwrap());
        req_headers.insert("content-type", "application/json".parse().unwrap());

        let mut resp_headers = HeaderMap::new();
        resp_headers.insert("content-type", "application/json".parse().unwrap());
        resp_headers.insert("x-request-id", "req-123".parse().unwrap());

        recorder
            .record(
                &Method::GET,
                "/api/test",
                None,
                &req_headers,
                None,
                StatusCode::OK,
                &resp_headers,
                &Bytes::from("{}"),
                Duration::from_millis(25),
            )
            .await
            .unwrap();

        let file_path = recorder.save(RecordingFormat::Har).await.unwrap();
        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        let har: Har = crate::config::har::parse_har(&content).unwrap();

        // Extract log from Spec enum
        let log = match &har.log {
            Spec::V1_2(log) => log,
            _ => panic!("Expected V1_2 spec"),
        };

        let entry = &log.entries[0];

        // Check request headers
        assert!(
            entry
                .request
                .headers
                .iter()
                .any(|h| h.name == "authorization")
        );
        assert!(
            entry
                .request
                .headers
                .iter()
                .any(|h| h.name == "content-type")
        );

        // Check response headers
        assert!(
            entry
                .response
                .headers
                .iter()
                .any(|h| h.name == "content-type")
        );
        assert!(
            entry
                .response
                .headers
                .iter()
                .any(|h| h.name == "x-request-id")
        );
    }

    #[tokio::test]
    async fn test_gzip_decompression_header_fix() {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        use std::io::Write;

        let temp_dir = TempDir::new().unwrap();
        let recorder = MockRecorder::new("gzip-test", temp_dir.path());

        // Create a gzipped response body
        let original_body = r#"{"message": "This is a test response that will be gzipped"}"#;
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(original_body.as_bytes()).unwrap();
        let gzipped_body = encoder.finish().unwrap();

        // Create response headers with content-encoding and content-length for gzipped data
        let mut resp_headers = HeaderMap::new();
        resp_headers.insert("content-encoding", "gzip".parse().unwrap());
        resp_headers.insert(
            "content-length",
            gzipped_body.len().to_string().parse().unwrap(),
        );
        resp_headers.insert("content-type", "application/json".parse().unwrap());

        // Record the interaction
        let id = recorder
            .record(
                &Method::GET,
                "/api/gzip-test",
                None,
                &HeaderMap::new(),
                None,
                StatusCode::OK,
                &resp_headers,
                &Bytes::from(gzipped_body.clone()),
                Duration::from_millis(100),
            )
            .await
            .unwrap();

        // Get the recorded interaction
        let interaction = recorder.get(&id).unwrap();

        // Verify the body was decompressed
        assert_eq!(interaction.response.body, original_body);

        // Verify content-encoding header was removed
        assert!(
            !interaction
                .response
                .headers
                .iter()
                .any(|(k, _)| k.to_lowercase() == "content-encoding")
        );

        // Verify content-length was updated to match decompressed size
        let content_length_header = interaction
            .response
            .headers
            .iter()
            .find(|(k, _)| k.to_lowercase() == "content-length");

        assert!(content_length_header.is_some());
        let (_, length_value) = content_length_header.unwrap();
        assert_eq!(
            length_value.parse::<usize>().unwrap(),
            original_body.len(),
            "Content-Length should match decompressed body size"
        );

        // Verify other headers are preserved
        assert!(
            interaction
                .response
                .headers
                .iter()
                .any(|(k, v)| k.to_lowercase() == "content-type" && v == "application/json")
        );
    }

    #[test]
    fn test_detect_graphql_query_with_operation_name() {
        let uri = "/graphql";
        let method = "POST";
        let body = r#"{"query":"query GetUser { user(id: \"123\") { name } }","operationName":"GetUser","variables":{"id":"123"}}"#;

        let result = MockRecorder::detect_graphql_request(uri, method, Some(body));
        assert!(result.is_some());

        if let Some(crate::config::GraphQLMatchConfig::Structured {
            query,
            mutation,
            subscription,
            variables,
            ..
        }) = result
        {
            assert_eq!(query, Some("GetUser".to_string()));
            assert_eq!(mutation, None);
            assert_eq!(subscription, None);
            assert_eq!(variables.get("id").and_then(|v| v.as_str()), Some("123"));
        } else {
            panic!("Expected Structured GraphQL config");
        }
    }

    #[test]
    fn test_detect_graphql_mutation() {
        let uri = "/api/graphql";
        let method = "POST";
        let body = r#"{"query":"mutation CreateUser { createUser(input: {name: \"John\"}) { id } }","operationName":"CreateUser"}"#;

        let result = MockRecorder::detect_graphql_request(uri, method, Some(body));
        assert!(result.is_some());

        if let Some(crate::config::GraphQLMatchConfig::Structured {
            query, mutation, ..
        }) = result
        {
            assert_eq!(query, None);
            assert_eq!(mutation, Some("CreateUser".to_string()));
        } else {
            panic!("Expected Structured GraphQL config with mutation");
        }
    }

    #[test]
    fn test_detect_graphql_introspection() {
        use crate::config::matcher::IntrospectionMatchConfig;

        let uri = "/graphql";
        let method = "POST";
        let body = r#"{"query":"{ __schema { types { name } } }"}"#;

        let result = MockRecorder::detect_graphql_request(uri, method, Some(body));
        assert!(result.is_some());

        if let Some(crate::config::GraphQLMatchConfig::Structured { introspection, .. }) = result {
            assert_eq!(
                introspection,
                Some(IntrospectionMatchConfig::String("schema".to_string()))
            );
        } else {
            panic!("Expected introspection GraphQL config");
        }
    }

    #[test]
    fn test_detect_graphql_no_operation_name() {
        let uri = "/graphql";
        let method = "POST";
        let body = r#"{"query":"{ user(id: \"123\") { name } }"}"#;

        let result = MockRecorder::detect_graphql_request(uri, method, Some(body));
        assert!(result.is_some());

        // Without operation name, should return Boolean(true)
        assert!(matches!(
            result,
            Some(crate::config::GraphQLMatchConfig::Boolean(true))
        ));
    }

    #[test]
    fn test_detect_non_graphql_request() {
        let uri = "/api/users";
        let method = "POST";
        let body = r#"{"name":"John"}"#;

        let result = MockRecorder::detect_graphql_request(uri, method, Some(body));
        assert!(result.is_none());
    }

    #[test]
    fn test_detect_graphql_get_method() {
        let uri = "/graphql";
        let method = "GET";
        let body = r#"{"query":"query GetUser { user { name } }"}"#;

        let result = MockRecorder::detect_graphql_request(uri, method, Some(body));
        assert!(result.is_none()); // GET method should not be detected
    }

    #[test]
    fn test_detect_graphql_with_variables() {
        let uri = "/graphql";
        let method = "POST";
        let body = r#"{"query":"mutation UpdateUser($id: ID!, $name: String!) { updateUser(id: $id, name: $name) { id } }","operationName":"UpdateUser","variables":{"id":"123","name":"Jane"}}"#;

        let result = MockRecorder::detect_graphql_request(uri, method, Some(body));
        assert!(result.is_some());

        if let Some(crate::config::GraphQLMatchConfig::Structured { variables, .. }) = result {
            assert_eq!(variables.get("id").and_then(|v| v.as_str()), Some("123"));
            assert_eq!(variables.get("name").and_then(|v| v.as_str()), Some("Jane"));
        } else {
            panic!("Expected Structured GraphQL config with variables");
        }
    }

    #[tokio::test]
    async fn test_record_graphql_query() {
        let temp_dir = TempDir::new().unwrap();
        let recorder = MockRecorder::new("graphql-test", temp_dir.path());

        let method = Method::POST;
        let uri = "/graphql";
        let graphql_body = r#"{"query":"query GetUser { user(id: \"123\") { name email } }","operationName":"GetUser","variables":{"id":"123"}}"#;

        recorder
            .record(
                &method,
                uri,
                None,
                &HeaderMap::new(),
                Some(&Bytes::from(graphql_body)),
                StatusCode::OK,
                &HeaderMap::new(),
                &Bytes::from(r#"{"data":{"user":{"name":"John","email":"john@example.com"}}}"#),
                Duration::from_millis(50),
            )
            .await
            .unwrap();

        // Save and verify the mock collection
        let file_path = recorder.save(RecordingFormat::Json).await.unwrap();
        let content = tokio::fs::read_to_string(&file_path).await.unwrap();
        let collection: crate::config::MockCollectionConfig =
            serde_json::from_str(&content).unwrap();

        assert_eq!(collection.mocks.len(), 1);
        let mock = &collection.mocks[0];

        // Verify GraphQL match config was set
        assert!(mock.match_config.is_some());
        let match_config = mock.match_config.as_ref().unwrap();
        assert!(match_config.graphql.is_some());

        if let Some(crate::config::GraphQLMatchConfig::Structured {
            query, variables, ..
        }) = &match_config.graphql
        {
            assert_eq!(query, &Some("GetUser".to_string()));
            assert_eq!(variables.get("id").and_then(|v| v.as_str()), Some("123"));
        } else {
            panic!("Expected Structured GraphQL match config");
        }
    }

    // ===========================================================================
    // Streaming write tests (init_file -> record -> finalize_file)
    // These test the actual streaming path that produces files during recording,
    // as opposed to the batch `save()` path which writes atomically.
    // ===========================================================================

    #[tokio::test]
    async fn test_streaming_single_mock_produces_valid_json() {
        let temp_dir = TempDir::new().unwrap();
        let recorder =
            MockRecorder::with_format("stream-single", temp_dir.path(), RecordingFormat::Json);

        let file_path = recorder.init_file().await.unwrap();

        recorder
            .record(
                &Method::GET,
                "/api/users/1",
                None,
                &HeaderMap::new(),
                None,
                StatusCode::OK,
                &HeaderMap::new(),
                &Bytes::from(r#"{"id": 1, "name": "Alice"}"#),
                Duration::from_millis(50),
            )
            .await
            .unwrap();

        // Wait for async write to complete
        tokio::time::sleep(Duration::from_millis(50)).await;
        recorder.finalize_file().await.unwrap();

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();

        // Must be valid JSON
        let parsed: serde_json::Value = serde_json::from_str(&content)
            .unwrap_or_else(|e| panic!("Invalid JSON: {e}\nContent:\n{content}"));

        // Must parse as MockCollectionConfig
        let collection: crate::config::MockCollectionConfig = serde_json::from_str(&content)
            .unwrap_or_else(|e| {
                panic!("Failed to parse as MockCollectionConfig: {e}\nContent:\n{content}")
            });

        assert_eq!(collection.mocks.len(), 1);
        assert!(parsed.get("name").is_some());
        assert!(parsed.get("mocks").is_some());
    }

    #[tokio::test]
    async fn test_streaming_multiple_mocks_produces_valid_json() {
        let temp_dir = TempDir::new().unwrap();
        let recorder =
            MockRecorder::with_format("stream-multi", temp_dir.path(), RecordingFormat::Json);

        let file_path = recorder.init_file().await.unwrap();

        // Record 5 interactions sequentially
        for i in 1..=5 {
            recorder
                .record(
                    &Method::GET,
                    &format!("/api/items/{i}"),
                    None,
                    &HeaderMap::new(),
                    None,
                    StatusCode::OK,
                    &HeaderMap::new(),
                    &Bytes::from(format!(r#"{{"id": {i}, "value": "item-{i}"}}"#)),
                    Duration::from_millis(10 * i as u64),
                )
                .await
                .unwrap();

            // Small delay to let async writes complete
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        recorder.finalize_file().await.unwrap();

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();

        // Must parse as MockCollectionConfig
        let collection: crate::config::MockCollectionConfig = serde_json::from_str(&content)
            .unwrap_or_else(|e| {
                panic!("Failed to parse as MockCollectionConfig: {e}\nContent:\n{content}")
            });

        assert_eq!(
            collection.mocks.len(),
            5,
            "Should have 5 mocks in the collection"
        );

        // Verify all mock IDs are unique
        let ids: rustc_hash::FxHashSet<&str> =
            collection.mocks.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids.len(), 5, "All mock IDs should be unique");
    }

    #[tokio::test]
    async fn test_streaming_concurrent_records_produce_valid_json() {
        let temp_dir = TempDir::new().unwrap();
        let recorder = Arc::new(MockRecorder::with_format(
            "stream-concurrent",
            temp_dir.path(),
            RecordingFormat::Json,
        ));

        let file_path = recorder.init_file().await.unwrap();

        // Fire off 10 concurrent record calls to stress the race condition fix
        let mut handles = Vec::new();
        for i in 0..10 {
            let rec = recorder.clone();
            handles.push(tokio::spawn(async move {
                rec.record(
                    &Method::GET,
                    &format!("/api/concurrent/{i}"),
                    None,
                    &HeaderMap::new(),
                    None,
                    StatusCode::OK,
                    &HeaderMap::new(),
                    &Bytes::from(format!(r#"{{"id": {i}}}"#)),
                    Duration::from_millis(5),
                )
                .await
                .unwrap();
            }));
        }

        // Wait for all record calls to complete
        for handle in handles {
            handle.await.unwrap();
        }

        // Wait for all async file writes
        tokio::time::sleep(Duration::from_millis(200)).await;
        recorder.finalize_file().await.unwrap();

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();

        // Must be valid JSON - this is the key assertion that was failing before the fix
        let collection: crate::config::MockCollectionConfig = serde_json::from_str(&content)
            .unwrap_or_else(|e| {
                panic!("Invalid JSON from concurrent writes: {e}\nContent:\n{content}")
            });

        assert_eq!(
            collection.mocks.len(),
            10,
            "Should have 10 mocks from concurrent writes"
        );

        // Verify all mock IDs are unique (no collisions from race condition)
        let ids: rustc_hash::FxHashSet<&str> =
            collection.mocks.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids.len(),
            10,
            "All mock IDs should be unique (no race condition collisions)"
        );
    }

    #[tokio::test]
    async fn test_streaming_empty_recording_produces_valid_json() {
        let temp_dir = TempDir::new().unwrap();
        let recorder =
            MockRecorder::with_format("stream-empty", temp_dir.path(), RecordingFormat::Json);

        let file_path = recorder.init_file().await.unwrap();

        // Finalize without recording anything
        recorder.finalize_file().await.unwrap();

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();

        // Must be valid JSON even with no mocks
        let collection: crate::config::MockCollectionConfig = serde_json::from_str(&content)
            .unwrap_or_else(|e| {
                panic!("Empty recording should be valid JSON: {e}\nContent:\n{content}")
            });

        assert_eq!(collection.mocks.len(), 0);
        assert!(collection.enabled);
    }

    #[tokio::test]
    async fn test_streaming_with_filtered_requests_valid_json() {
        let temp_dir = TempDir::new().unwrap();
        let filter_options = RecordingFilterOptions {
            capture_success_only: true,
            ..Default::default()
        };
        let recorder = MockRecorder::with_filters(
            "stream-filtered",
            temp_dir.path(),
            RecordingFormat::Json,
            filter_options,
        );

        let file_path = recorder.init_file().await.unwrap();

        // Record a failed request (should be filtered out)
        recorder
            .record(
                &Method::GET,
                "/api/fail",
                None,
                &HeaderMap::new(),
                None,
                StatusCode::INTERNAL_SERVER_ERROR,
                &HeaderMap::new(),
                &Bytes::from(r#"{"error": "fail"}"#),
                Duration::from_millis(10),
            )
            .await
            .unwrap();

        // Record a successful request (should be included)
        recorder
            .record(
                &Method::GET,
                "/api/success",
                None,
                &HeaderMap::new(),
                None,
                StatusCode::OK,
                &HeaderMap::new(),
                &Bytes::from(r#"{"ok": true}"#),
                Duration::from_millis(10),
            )
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(50)).await;
        recorder.finalize_file().await.unwrap();

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();

        // Must be valid JSON even when first request was filtered
        let collection: crate::config::MockCollectionConfig = serde_json::from_str(&content)
            .unwrap_or_else(|e| {
                panic!("Filtered recording should be valid JSON: {e}\nContent:\n{content}")
            });

        assert_eq!(
            collection.mocks.len(),
            1,
            "Should only have the successful request"
        );
    }

    #[tokio::test]
    async fn test_streaming_yaml_multiple_mocks() {
        let temp_dir = TempDir::new().unwrap();
        let recorder =
            MockRecorder::with_format("stream-yaml", temp_dir.path(), RecordingFormat::Yaml);

        let file_path = recorder.init_file().await.unwrap();

        for i in 1..=3 {
            recorder
                .record(
                    &Method::GET,
                    &format!("/api/yaml/{i}"),
                    None,
                    &HeaderMap::new(),
                    None,
                    StatusCode::OK,
                    &HeaderMap::new(),
                    &Bytes::from(format!(r#"{{"id": {i}}}"#)),
                    Duration::from_millis(10),
                )
                .await
                .unwrap();

            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        recorder.finalize_file().await.unwrap();

        let content = tokio::fs::read_to_string(&file_path).await.unwrap();

        // Must parse as valid YAML MockCollectionConfig
        let collection: crate::config::MockCollectionConfig = crate::yaml::from_str(&content)
            .unwrap_or_else(|e| panic!("Streaming YAML should be valid: {e}\nContent:\n{content}"));

        assert_eq!(collection.mocks.len(), 3);
    }

    #[tokio::test]
    async fn test_streaming_output_loadable_by_consolidator() {
        // End-to-end: record -> finalize -> load for consolidation
        let temp_dir = TempDir::new().unwrap();
        let recorder =
            MockRecorder::with_format("stream-e2e", temp_dir.path(), RecordingFormat::Json);

        let file_path = recorder.init_file().await.unwrap();

        // Record similar mocks that should be consolidatable
        for i in 1..=4 {
            recorder
                .record(
                    &Method::GET,
                    &format!("/api/users/{}", i * 100),
                    None,
                    &HeaderMap::new(),
                    None,
                    StatusCode::OK,
                    &HeaderMap::new(),
                    &Bytes::from(format!(
                        r#"{{"id": {}, "name": "User {}", "email": "user{}@test.com"}}"#,
                        i * 100,
                        i,
                        i
                    )),
                    Duration::from_millis(20),
                )
                .await
                .unwrap();

            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        recorder.finalize_file().await.unwrap();

        // Verify the file can be loaded by MockCollectionConfig::from_file
        let collection = crate::config::MockCollectionConfig::from_file(&file_path)
            .await
            .unwrap_or_else(|e| panic!("Recording should be loadable by config parser: {e}"));

        assert_eq!(collection.mocks.len(), 4);
        assert!(collection.enabled);
        assert!(collection.name.is_some());
    }
}
