//! Ergonomic builder API for creating handler-based mock definitions.
//!
//! Provides an MSW-style API where handler functions are just another way to define mocks.
//! Handlers produce `MockDefinition`s that go into the same `MockRegistry` as declarative mocks.
//!
//! # Examples
//!
//! ```rust,ignore
//! use ferrimock::handler::{http, HttpResponse};
//! use ferrimock::prelude::*;
//!
//! let registry = MockRegistry::new();
//!
//! // Handler-based mock
//! registry.add_mock(http::get("/users/:id", |ctx| async move {
//!     let id = ctx.captures.get("id").unwrap();
//!     Ok(HttpResponse::json(&serde_json::json!({ "id": id }))?)
//! }));
//!
//! // Works alongside declarative mocks in the same registry
//! ```

use crate::ai::request::AiRequestInfo;
use crate::config::ai::{
    AiFaultConfig, AiProtocol, AiResponseConfig, AiToolCallConfig, StreamMode,
};
use crate::config::mcp::{McpResponseConfig, McpRpcErrorConfig};
use crate::types::{
    AiMatcher, BodySource, DynamicResponse, DynamicStreamFn, DynamicStreamOutcome, HandlerFn,
    HostMatcher, McpMatcher, McpPattern, MockDefinition, RequestContext, RequestMatcher,
    ResponseGenerator, SseData, SseMessage, SseRepeat, SseScript, SseSinkMsg, StreamingResponse,
    UrlPattern,
};
use ::http::{Method, StatusCode};
use lean_string::LeanString;
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use smallvec::SmallVec;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Internal marker header for structured MCP handler responses (`McpResponseConfig` JSON).
pub const MCP_RESPONSE_MARKER_HEADER: &str = "x-ferrimock-mcp-response";

/// Internal marker header for structured AI handler responses (`AiResponseConfig` JSON).
pub const AI_RESPONSE_MARKER_HEADER: &str = "x-ferrimock-ai-response";

/// Global counter for generating unique handler mock IDs.
static HANDLER_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Generate a unique mock ID for a handler-based mock.
fn next_handler_id(prefix: &str) -> LeanString {
    let id = HANDLER_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    LeanString::from(format!("handler:{prefix}:{id}"))
}

/// Trait for converting closures into [`HandlerFn`].
///
/// Automatically implemented for async closures with the signature
/// `Fn(RequestContext) -> Future<Output = Result<DynamicResponse, crate::FerrimockError>>`.
pub trait IntoHandlerFn: Send + Sync + 'static {
    /// Convert this callable into a type-erased handler function.
    fn into_handler_fn(self) -> HandlerFn;
}

impl<F, Fut> IntoHandlerFn for F
where
    F: Fn(RequestContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<DynamicResponse, crate::FerrimockError>> + Send + 'static,
{
    fn into_handler_fn(self) -> HandlerFn {
        Arc::new(move |ctx| Box::pin(self(ctx)))
    }
}

/// Also accept a pre-built `HandlerFn` directly (e.g., from napi bridge).
impl IntoHandlerFn for HandlerFn {
    fn into_handler_fn(self) -> HandlerFn {
        self
    }
}

/// Create a `MockDefinition` from method, path pattern, and handler function.
///
/// Absolute-URL predicates (`https://api.example.com/users/:id`) split into
/// a Host-header matcher plus the path pattern, so MSW handlers written
/// against full URLs match (scheme is ignored; requests carry no scheme by
/// the time they reach the matcher).
fn build_handler_mock(
    method: Option<Method>,
    path: &str,
    handler: impl IntoHandlerFn,
    id_prefix: &str,
) -> MockDefinition {
    let (host, path) = match UrlPattern::split_absolute_url(path) {
        Some((host, path)) => (Some(host), path),
        None => (None, path),
    };

    let url_pattern = if path == "*" {
        // Wildcard: match everything
        SmallVec::new() // empty url_patterns = match all
    } else if path.contains(':') || path.contains('*') {
        // Path pattern with :params or wildcards
        let pattern = UrlPattern::path_pattern(path).unwrap_or_else(|_| UrlPattern::exact(path));
        SmallVec::from_elem(pattern, 1)
    } else {
        // Exact path
        SmallVec::from_elem(UrlPattern::exact(path), 1)
    };

    let methods = match method {
        Some(m) => SmallVec::from_elem(m, 1),
        None => SmallVec::new(), // empty = match all methods
    };

    let host_matcher = host.map(crate::types::HostMatcher::exact);

    MockDefinition {
        id: next_handler_id(id_prefix),
        priority: 100, // High default priority for handler mocks
        request: RequestMatcher {
            methods,
            host: host_matcher,
            url_patterns: url_pattern,
            ..RequestMatcher::default()
        },
        response: ResponseGenerator::new(
            StatusCode::OK,
            BodySource::handler(handler.into_handler_fn()),
        ),
        enabled: true,
        once: false,
        times: None,
        chaos: None,
        scope: None,
        source_file: None,
        request_transforms: None,
        vars: None,
        streaming: None,
    }
}

/// HTTP method handler factories.
///
/// Each function creates a `MockDefinition` with the specified method, path pattern,
/// and handler function. The mock goes into the standard `MockRegistry`.
///
/// # Path patterns
///
/// - `/users/:id` — named parameter (captures as `ctx.captures["id"]`)
/// - `/files/*` — wildcard segment
/// - `/exact/path` — exact match
/// - `*` — match all paths
///
/// # Examples
///
/// ```rust,ignore
/// use ferrimock::handler::{http, HttpResponse};
///
/// let mock = http::get("/users/:id", |ctx| async move {
///     let id = ctx.captures.get("id").unwrap();
///     Ok(HttpResponse::json(&serde_json::json!({ "id": id, "name": "John" }))?)
/// });
/// ```
pub mod http {
    use super::*;

    /// Create a GET handler mock.
    pub fn get(path: &str, handler: impl IntoHandlerFn) -> MockDefinition {
        build_handler_mock(Some(Method::GET), path, handler, "GET")
    }

    /// Create a POST handler mock.
    pub fn post(path: &str, handler: impl IntoHandlerFn) -> MockDefinition {
        build_handler_mock(Some(Method::POST), path, handler, "POST")
    }

    /// Create a PUT handler mock.
    pub fn put(path: &str, handler: impl IntoHandlerFn) -> MockDefinition {
        build_handler_mock(Some(Method::PUT), path, handler, "PUT")
    }

    /// Create a DELETE handler mock.
    pub fn delete(path: &str, handler: impl IntoHandlerFn) -> MockDefinition {
        build_handler_mock(Some(Method::DELETE), path, handler, "DELETE")
    }

    /// Create a PATCH handler mock.
    pub fn patch(path: &str, handler: impl IntoHandlerFn) -> MockDefinition {
        build_handler_mock(Some(Method::PATCH), path, handler, "PATCH")
    }

    /// Create a HEAD handler mock.
    pub fn head(path: &str, handler: impl IntoHandlerFn) -> MockDefinition {
        build_handler_mock(Some(Method::HEAD), path, handler, "HEAD")
    }

    /// Create an OPTIONS handler mock.
    pub fn options(path: &str, handler: impl IntoHandlerFn) -> MockDefinition {
        build_handler_mock(Some(Method::OPTIONS), path, handler, "OPTIONS")
    }

    /// Create a handler mock matching any HTTP method.
    pub fn all(path: &str, handler: impl IntoHandlerFn) -> MockDefinition {
        build_handler_mock(None, path, handler, "ALL")
    }
}

/// GraphQL handler factories.
///
/// Creates `MockDefinition`s with GraphQL operation matchers.
///
/// # Examples
///
/// ```rust,ignore
/// use ferrimock::handler::{graphql, HttpResponse};
///
/// let mock = graphql::query("GetUser", |ctx| async move {
///     let body = ctx.body_json.as_ref().unwrap();
///     let variables = body.get("variables");
///     Ok(HttpResponse::json(&serde_json::json!({
///         "data": { "user": { "id": variables.and_then(|v| v.get("id")) } }
///     }))?)
/// });
/// ```
pub mod graphql {
    use super::*;
    use crate::types::{GraphQLMatcher, GraphQLOperationType};

    /// Create a handler mock for a GraphQL query operation.
    pub fn query(operation_name: &str, handler: impl IntoHandlerFn) -> MockDefinition {
        build_graphql_mock(
            Some(GraphQLOperationType::Query),
            Some(operation_name),
            handler,
            "GQL_QUERY",
        )
    }

    /// Create a handler mock for a GraphQL mutation operation.
    pub fn mutation(operation_name: &str, handler: impl IntoHandlerFn) -> MockDefinition {
        build_graphql_mock(
            Some(GraphQLOperationType::Mutation),
            Some(operation_name),
            handler,
            "GQL_MUTATION",
        )
    }

    /// Create a handler mock matching any GraphQL operation.
    pub fn operation(handler: impl IntoHandlerFn) -> MockDefinition {
        let mut mock = build_handler_mock(Some(Method::POST), "*", handler, "GQL_OP");
        mock.request.graphql_matcher = Some(GraphQLMatcher {
            match_any: true,
            ..GraphQLMatcher::default()
        });
        mock
    }

    /// Create a handler mock for a GraphQL query whose operation name
    /// matches a regex (MSW's RegExp operation predicate).
    pub fn query_regex(pattern: regex::Regex, handler: impl IntoHandlerFn) -> MockDefinition {
        build_graphql_regex_mock(GraphQLOperationType::Query, pattern, handler, "GQL_QUERY")
    }

    /// Create a handler mock for a GraphQL mutation whose operation name
    /// matches a regex.
    pub fn mutation_regex(pattern: regex::Regex, handler: impl IntoHandlerFn) -> MockDefinition {
        build_graphql_regex_mock(
            GraphQLOperationType::Mutation,
            pattern,
            handler,
            "GQL_MUTATION",
        )
    }

    fn build_graphql_mock(
        op_type: Option<GraphQLOperationType>,
        op_name: Option<&str>,
        handler: impl IntoHandlerFn,
        id_prefix: &str,
    ) -> MockDefinition {
        // GraphQL requests are typically POST to any endpoint
        let mut mock = build_handler_mock(Some(Method::POST), "*", handler, id_prefix);
        mock.request.graphql_matcher = Some(GraphQLMatcher {
            operation_name: op_name.map(String::from),
            operation_type: op_type,
            ..GraphQLMatcher::default()
        });
        mock
    }

    fn build_graphql_regex_mock(
        op_type: GraphQLOperationType,
        pattern: regex::Regex,
        handler: impl IntoHandlerFn,
        id_prefix: &str,
    ) -> MockDefinition {
        let mut mock = build_handler_mock(Some(Method::POST), "*", handler, id_prefix);
        mock.request.graphql_matcher = Some(GraphQLMatcher {
            operation_name_regex: Some(pattern),
            operation_type: Some(op_type),
            ..GraphQLMatcher::default()
        });
        mock
    }
}

/// Scope a handler mock to an explicit endpoint URL or path (splits absolute URLs
/// into `HostMatcher::exact` + `UrlPattern::exact`).
pub(crate) fn apply_endpoint_scope(mock: &mut MockDefinition, endpoint: &str) {
    let (host, path) = match UrlPattern::split_absolute_url(endpoint) {
        Some((host, path)) => (Some(host), path),
        None => (None, endpoint),
    };
    mock.request.url_patterns = SmallVec::from_elem(UrlPattern::exact(path), 1);
    if let Some(host) = host {
        mock.request.host = Some(HostMatcher::exact(host));
    }
}

/// Format an [`SseMessage`] into RFC 8895 wire text.
#[must_use]
pub fn format_sse_wire(msg: &SseMessage) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    if let Some(ref id) = msg.id {
        let _ = writeln!(out, "id: {id}");
    }
    if let Some(ref event) = msg.event {
        let _ = writeln!(out, "event: {event}");
    }
    if let Some(retry) = msg.retry {
        let _ = writeln!(out, "retry: {retry}");
    }
    if msg.data.is_empty() {
        out.push_str("data:\n");
    } else {
        for line in msg.data.split('\n') {
            let _ = writeln!(out, "data: {line}");
        }
    }
    out.push('\n');
    out
}

/// Send the events of a mock's `sse:` in their time, until whoever reads them
/// stops, or the script ends.
///
/// The server has its own player, which ends with its connections and its chaos.
/// This is for hosts that have a stream of another kind, such as a page.
#[must_use]
pub fn play_sse(
    script: Arc<SseScript>,
    ctx: RequestContext,
) -> tokio::sync::mpsc::UnboundedReceiver<SseSinkMsg> {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    crate::task::spawn(async move {
        let mut retry = script.retry;
        let mut round = 0;
        while !script.events.is_empty()
            && match script.repeat {
                SseRepeat::Count(rounds) => round < rounds.max(1),
                SseRepeat::Forever => true,
            }
        {
            round = round.saturating_add(1);
            for event in &script.events {
                // Events without a delay, for ever, would leave no time for others.
                crate::task::sleep(event.delay.unwrap_or_default()).await;
                let data = match &event.data {
                    SseData::Static(data) => data.clone(),
                    SseData::Template { source, hash } => {
                        crate::template::render_template_with_hash(source, *hash, &ctx, None)
                            .unwrap_or_else(|e| {
                                tracing::warn!("sse event template failed: {e}");
                                String::new()
                            })
                    }
                };
                let message = SseMessage {
                    id: event.id.clone(),
                    event: event.event.clone(),
                    data,
                    retry: event.retry.or_else(|| retry.take()),
                };
                if sender.send(SseSinkMsg::Message(message)).is_err() {
                    return;
                }
            }
        }
        if !script.close_after {
            sender.closed().await;
        }
    });
    receiver
}

/// Render an [`McpResponseConfig`] into a complete JSON-RPC 2.0 response payload.
///
/// Works under the base `engine` feature (mirrors `crate::mcp::dispatcher::render_mcp_rpc_response`).
#[must_use]
pub fn render_mcp_config_rpc(
    req_id: &Value,
    method: &str,
    params: &Value,
    resp: &McpResponseConfig,
) -> Value {
    if let Some(ref err) = resp.error {
        let mut err_obj = serde_json::Map::new();
        err_obj.insert("code".to_string(), json!(err.code));
        err_obj.insert("message".to_string(), json!(err.message));
        if let Some(ref data) = err.data {
            err_obj.insert("data".to_string(), data.clone());
        }
        return json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "error": Value::Object(err_obj),
        });
    }

    if let Some(ref raw) = resp.raw_result {
        return json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": raw,
        });
    }

    let result = match method {
        "resources/read" => {
            let uri = resp
                .uri
                .as_deref()
                .or_else(|| params.get("uri").and_then(Value::as_str))
                .unwrap_or_default();
            let mut item = serde_json::Map::new();
            item.insert("uri".to_string(), json!(uri));
            if let Some(ref mime) = resp.mime_type {
                item.insert("mimeType".to_string(), json!(mime));
            }
            if let Some(ref text) = resp.resource_text {
                item.insert("text".to_string(), json!(text));
            } else if let Some(ref text) = resp.text {
                item.insert("text".to_string(), json!(text));
            }
            if let Some(ref blob) = resp.resource_blob {
                item.insert("blob".to_string(), json!(blob));
            }
            json!({ "contents": [Value::Object(item)] })
        }
        "prompts/get" => {
            let messages = resp.messages.clone().unwrap_or_else(|| {
                resp.text.as_ref().map_or_default(|t| {
                    vec![json!({
                        "role": "user",
                        "content": { "type": "text", "text": t }
                    })]
                })
            });
            let mut res = serde_json::Map::new();
            if let Some(ref desc) = resp.description {
                res.insert("description".to_string(), json!(desc));
            }
            res.insert("messages".to_string(), Value::Array(messages));
            Value::Object(res)
        }
        _ => {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("tool");
            let content = if let Some(ref blocks) = resp.content {
                blocks.clone()
            } else if let Some(ref text) = resp.text {
                vec![json!({ "type": "text", "text": text })]
            } else if let Some(ref structured) = resp.structured_content {
                vec![json!({ "type": "text", "text": structured.to_string() })]
            } else {
                vec![json!({ "type": "text", "text": format!("Executed tool {tool_name}") })]
            };
            let mut out = serde_json::Map::new();
            out.insert("content".to_string(), Value::Array(content));
            if let Some(ref structured) = resp.structured_content {
                out.insert("structuredContent".to_string(), structured.clone());
            }
            if resp.is_error {
                out.insert("isError".to_string(), json!(true));
            }
            Value::Object(out)
        }
    };

    json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "result": result,
    })
}

/// Convenience builders for MCP [`DynamicResponse`] payloads.
///
/// Used inside `mcp::tool`, `mcp::resource`, `mcp::prompt`, and `mcp::method`
/// handlers to construct MCP-compliant tool, resource, prompt, and JSON-RPC error
/// responses ergonomically.
pub struct McpResponse;

impl McpResponse {
    /// Wrap a declarative [`McpResponseConfig`] into a marked [`DynamicResponse`].
    #[must_use]
    pub fn from_config(config: &McpResponseConfig) -> DynamicResponse {
        let mut headers = FxHashMap::default();
        headers.insert(MCP_RESPONSE_MARKER_HEADER.to_string(), "1".to_string());
        headers.insert("content-type".to_string(), "application/json".to_string());
        let body = serde_json::to_vec(config).unwrap_or_else(|_| b"{}".to_vec());
        DynamicResponse {
            status: Some(StatusCode::OK),
            headers: Some(headers),
            body: bytes::Bytes::from(body),
            ..DynamicResponse::default()
        }
    }

    /// Tool call text response (`content: [{ type: "text", text }]`).
    #[must_use]
    pub fn text(text: impl Into<String>) -> DynamicResponse {
        Self::from_config(&McpResponseConfig {
            text: Some(text.into()),
            ..McpResponseConfig::default()
        })
    }

    /// Tool call structured JSON response (`structuredContent` + serialized text block).
    pub fn json<T: serde::Serialize>(data: &T) -> Result<DynamicResponse, serde_json::Error> {
        let value = serde_json::to_value(data)?;
        Ok(Self::from_config(&McpResponseConfig {
            structured_content: Some(value),
            ..McpResponseConfig::default()
        }))
    }

    /// Tool call response with explicit MCP content blocks.
    #[must_use]
    pub fn content(blocks: Vec<Value>) -> DynamicResponse {
        Self::from_config(&McpResponseConfig {
            content: Some(blocks),
            ..McpResponseConfig::default()
        })
    }

    /// Tool execution error (`isError: true`).
    #[must_use]
    pub fn error(message: impl Into<String>) -> DynamicResponse {
        Self::from_config(&McpResponseConfig {
            text: Some(message.into()),
            is_error: true,
            ..McpResponseConfig::default()
        })
    }

    /// JSON-RPC 2.0 protocol error (`error: { code, message, data? }`).
    #[must_use]
    pub fn rpc_error(
        code: i64,
        message: impl Into<String>,
        data: Option<Value>,
    ) -> DynamicResponse {
        Self::from_config(&McpResponseConfig {
            error: Some(McpRpcErrorConfig {
                code,
                message: message.into(),
                data,
            }),
            ..McpResponseConfig::default()
        })
    }

    /// Resource UTF-8 text response (`contents: [{ uri, mimeType?, text }]`).
    #[must_use]
    pub fn resource_text(
        uri: impl Into<String>,
        text: impl Into<String>,
        mime_type: Option<&str>,
    ) -> DynamicResponse {
        Self::from_config(&McpResponseConfig {
            uri: Some(uri.into()),
            resource_text: Some(text.into()),
            mime_type: mime_type.map(str::to_string),
            ..McpResponseConfig::default()
        })
    }

    /// Resource base64 binary blob response (`contents: [{ uri, mimeType?, blob }]`).
    #[must_use]
    pub fn resource_blob(
        uri: impl Into<String>,
        blob_base64: impl Into<String>,
        mime_type: Option<&str>,
    ) -> DynamicResponse {
        Self::from_config(&McpResponseConfig {
            uri: Some(uri.into()),
            resource_blob: Some(blob_base64.into()),
            mime_type: mime_type.map(str::to_string),
            ..McpResponseConfig::default()
        })
    }

    /// Prompt response (`messages: [...], description?`).
    #[must_use]
    pub fn prompt(messages: Vec<Value>, description: Option<&str>) -> DynamicResponse {
        Self::from_config(&McpResponseConfig {
            messages: Some(messages),
            description: description.map(str::to_string),
            ..McpResponseConfig::default()
        })
    }

    /// Raw JSON-RPC `result` escape hatch for custom MCP methods.
    #[must_use]
    pub fn raw_result(result: Value) -> DynamicResponse {
        Self::from_config(&McpResponseConfig {
            raw_result: Some(result),
            ..McpResponseConfig::default()
        })
    }
}

/// First-class MCP (Model Context Protocol) handler factories.
///
/// Peer of [`http`] and [`graphql`]: creates [`MockDefinition`]s with [`McpMatcher`]
/// predicates that automatically envelope [`McpResponse`] returns into JSON-RPC 2.0.
pub mod mcp {
    use super::*;

    pub use super::McpResponse;

    /// Endpoint-scoped MCP handler builder created by [`link`].
    #[derive(Debug, Clone)]
    pub struct McpLink {
        endpoint: String,
    }

    impl McpLink {
        /// Create a scoped `tools/call` handler for an exact tool name.
        pub fn tool(&self, name: &str, handler: impl IntoHandlerFn) -> MockDefinition {
            let mut mock = tool(name, handler);
            apply_endpoint_scope(&mut mock, &self.endpoint);
            mock
        }

        /// Create a scoped `tools/call` handler matching a tool name regex.
        pub fn tool_regex(
            &self,
            pattern: regex::Regex,
            handler: impl IntoHandlerFn,
        ) -> MockDefinition {
            let mut mock = tool_regex(pattern, handler);
            apply_endpoint_scope(&mut mock, &self.endpoint);
            mock
        }

        /// Create a scoped `resources/read` handler for a literal URI or RFC 6570 URI template.
        pub fn resource(&self, uri: &str, handler: impl IntoHandlerFn) -> MockDefinition {
            let mut mock = resource(uri, handler);
            apply_endpoint_scope(&mut mock, &self.endpoint);
            mock
        }

        /// Create a scoped `prompts/get` handler for an exact prompt name.
        pub fn prompt(&self, name: &str, handler: impl IntoHandlerFn) -> MockDefinition {
            let mut mock = prompt(name, handler);
            apply_endpoint_scope(&mut mock, &self.endpoint);
            mock
        }

        /// Create a scoped handler matching any JSON-RPC MCP method pattern.
        pub fn method(&self, rpc_method: &str, handler: impl IntoHandlerFn) -> MockDefinition {
            let mut mock = method(rpc_method, handler);
            apply_endpoint_scope(&mut mock, &self.endpoint);
            mock
        }
    }

    /// Scope MCP handlers to a specific endpoint URL or path (e.g. `https://mcp.ops.test/mcp`).
    #[must_use]
    pub fn link(endpoint: impl Into<String>) -> McpLink {
        McpLink {
            endpoint: endpoint.into(),
        }
    }

    /// Create an MCP `tools/call` handler for an exact tool name (or glob/regex pattern).
    pub fn tool(name: &str, handler: impl IntoHandlerFn) -> MockDefinition {
        let pat =
            McpPattern::parse(name, false).unwrap_or_else(|_| McpPattern::Exact(name.to_string()));
        build_mcp_mock(
            McpMatcher {
                tool: Some(pat),
                ..McpMatcher::default()
            },
            handler,
            "MCP_TOOL",
        )
    }

    /// Create an MCP `tools/call` handler whose tool name matches `pattern`.
    pub fn tool_regex(pattern: regex::Regex, handler: impl IntoHandlerFn) -> MockDefinition {
        build_mcp_mock(
            McpMatcher {
                tool: Some(McpPattern::Regex(pattern)),
                ..McpMatcher::default()
            },
            handler,
            "MCP_TOOL",
        )
    }

    /// Create an MCP `resources/read` handler for a literal URI or RFC 6570 URI template
    /// (e.g. `"logs://service/{name}"`). Captures are available in `ctx.captures`.
    pub fn resource(uri: &str, handler: impl IntoHandlerFn) -> MockDefinition {
        let pat =
            McpPattern::parse(uri, true).unwrap_or_else(|_| McpPattern::Exact(uri.to_string()));
        build_mcp_mock(
            McpMatcher {
                resource: Some(pat),
                ..McpMatcher::default()
            },
            handler,
            "MCP_RESOURCE",
        )
    }

    /// Create an MCP `prompts/get` handler for a prompt name (or glob/regex pattern).
    pub fn prompt(name: &str, handler: impl IntoHandlerFn) -> MockDefinition {
        let pat =
            McpPattern::parse(name, false).unwrap_or_else(|_| McpPattern::Exact(name.to_string()));
        build_mcp_mock(
            McpMatcher {
                prompt: Some(pat),
                ..McpMatcher::default()
            },
            handler,
            "MCP_PROMPT",
        )
    }

    /// Create an MCP handler matching a JSON-RPC method pattern (e.g. `"tools/list"`, `"ping"`).
    pub fn method(rpc_method: &str, handler: impl IntoHandlerFn) -> MockDefinition {
        let matcher = if rpc_method == "*" {
            McpMatcher::any()
        } else {
            let pat = McpPattern::parse(rpc_method, false)
                .unwrap_or_else(|_| McpPattern::Exact(rpc_method.to_string()));
            McpMatcher {
                method: Some(pat),
                ..McpMatcher::default()
            }
        };
        build_mcp_mock(matcher, handler, "MCP_METHOD")
    }

    fn build_mcp_mock(
        matcher: McpMatcher,
        handler: impl IntoHandlerFn,
        id_prefix: &str,
    ) -> MockDefinition {
        let inner = handler.into_handler_fn();
        let wrapped: HandlerFn = Arc::new(move |mut ctx: RequestContext| {
            let inner = Arc::clone(&inner);
            Box::pin(async move {
                let parsed_body = ctx.body_json.clone().or_else(|| {
                    ctx.body
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                });
                let req_id = parsed_body
                    .as_ref()
                    .and_then(|v| v.get("id"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let rpc_method = parsed_body
                    .as_ref()
                    .and_then(|v| v.get("method"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let params = parsed_body
                    .as_ref()
                    .and_then(|v| v.get("params"))
                    .cloned()
                    .unwrap_or_else(|| json!({}));

                let vars = ctx.vars.get_or_insert_with(serde_json::Map::new);
                if let Some(args) = params.get("arguments") {
                    vars.insert("args".to_string(), args.clone());
                }
                vars.insert(
                    "mcp".to_string(),
                    json!({
                        "id": req_id,
                        "method": rpc_method,
                        "params": params,
                    }),
                );

                let dyn_resp = inner(ctx).await?;
                if dyn_resp.is_fallthrough()
                    || dyn_resp.is_passthrough()
                    || dyn_resp.is_network_error()
                {
                    return Ok(dyn_resp);
                }

                let has_marker = dyn_resp.headers.as_ref().is_some_and(|h| {
                    h.keys()
                        .any(|k| k.eq_ignore_ascii_case(MCP_RESPONSE_MARKER_HEADER))
                });
                if has_marker {
                    let cfg: McpResponseConfig = serde_json::from_slice(&dyn_resp.body)
                        .map_err(|e| crate::mp_err!("Invalid McpResponse payload: {e}"))?;
                    let rpc = render_mcp_config_rpc(&req_id, &rpc_method, &params, &cfg);
                    let mut headers = FxHashMap::default();
                    headers.insert("content-type".to_string(), "application/json".to_string());
                    return Ok(DynamicResponse {
                        status: Some(StatusCode::OK),
                        headers: Some(headers),
                        body: bytes::Bytes::from(rpc.to_string()),
                        ..DynamicResponse::default()
                    });
                }

                Ok(dyn_resp)
            })
        });

        #[cfg(feature = "mcp")]
        let wrapped = crate::mcp::modern::speaking_both_plain(wrapped);
        let mut mock = build_handler_mock(Some(Method::POST), "*", wrapped, id_prefix);
        mock.request.mcp_matcher = Some(matcher);
        mock
    }
}

/// Convenience builders for protocol-agnostic AI / LLM [`DynamicResponse`] payloads.
///
/// Used inside `ai::openai_chat`, `ai::openai_responses`, `ai::anthropic_messages`,
/// and `ai::gemini_generate` handlers; rendered into the exact wire protocol (JSON
/// or live SSE stream) by [`crate::ai::build_ai_handler`].
pub struct AiResponse;

impl AiResponse {
    /// Wrap a declarative [`AiResponseConfig`] into a marked [`DynamicResponse`].
    #[must_use]
    pub fn from_config(config: &AiResponseConfig) -> DynamicResponse {
        let mut headers = FxHashMap::default();
        headers.insert(AI_RESPONSE_MARKER_HEADER.to_string(), "1".to_string());
        headers.insert("content-type".to_string(), "application/json".to_string());
        let body = serde_json::to_vec(config).unwrap_or_else(|_| b"{}".to_vec());
        DynamicResponse {
            status: Some(StatusCode::OK),
            headers: Some(headers),
            body: bytes::Bytes::from(body),
            ..DynamicResponse::default()
        }
    }

    /// Plain assistant text response (honors request `stream` flag automatically).
    #[must_use]
    pub fn text(content: impl Into<String>) -> DynamicResponse {
        Self::from_config(&AiResponseConfig {
            content: Some(content.into()),
            ..AiResponseConfig::default()
        })
    }

    /// Single tool / function call response.
    #[must_use]
    pub fn tool_call(name: impl Into<String>, arguments: Value) -> DynamicResponse {
        Self::tool_calls(vec![AiToolCallConfig {
            id: None,
            name: name.into(),
            arguments,
            argument_chunk_chars: None,
        }])
    }

    /// Multi-tool / parallel function call response.
    #[must_use]
    pub fn tool_calls(calls: Vec<AiToolCallConfig>) -> DynamicResponse {
        Self::from_config(&AiResponseConfig {
            tool_calls: calls,
            ..AiResponseConfig::default()
        })
    }

    /// Assistant response with reasoning / extended thinking + final text.
    #[must_use]
    pub fn thinking(reasoning: impl Into<String>, content: impl Into<String>) -> DynamicResponse {
        Self::from_config(&AiResponseConfig {
            reasoning: Some(reasoning.into()),
            content: Some(content.into()),
            ..AiResponseConfig::default()
        })
    }

    /// Upfront or mid-stream provider fault response (429 rate limit, 529 overloaded, etc.).
    #[must_use]
    pub fn error(fault: AiFaultConfig) -> DynamicResponse {
        Self::from_config(&AiResponseConfig {
            fault: Some(fault),
            ..AiResponseConfig::default()
        })
    }

    /// Explicit streamed token sequence (forces SSE streaming).
    #[must_use]
    pub fn stream(tokens: Vec<String>) -> DynamicResponse {
        Self::from_config(&AiResponseConfig {
            stream: StreamMode::True,
            tokens: Some(tokens),
            ..AiResponseConfig::default()
        })
    }
}

/// First-class AI / LLM handler factories (OpenAI Chat, OpenAI Responses,
/// Anthropic Messages, Google Gemini).
///
/// Peer of [`http`], [`graphql`], and [`mcp`]: produces [`MockDefinition`]s with
/// [`AiMatcher`] predicates and [`StreamingResponse::DynamicStream`] drivers so
/// both `stream: false` JSON and `stream: true` live SSE work automatically.
pub mod ai {
    use super::*;

    pub use super::AiResponse;

    /// Create an OpenAI Chat Completions (`/v1/chat/completions`) handler mock.
    pub fn openai_chat(handler: impl IntoHandlerFn) -> MockDefinition {
        build_ai_mock(
            AiProtocol::OpenaiChat,
            AiMatcher::default(),
            handler,
            "AI_OPENAI_CHAT",
        )
    }

    /// Create an OpenAI Responses API (`/v1/responses`) handler mock.
    pub fn openai_responses(handler: impl IntoHandlerFn) -> MockDefinition {
        build_ai_mock(
            AiProtocol::OpenaiResponses,
            AiMatcher::default(),
            handler,
            "AI_OPENAI_RESPONSES",
        )
    }

    /// Create an Anthropic Messages API (`/v1/messages`) handler mock.
    pub fn anthropic_messages(handler: impl IntoHandlerFn) -> MockDefinition {
        build_ai_mock(
            AiProtocol::Anthropic,
            AiMatcher::default(),
            handler,
            "AI_ANTHROPIC",
        )
    }

    /// Create a Google Gemini (`:generateContent` / `:streamGenerateContent`) handler mock.
    pub fn gemini_generate(handler: impl IntoHandlerFn) -> MockDefinition {
        build_ai_mock(
            AiProtocol::Gemini,
            AiMatcher::default(),
            handler,
            "AI_GEMINI",
        )
    }

    /// Create an AI handler mock with custom [`AiMatcher`] constraints (model, prompt,
    /// `has_tool_result`, `tool_result`, `stream`).
    pub fn matching(
        protocol: AiProtocol,
        matcher: AiMatcher,
        handler: impl IntoHandlerFn,
    ) -> MockDefinition {
        build_ai_mock(protocol, matcher, handler, "AI_CUSTOM")
    }

    fn build_ai_mock(
        protocol: AiProtocol,
        mut matcher: AiMatcher,
        handler: impl IntoHandlerFn,
        id_prefix: &str,
    ) -> MockDefinition {
        matcher.protocol = Some(protocol);
        let inner = handler.into_handler_fn();

        let stream_fn: DynamicStreamFn = {
            let inner = Arc::clone(&inner);
            Arc::new(move |mut ctx: RequestContext| {
                let inner = Arc::clone(&inner);
                Box::pin(async move {
                    let query_str = ctx.uri.split_once('?').map(|(_, q)| q);
                    let info = AiRequestInfo::extract(&ctx.path, query_str, ctx.body_json.as_ref());
                    let vars = ctx.vars.get_or_insert_with(serde_json::Map::new);
                    vars.insert("ai".to_string(), info.to_template_value());

                    let dyn_resp = inner(ctx.clone()).await?;
                    if dyn_resp.is_fallthrough()
                        || dyn_resp.is_passthrough()
                        || dyn_resp.is_network_error()
                    {
                        return Ok(DynamicStreamOutcome::Buffered(dyn_resp));
                    }

                    let has_marker = dyn_resp.headers.as_ref().is_some_and(|h| {
                        h.keys()
                            .any(|k| k.eq_ignore_ascii_case(AI_RESPONSE_MARKER_HEADER))
                    });
                    if has_marker {
                        let mut cfg: AiResponseConfig = serde_json::from_slice(&dyn_resp.body)
                            .map_err(|e| crate::mp_err!("Invalid AiResponse payload: {e}"))?;
                        if cfg.protocol.is_none() {
                            cfg.protocol = Some(protocol);
                        }
                        let driver = crate::ai::build_ai_handler(cfg);
                        return driver(ctx).await;
                    }

                    Ok(DynamicStreamOutcome::Buffered(dyn_resp))
                })
            })
        };

        // Fallback buffered handler so `ResponseGenerator::generate_dynamic` also works.
        let buffered_fn: HandlerFn = {
            let stream_fn = Arc::clone(&stream_fn);
            Arc::new(move |ctx: RequestContext| {
                let stream_fn = Arc::clone(&stream_fn);
                Box::pin(async move {
                    match stream_fn(ctx).await? {
                        DynamicStreamOutcome::Buffered(resp) => Ok(resp),
                        DynamicStreamOutcome::Sse {
                            status,
                            mut headers,
                            mut rx,
                        } => {
                            let mut wire = String::new();
                            while let Some(msg) = rx.recv().await {
                                match msg {
                                    SseSinkMsg::Message(m) => wire.push_str(&format_sse_wire(&m)),
                                    SseSinkMsg::Close => break,
                                    SseSinkMsg::Error => {
                                        return Err(crate::mp_err!("AI SSE stream aborted"));
                                    }
                                }
                            }
                            headers
                                .entry("content-type".to_string())
                                .or_insert_with(|| "text/event-stream; charset=utf-8".to_string());
                            Ok(DynamicResponse {
                                status: Some(status),
                                headers: Some(headers),
                                body: bytes::Bytes::from(wire),
                                ..DynamicResponse::default()
                            })
                        }
                    }
                })
            })
        };

        let mut mock = build_handler_mock(Some(Method::POST), "*", buffered_fn, id_prefix);
        mock.request.ai_matcher = Some(matcher);
        mock.streaming = Some(StreamingResponse::DynamicStream(stream_fn));
        mock
    }
}

/// Convenience builders for [`DynamicResponse`] values.
///
/// Used inside handler functions to construct responses ergonomically.
///
/// # Examples
///
/// ```rust,ignore
/// use ferrimock::handler::HttpResponse;
///
/// // JSON response (200 OK)
/// let resp = HttpResponse::json(&serde_json::json!({"key": "value"}))?;
///
/// // Text with custom status
/// let resp = HttpResponse::text("Not Found").with_status(http::StatusCode::NOT_FOUND);
///
/// // Empty response
/// let resp = HttpResponse::empty(http::StatusCode::NO_CONTENT);
/// ```
pub struct HttpResponse;

impl HttpResponse {
    /// Create a JSON response with status 200.
    ///
    /// Sets `Content-Type: application/json` automatically.
    pub fn json<T: serde::Serialize>(data: &T) -> Result<DynamicResponse, serde_json::Error> {
        let body = serde_json::to_vec(data)?;
        Ok(DynamicResponse {
            status: Some(StatusCode::OK),
            headers: Some(
                std::iter::once(("content-type".to_string(), "application/json".to_string()))
                    .collect(),
            ),
            body: bytes::Bytes::from(body),
            ..DynamicResponse::default()
        })
    }

    /// Create a plain text response with status 200.
    ///
    /// Sets `Content-Type: text/plain` automatically.
    pub fn text(body: impl Into<String>) -> DynamicResponse {
        DynamicResponse {
            status: Some(StatusCode::OK),
            headers: Some(
                std::iter::once(("content-type".to_string(), "text/plain".to_string())).collect(),
            ),
            body: bytes::Bytes::from(body.into()),
            ..DynamicResponse::default()
        }
    }

    /// Create an HTML response with status 200.
    ///
    /// Sets `Content-Type: text/html` automatically.
    pub fn html(body: impl Into<String>) -> DynamicResponse {
        DynamicResponse {
            status: Some(StatusCode::OK),
            headers: Some(
                std::iter::once(("content-type".to_string(), "text/html".to_string())).collect(),
            ),
            body: bytes::Bytes::from(body.into()),
            ..DynamicResponse::default()
        }
    }

    /// Create an empty response with the given status code.
    pub fn empty(status: StatusCode) -> DynamicResponse {
        DynamicResponse {
            status: Some(status),
            ..DynamicResponse::default()
        }
    }
}

/// Extension methods on [`DynamicResponse`] for builder-style construction.
pub trait DynamicResponseExt {
    /// Override the status code.
    #[must_use]
    fn with_status(self, status: StatusCode) -> Self;
    /// Add a header to the response.
    #[must_use]
    fn with_header(self, name: impl Into<String>, value: impl Into<String>) -> Self;
}

impl DynamicResponseExt for DynamicResponse {
    fn with_status(mut self, status: StatusCode) -> Self {
        self.status = Some(status);
        self
    }

    fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers
            .get_or_insert_with(Default::default)
            .insert(name.into(), value.into());
        self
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
    use crate::engine::{MockMatcher, MockRegistry};

    // ---- Path pattern tests ----

    #[tokio::test]
    async fn a_script_of_events_is_played_and_ends() {
        let event = |data: &str| crate::types::SseEvent {
            event: None,
            id: None,
            retry: None,
            delay: None,
            data: SseData::Static(data.to_string()),
        };
        let script = Arc::new(SseScript {
            retry: Some(50),
            keep_alive: None,
            repeat: SseRepeat::Count(2),
            close_after: true,
            upstream: None,
            events: vec![event("one"), event("two")],
        });
        let mut events = play_sse(script, RequestContext::new());
        let mut wire = String::new();
        while let Some(SseSinkMsg::Message(message)) = events.recv().await {
            wire.push_str(&format_sse_wire(&message));
        }
        assert_eq!(
            wire,
            "retry: 50\ndata: one\n\ndata: two\n\ndata: one\n\ndata: two\n\n"
        );
    }

    #[test]
    fn test_path_pattern_simple_param() {
        let pattern = UrlPattern::path_pattern("/users/:id").unwrap();
        assert!(pattern.matches("/users/123"));
        assert!(pattern.matches("/users/abc"));
        assert!(!pattern.matches("/users/123/extra"));
        assert!(!pattern.matches("/users/"));
    }

    #[test]
    fn test_path_pattern_multiple_params() {
        let pattern = UrlPattern::path_pattern("/users/:userId/posts/:postId").unwrap();
        assert!(pattern.matches("/users/1/posts/42"));
        assert!(!pattern.matches("/users/1/posts"));
    }

    #[test]
    fn test_path_pattern_captures() {
        let pattern = UrlPattern::path_pattern("/users/:id").unwrap();
        let captures = pattern.extract_captures("/users/456").unwrap();
        assert_eq!(&captures["id"], "456");
    }

    #[test]
    fn test_path_pattern_multiple_captures() {
        let pattern = UrlPattern::path_pattern("/users/:userId/posts/:postId").unwrap();
        let captures = pattern.extract_captures("/users/7/posts/99").unwrap();
        assert_eq!(&captures["userId"], "7");
        assert_eq!(&captures["postId"], "99");
    }

    #[test]
    fn test_path_pattern_exact_fallback() {
        let pattern = UrlPattern::path_pattern("/api/health").unwrap();
        assert!(pattern.matches("/api/health"));
        assert!(!pattern.matches("/api/healthz"));
    }

    // ---- Handler builder tests ----

    #[test]
    fn test_http_get_creates_mock_definition() {
        let mock = http::get(
            "/users/:id",
            |_ctx| async move { Ok(HttpResponse::text("ok")) },
        );

        assert!(mock.enabled);
        assert_eq!(mock.priority, 100);
        assert_eq!(mock.request.methods.len(), 1);
        assert_eq!(mock.request.methods[0], Method::GET);
        assert!(mock.response.body.is_handler());
    }

    #[test]
    fn test_http_all_matches_any_method() {
        let mock = http::all("/test", |_ctx| async move { Ok(HttpResponse::text("ok")) });

        // Empty methods = match all
        assert!(mock.request.methods.is_empty());
    }

    #[test]
    fn test_handler_ids_are_unique() {
        let mock1 = http::get("/a", |_ctx| async move { Ok(HttpResponse::text("a")) });
        let mock2 = http::get("/b", |_ctx| async move { Ok(HttpResponse::text("b")) });
        assert_ne!(mock1.id, mock2.id);
    }

    #[test]
    fn test_wildcard_path() {
        let mock = http::get("*", |_ctx| async move { Ok(HttpResponse::text("ok")) });
        // Wildcard = empty url_patterns (match all)
        assert!(mock.request.url_patterns.is_empty());
    }

    // ---- HttpResponse builder tests ----

    #[test]
    fn test_mock_response_json() {
        let resp = HttpResponse::json(&serde_json::json!({"key": "value"})).unwrap();
        assert_eq!(resp.status, Some(StatusCode::OK));
        assert_eq!(
            resp.headers.as_ref().unwrap().get("content-type").unwrap(),
            "application/json"
        );
        let body: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["key"], "value");
    }

    #[test]
    fn test_mock_response_text() {
        let resp = HttpResponse::text("hello");
        assert_eq!(resp.status, Some(StatusCode::OK));
        assert_eq!(
            resp.headers.as_ref().unwrap().get("content-type").unwrap(),
            "text/plain"
        );
        assert_eq!(resp.body.as_ref(), b"hello");
    }

    #[test]
    fn test_mock_response_empty() {
        let resp = HttpResponse::empty(StatusCode::NO_CONTENT);
        assert_eq!(resp.status, Some(StatusCode::NO_CONTENT));
        assert!(resp.body.is_empty());
    }

    #[test]
    fn test_dynamic_response_ext_with_status() {
        let resp = HttpResponse::text("err").with_status(StatusCode::BAD_REQUEST);
        assert_eq!(resp.status, Some(StatusCode::BAD_REQUEST));
    }

    #[test]
    fn test_dynamic_response_ext_with_header() {
        let resp = HttpResponse::text("ok").with_header("x-custom", "value");
        assert_eq!(
            resp.headers.as_ref().unwrap().get("x-custom").unwrap(),
            "value"
        );
    }

    // ---- Integration with MockRegistry/MockMatcher ----

    #[tokio::test]
    async fn test_handler_mock_in_registry() {
        let registry = MockRegistry::new();
        let mock = http::get("/api/hello", |_ctx| async move {
            Ok(HttpResponse::json(&serde_json::json!({"msg": "hi"})).unwrap())
        });

        registry.add_mock(mock);
        assert_eq!(registry.len(), 1);

        let matcher = MockMatcher::new(registry);
        let result = matcher.find_match(
            &Method::GET,
            "/api/hello",
            None,
            &::http::HeaderMap::new(),
            None,
        );

        assert!(result.is_some());
        let mock_match = result.unwrap();
        assert!(matches!(
            mock_match.mock.response.body,
            BodySource::Handler { .. }
        ));
    }

    #[tokio::test]
    async fn test_handler_with_params_matching() {
        let registry = MockRegistry::new();
        let mock = http::get(
            "/users/:id",
            |_ctx| async move { Ok(HttpResponse::text("ok")) },
        );

        registry.add_mock(mock);

        let matcher = MockMatcher::new(registry);

        // Should match
        let result = matcher.find_match(
            &Method::GET,
            "/users/123",
            None,
            &::http::HeaderMap::new(),
            None,
        );
        assert!(result.is_some());
        let mock_match = result.unwrap();
        assert_eq!(&mock_match.captures["id"], "123");

        // Should not match wrong method
        let result = matcher.find_match(
            &Method::POST,
            "/users/123",
            None,
            &::http::HeaderMap::new(),
            None,
        );
        assert!(result.is_none());

        // Should not match wrong path
        let result = matcher.find_match(
            &Method::GET,
            "/posts/123",
            None,
            &::http::HeaderMap::new(),
            None,
        );
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_handler_response_generation() {
        use crate::engine::types::ResponseGeneratorExt;

        let registry = MockRegistry::new();
        let mock = http::get("/greet/:name", |ctx: RequestContext| async move {
            let name = ctx
                .captures
                .get("name")
                .cloned()
                .unwrap_or_else(|| "world".to_string());
            Ok(
                HttpResponse::json(&serde_json::json!({"greeting": format!("Hello, {name}!")}))
                    .unwrap(),
            )
        });

        registry.add_mock(mock);
        let matcher = MockMatcher::new(registry);

        let mock_match = matcher
            .find_match(
                &Method::GET,
                "/greet/Alice",
                None,
                &::http::HeaderMap::new(),
                None,
            )
            .unwrap();

        let response = mock_match
            .mock
            .response
            .generate_dynamic(
                "GET",
                "/greet/Alice",
                None,
                &::http::HeaderMap::new(),
                None,
                mock_match.captures,
                None,
            )
            .await
            .unwrap();

        let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["greeting"], "Hello, Alice!");
        assert_eq!(response.status, Some(StatusCode::OK));
    }

    #[tokio::test]
    async fn test_handler_coexists_with_declarative_mocks() {
        let registry = MockRegistry::new();

        // Add a declarative mock (higher priority)
        let declarative = MockDefinition {
            id: "declarative-1".into(),
            priority: 200,
            enabled: true,
            once: false,
            times: None,
            chaos: None,
            scope: None,
            source_file: None,
            request_transforms: None,
            request: RequestMatcher {
                methods: SmallVec::from_elem(Method::GET, 1),
                url_patterns: SmallVec::from_elem(UrlPattern::exact("/api/static"), 1),
                ..RequestMatcher::default()
            },
            response: ResponseGenerator::new(
                StatusCode::OK,
                BodySource::inline(r#"{"static":true}"#),
            ),
            vars: None,
            streaming: None,
        };
        registry.add_mock(declarative);

        // Add a handler mock (lower priority)
        let handler = http::get("/api/dynamic", |_ctx| async move {
            Ok(HttpResponse::json(&serde_json::json!({"dynamic": true})).unwrap())
        });
        registry.add_mock(handler);

        let matcher = MockMatcher::new(registry);

        // Both should match their respective paths
        assert!(
            matcher
                .find_match(
                    &Method::GET,
                    "/api/static",
                    None,
                    &::http::HeaderMap::new(),
                    None
                )
                .is_some()
        );
        assert!(
            matcher
                .find_match(
                    &Method::GET,
                    "/api/dynamic",
                    None,
                    &::http::HeaderMap::new(),
                    None
                )
                .is_some()
        );

        // Neither should match wrong paths
        assert!(
            matcher
                .find_match(
                    &Method::GET,
                    "/api/other",
                    None,
                    &::http::HeaderMap::new(),
                    None
                )
                .is_none()
        );
    }

    // ---- GraphQL handler tests ----

    #[test]
    fn test_graphql_query_handler() {
        let mock = graphql::query("GetUser", |_ctx| async move {
            Ok(HttpResponse::json(&serde_json::json!({"data": {"user": {}}})).unwrap())
        });

        assert!(mock.request.graphql_matcher.is_some());
        let gql = mock.request.graphql_matcher.as_ref().unwrap();
        assert_eq!(gql.operation_name.as_deref(), Some("GetUser"));
        assert!(!gql.match_any);
    }

    #[test]
    fn test_graphql_operation_handler() {
        let mock = graphql::operation(|_ctx| async move {
            Ok(HttpResponse::json(&serde_json::json!({"data": {}})).unwrap())
        });

        let gql = mock.request.graphql_matcher.as_ref().unwrap();
        assert!(gql.match_any);
    }

    // ---- MCP handler tests ----

    #[tokio::test]
    async fn test_mcp_tool_and_link_handlers() {
        use crate::engine::types::ResponseGeneratorExt;

        let registry = MockRegistry::new();
        let ops = mcp::link("https://mcp.ops.test/mcp");
        registry.add_mock(
            ops.tool("deploy_service", |ctx: RequestContext| async move {
                let target = ctx
                    .vars
                    .as_ref()
                    .and_then(|v| v.get("args"))
                    .and_then(|a| a.get("target"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                Ok(McpResponse::json(&json!({ "deployed": target })).unwrap())
            }),
        );
        registry.add_mock(mcp::tool_regex(
            regex::Regex::new("^db_[a-z_]+$").unwrap(),
            |_ctx| async move { Ok(McpResponse::text("db ok")) },
        ));
        registry.add_mock(ops.resource(
            "logs://service/{name}",
            |ctx: RequestContext| async move {
                let name = ctx.captures.get("name").cloned().unwrap_or_default();
                Ok(McpResponse::resource_text(
                    format!("logs://service/{name}"),
                    format!("healthy: {name}"),
                    Some("text/plain"),
                ))
            },
        ));
        registry.add_mock(ops.prompt("incident_brief", |_ctx| async move {
            Ok(McpResponse::prompt(
                vec![
                    json!({ "role": "user", "content": { "type": "text", "text": "Triage now" } }),
                ],
                Some("Incident triage"),
            ))
        }));
        registry.add_mock(ops.method("custom/ping", |_ctx| async move {
            Ok(McpResponse::raw_result(json!({ "pong": true })))
        }));

        let matcher = MockMatcher::new(registry);

        let mut headers = ::http::HeaderMap::new();
        headers.insert(::http::header::HOST, "mcp.ops.test".parse().unwrap());

        // 1. Scoped tool call
        let tool_req = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": { "name": "deploy_service", "arguments": { "target": "prod" } }
        })
        .to_string();
        let m = matcher
            .find_match(
                &Method::POST,
                "/mcp",
                None,
                &headers,
                Some(tool_req.as_bytes()),
            )
            .expect("should match scoped deploy_service tool");
        let resp = m
            .mock
            .response
            .generate_dynamic(
                "POST",
                "/mcp",
                None,
                &headers,
                Some(tool_req.as_bytes()),
                m.captures,
                None,
            )
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["jsonrpc"], "2.0");
        assert_eq!(body["id"], 7);
        assert_eq!(body["result"]["structuredContent"]["deployed"], "prod");

        // 2. Regex tool call
        let db_req = json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": { "name": "db_migrate", "arguments": {} }
        })
        .to_string();
        let m2 = matcher
            .find_match(
                &Method::POST,
                "/mcp",
                None,
                &::http::HeaderMap::new(),
                Some(db_req.as_bytes()),
            )
            .expect("should match db_ regex tool");
        let resp2 = m2
            .mock
            .response
            .generate_dynamic(
                "POST",
                "/mcp",
                None,
                &::http::HeaderMap::new(),
                Some(db_req.as_bytes()),
                m2.captures,
                None,
            )
            .await
            .unwrap();
        let body2: Value = serde_json::from_slice(&resp2.body).unwrap();
        assert_eq!(body2["result"]["content"][0]["text"], "db ok");

        // 3. Resource with URI template capture
        let res_req = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "resources/read",
            "params": { "uri": "logs://service/payments" }
        })
        .to_string();
        let m3 = matcher
            .find_match(
                &Method::POST,
                "/mcp",
                None,
                &headers,
                Some(res_req.as_bytes()),
            )
            .expect("should match resource URI template");
        assert_eq!(
            m3.captures.get("name").map(String::as_str),
            Some("payments")
        );
        let resp3 = m3
            .mock
            .response
            .generate_dynamic(
                "POST",
                "/mcp",
                None,
                &headers,
                Some(res_req.as_bytes()),
                m3.captures,
                None,
            )
            .await
            .unwrap();
        let body3: Value = serde_json::from_slice(&resp3.body).unwrap();
        assert_eq!(body3["result"]["contents"][0]["text"], "healthy: payments");
        assert_eq!(body3["result"]["contents"][0]["mimeType"], "text/plain");

        // 4. Prompt
        let prompt_req = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "prompts/get",
            "params": { "name": "incident_brief", "arguments": {} }
        })
        .to_string();
        let m4 = matcher
            .find_match(
                &Method::POST,
                "/mcp",
                None,
                &headers,
                Some(prompt_req.as_bytes()),
            )
            .expect("should match prompt");
        let resp4 = m4
            .mock
            .response
            .generate_dynamic(
                "POST",
                "/mcp",
                None,
                &headers,
                Some(prompt_req.as_bytes()),
                m4.captures,
                None,
            )
            .await
            .unwrap();
        let body4: Value = serde_json::from_slice(&resp4.body).unwrap();
        assert_eq!(body4["result"]["description"], "Incident triage");
        assert_eq!(
            body4["result"]["messages"][0]["content"]["text"],
            "Triage now"
        );

        // 5. Custom method
        let custom_req = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "custom/ping",
            "params": {}
        })
        .to_string();
        let m5 = matcher
            .find_match(
                &Method::POST,
                "/mcp",
                None,
                &headers,
                Some(custom_req.as_bytes()),
            )
            .expect("should match custom method");
        let resp5 = m5
            .mock
            .response
            .generate_dynamic(
                "POST",
                "/mcp",
                None,
                &headers,
                Some(custom_req.as_bytes()),
                m5.captures,
                None,
            )
            .await
            .unwrap();
        let body5: Value = serde_json::from_slice(&resp5.body).unwrap();
        assert_eq!(body5["result"]["pong"], true);
    }

    // ---- AI handler tests ----

    #[tokio::test]
    async fn test_ai_handlers_buffered_and_streaming() {
        let registry = MockRegistry::new();
        registry.add_mock(ai::openai_chat(|_ctx| async move {
            Ok(AiResponse::text("Hello OpenAI"))
        }));
        registry.add_mock(ai::openai_responses(|_ctx| async move {
            Ok(AiResponse::tool_call("deploy", json!({ "target": "prod" })))
        }));
        registry.add_mock(ai::anthropic_messages(|_ctx| async move {
            Ok(AiResponse::thinking("checking...", "All green"))
        }));
        registry.add_mock(ai::gemini_generate(|_ctx| async move {
            Ok(AiResponse::text("Hello Gemini"))
        }));

        let matcher = MockMatcher::new(registry);

        // OpenAI Chat buffered JSON
        let oai_body = json!({
            "model": "gpt-4o",
            "stream": false,
            "messages": [{ "role": "user", "content": "Hi" }]
        })
        .to_string();
        let m = matcher
            .find_match(
                &Method::POST,
                "/v1/chat/completions",
                None,
                &::http::HeaderMap::new(),
                Some(oai_body.as_bytes()),
            )
            .expect("openai_chat should match");
        let Some(StreamingResponse::DynamicStream(stream_fn)) = &m.mock.streaming else {
            panic!("expected DynamicStream");
        };
        let ctx = RequestContext::from_request(
            "POST",
            "/v1/chat/completions",
            None,
            &::http::HeaderMap::new(),
            Some(oai_body.as_bytes()),
        );
        match stream_fn(ctx).await.unwrap() {
            DynamicStreamOutcome::Buffered(resp) => {
                let v: Value = serde_json::from_slice(&resp.body).unwrap();
                assert_eq!(v["choices"][0]["message"]["content"], "Hello OpenAI");
            }
            DynamicStreamOutcome::Sse { .. } => panic!("expected buffered JSON"),
        }

        // Anthropic streaming SSE
        let anth_body = json!({
            "model": "claude-sonnet-4-5-20250929",
            "stream": true,
            "messages": [{ "role": "user", "content": "Status?" }]
        })
        .to_string();
        let m2 = matcher
            .find_match(
                &Method::POST,
                "/v1/messages",
                None,
                &::http::HeaderMap::new(),
                Some(anth_body.as_bytes()),
            )
            .expect("anthropic_messages should match");
        let Some(StreamingResponse::DynamicStream(stream_fn2)) = &m2.mock.streaming else {
            panic!("expected DynamicStream");
        };
        let ctx2 = RequestContext::from_request(
            "POST",
            "/v1/messages",
            None,
            &::http::HeaderMap::new(),
            Some(anth_body.as_bytes()),
        );
        match stream_fn2(ctx2).await.unwrap() {
            DynamicStreamOutcome::Sse { mut rx, .. } => {
                let mut events = Vec::new();
                while let Some(msg) = rx.recv().await {
                    match msg {
                        SseSinkMsg::Message(m) => events.push(m),
                        SseSinkMsg::Close => break,
                        SseSinkMsg::Error => panic!("unexpected error"),
                    }
                }
                assert!(events.iter().any(|e| e.data.contains("thinking_delta")));
                assert!(events.iter().any(|e| e.data.contains("text_delta")));
            }
            DynamicStreamOutcome::Buffered(_) => panic!("expected SSE stream"),
        }

        // Gemini buffered JSON
        let gem_body = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "Hi" }] }]
        })
        .to_string();
        let m3 = matcher
            .find_match(
                &Method::POST,
                "/v1beta/models/gemini-2.5-flash:generateContent",
                None,
                &::http::HeaderMap::new(),
                Some(gem_body.as_bytes()),
            )
            .expect("gemini_generate should match");
        assert!(m3.mock.request.ai_matcher.is_some());
    }
}
