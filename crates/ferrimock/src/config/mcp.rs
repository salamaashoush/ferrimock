//! Declarative MCP (Model Context Protocol) configuration types.
//!
//! Covers:
//! - [`McpServeOptions`]: `serve: { protocol: mcp, mcp: { ... } }`
//! - [`McpMatchConfig`]: `match: { mcp: ... }`
//! - [`McpResponseConfig`]: `response: { mcp: ... }` (and `states: { <state>: { mcp: ... } }`)

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::ai::DurationSpec;
use crate::types::{McpMatcher, McpPattern};

// ---------------------------------------------------------------------------
// Match configuration (`match.mcp`)
// ---------------------------------------------------------------------------

/// Structured MCP matcher fields (boxed inside [`McpMatchConfig::Structured`] to keep
/// `MatchConfig` and `MockConfig` compact on the stack).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpMatchStructured {
    /// JSON-RPC method pattern (`"tools/call"`, `"resources/*"`, `"~^tasks/"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// Tool name pattern (`"deploy_service"`, `"deploy_*"`, `"~^db_"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Resource URI or RFC 6570 URI template (`"logs://service/{name}"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// Prompt name pattern (`"incident_brief"`, `"incident_*"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Exact / regex (`~...`) constraints on `params.arguments` (supports dot paths).
    #[serde(default, skip_serializing_if = "FxHashMap::is_empty")]
    #[allow(clippy::disallowed_types)]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "std::collections::HashMap<String, serde_json::Value>")
    )]
    pub arguments: FxHashMap<String, Value>,
    /// Exact / regex (`~...`) constraints on `params` (supports dot paths).
    #[serde(default, skip_serializing_if = "FxHashMap::is_empty")]
    #[allow(clippy::disallowed_types)]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "std::collections::HashMap<String, serde_json::Value>")
    )]
    pub params: FxHashMap<String, Value>,
}

/// Declarative MCP request matcher under `match.mcp`.
///
/// Supports either:
/// - Simple string: `"*"` (any MCP request), `"tools/call"` / `"resources/read"` /
///   `"prompts/get"` / `"initialize"` / `"ping"` / `"notifications/*"` (method),
///   or a bare tool name like `"deploy_service"`.
/// - Structured object: `{ method, tool, resource, prompt, arguments, params }`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum McpMatchConfig {
    /// Shorthand string: `"*"`, an MCP method (`"tools/call"`), or a tool name (`"deploy_service"`).
    Simple(String),
    /// Structured MCP matcher.
    Structured(Box<McpMatchStructured>),
}

impl McpMatchConfig {
    /// Compile into a runtime [`McpMatcher`].
    pub fn into_mcp_matcher(self) -> crate::Result<McpMatcher> {
        match self {
            Self::Simple(raw) => {
                let s = raw.trim();
                if s.is_empty() {
                    return Err(crate::mp_err!("match.mcp cannot be empty"));
                }
                if s == "*" {
                    return Ok(McpMatcher::any());
                }
                if s.contains('/') || matches!(s, "initialize" | "ping") {
                    Ok(McpMatcher {
                        method: Some(McpPattern::parse(s, false)?),
                        ..McpMatcher::default()
                    })
                } else {
                    Ok(McpMatcher {
                        tool: Some(McpPattern::parse(s, false)?),
                        ..McpMatcher::default()
                    })
                }
            }
            Self::Structured(boxed) => {
                let McpMatchStructured {
                    method,
                    tool,
                    resource,
                    prompt,
                    arguments,
                    params,
                } = *boxed;
                if method.is_none()
                    && tool.is_none()
                    && resource.is_none()
                    && prompt.is_none()
                    && arguments.is_empty()
                    && params.is_empty()
                {
                    return Err(crate::mp_err!(
                        "match.mcp requires at least one of method, tool, resource, prompt, arguments, or params"
                    ));
                }
                Ok(McpMatcher {
                    match_any: false,
                    method: method
                        .as_deref()
                        .map(|s| McpPattern::parse(s, false))
                        .transpose()?,
                    tool: tool
                        .as_deref()
                        .map(|s| McpPattern::parse(s, false))
                        .transpose()?,
                    resource: resource
                        .as_deref()
                        .map(|s| McpPattern::parse(s, true))
                        .transpose()?,
                    prompt: prompt
                        .as_deref()
                        .map(|s| McpPattern::parse(s, false))
                        .transpose()?,
                    arguments,
                    params,
                })
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Response configuration (`response.mcp`)
// ---------------------------------------------------------------------------

/// Explicit JSON-RPC error returned by `response.mcp.error`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpRpcErrorConfig {
    /// JSON-RPC 2.0 error code (e.g. `-32602`, `-32002`, `-32000`).
    pub code: i64,
    /// Human-readable error message (supports Tera templates).
    pub message: String,
    /// Optional structured error data (supports Tera templates).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Declarative MCP response under `response.mcp` (and per-state `states.<state>.mcp`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpResponseConfig {
    /// Shorthand text returned as tool `content: [{ "type": "text", "text": "..." }]` (supports templates).
    #[serde(default, alias = "result", skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,

    /// Explicit MCP content array for `tools/call` (supports templates in string values).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<Value>>,

    /// Structured tool output (`structuredContent`, MCP 2025-06-18 / 2025-11-25; supports templates).
    #[serde(
        default,
        alias = "structuredContent",
        skip_serializing_if = "Option::is_none"
    )]
    pub structured_content: Option<Value>,

    /// Mark tool execution result with `isError: true`.
    #[serde(default, alias = "isError", skip_serializing_if = "is_false")]
    pub is_error: bool,

    /// Resource UTF-8 text content for `resources/read` overrides (supports templates).
    #[serde(
        default,
        alias = "resourceText",
        skip_serializing_if = "Option::is_none"
    )]
    pub resource_text: Option<String>,

    /// Resource base64 binary blob for `resources/read` overrides.
    #[serde(
        default,
        alias = "resourceBlob",
        skip_serializing_if = "Option::is_none"
    )]
    pub resource_blob: Option<String>,

    /// Resource MIME type for `resources/read` overrides.
    #[serde(default, alias = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,

    /// Explicit resource URI (defaults to the requested `params.uri`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,

    /// Prompt messages for `prompts/get` overrides (supports templates).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<Vec<Value>>,

    /// Optional description (for `prompts/get` or dynamic catalog contribution).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Optional human title (for dynamic `tools/list` catalog contribution).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,

    /// Optional `inputSchema` for dynamic `tools/list` catalog contribution & strict validation.
    #[serde(
        default,
        alias = "inputSchema",
        skip_serializing_if = "Option::is_none"
    )]
    pub input_schema: Option<Value>,

    /// Optional `outputSchema` for dynamic `tools/list` catalog contribution.
    #[serde(
        default,
        alias = "outputSchema",
        skip_serializing_if = "Option::is_none"
    )]
    pub output_schema: Option<Value>,

    /// Raw JSON-RPC `result` object (escape hatch for custom MCP methods).
    #[serde(default, alias = "rawResult", skip_serializing_if = "Option::is_none")]
    pub raw_result: Option<Value>,

    /// Explicit JSON-RPC error payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<McpRpcErrorConfig>,

    /// Progress notifications emitted when client passes `_meta.progressToken`.
    #[serde(
        default,
        alias = "progress_steps",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub progress: Vec<McpProgressStepConfig>,

    /// Log notifications (`notifications/message`) emitted during execution.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<McpLogConfig>,

    /// Optional server-initiated `elicitation/create` round-trip during execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elicitation: Option<McpElicitationConfig>,

    /// Optional server-initiated `sampling/createMessage` round-trip during execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampling: Option<McpSamplingConfig>,
}

impl McpResponseConfig {
    /// Returns true if this MCP response emits streaming notifications or server-initiated RPCs.
    #[must_use]
    pub fn has_streaming_work(&self, has_progress_token: bool) -> bool {
        !self.logs.is_empty()
            || (has_progress_token && !self.progress.is_empty())
            || self.elicitation.is_some()
            || self.sampling.is_some()
    }
}

// ---------------------------------------------------------------------------
// Serve options (`serve: { protocol: mcp, mcp: { ... } }`)
// ---------------------------------------------------------------------------

/// Session lifecycle and resumability settings for an MCP server mount.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpSessionsConfig {
    /// Enable `Mcp-Session-Id` issuance and tracking (default `true`).
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Require `Mcp-Session-Id` on all non-`initialize` requests (default `true`; missing -> 400).
    #[serde(default = "default_true")]
    pub required: bool,

    /// Capacity of the per-session event ring buffer for `Last-Event-ID` replay (default 256).
    #[serde(default = "default_event_buffer_size")]
    pub event_buffer_size: usize,
}

impl Default for McpSessionsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            required: true,
            event_buffer_size: default_event_buffer_size(),
        }
    }
}

/// OAuth 2.1 Protected Resource Metadata (RFC 9728) & Bearer enforcement for MCP.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpAuthConfig {
    /// Protected resource identifier URL (RFC 9728 `resource`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,

    /// Authorization server issuer URLs (RFC 9728 `authorization_servers`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authorization_servers: Vec<String>,

    /// Supported OAuth scopes (RFC 9728 `scopes_supported`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes_supported: Vec<String>,

    /// Supported bearer methods (default `["header"]`).
    #[serde(default = "default_bearer_methods")]
    pub bearer_methods_supported: Vec<String>,

    /// Explicit `resource_metadata` URL advertised in `WWW-Authenticate: Bearer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_metadata_url: Option<String>,

    /// Enforce `Authorization: Bearer <token>` on MCP requests (default `true`).
    #[serde(default = "default_true")]
    pub require_bearer: bool,

    /// Optional allow-list of valid bearer tokens (empty = accept any non-empty Bearer token).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub valid_tokens: Vec<String>,
}

/// One progress notification step emitted during `tools/call`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpProgressStepConfig {
    pub progress: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay: Option<DurationSpec>,
}

/// Log notification emitted via `notifications/message` during `tools/call`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpLogConfig {
    #[serde(default = "default_log_level")]
    pub level: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logger: Option<String>,
    pub data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay: Option<DurationSpec>,
}

/// Server-initiated `elicitation/create` request sent during `tools/call`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpElicitationConfig {
    /// Human-readable prompt message shown to the client.
    pub message: String,

    /// JSON Schema for the requested client form input (`requestedSchema`).
    #[serde(
        default = "default_empty_object",
        alias = "requestedSchema",
        alias = "schema"
    )]
    pub requested_schema: Value,

    /// How long to wait for the client's JSON-RPC POST response (default 5s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<DurationSpec>,
}

/// Server-initiated `sampling/createMessage` request sent during `tools/call`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpSamplingConfig {
    /// Sampling conversation messages.
    #[serde(default)]
    pub messages: Vec<Value>,

    /// Maximum tokens requested from the client's model (default 128).
    #[serde(default = "default_sampling_max_tokens", alias = "maxTokens")]
    pub max_tokens: u64,

    /// Optional system prompt for sampling.
    #[serde(
        default,
        alias = "systemPrompt",
        skip_serializing_if = "Option::is_none"
    )]
    pub system_prompt: Option<String>,

    /// How long to wait for the client's JSON-RPC POST response (default 5s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<DurationSpec>,
}

/// MCP 2025-11-25 tool behavioral annotations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpToolAnnotationsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(
        default,
        alias = "readOnlyHint",
        skip_serializing_if = "Option::is_none"
    )]
    pub read_only_hint: Option<bool>,
    #[serde(
        default,
        alias = "destructiveHint",
        skip_serializing_if = "Option::is_none"
    )]
    pub destructive_hint: Option<bool>,
    #[serde(
        default,
        alias = "idempotentHint",
        skip_serializing_if = "Option::is_none"
    )]
    pub idempotent_hint: Option<bool>,
    #[serde(
        default,
        alias = "openWorldHint",
        skip_serializing_if = "Option::is_none"
    )]
    pub open_world_hint: Option<bool>,
}

/// MCP 2025-11-25 tool execution hints (e.g. task support).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpToolExecutionConfig {
    #[serde(
        default,
        alias = "taskSupport",
        skip_serializing_if = "Option::is_none"
    )]
    pub task_support: Option<String>,
}

/// An inline MCP tool definition exposed via `serve: { protocol: mcp, mcp: { tools: [...] } }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpToolConfig {
    pub name: String,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    #[serde(default = "default_tool_input_schema", alias = "inputSchema")]
    pub input_schema: Value,

    #[serde(
        default,
        alias = "outputSchema",
        skip_serializing_if = "Option::is_none"
    )]
    pub output_schema: Option<Value>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<McpToolAnnotationsConfig>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<McpToolExecutionConfig>,

    /// Shorthand text returned as `[{ "type": "text", "text": "..." }]` (supports templates).
    #[serde(default, alias = "text", skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,

    /// Explicit MCP content array (supports templates in string values).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<Value>>,

    /// Structured tool output (`structuredContent`, MCP 2025-06-18 / 2025-11-25; supports templates).
    #[serde(
        default,
        alias = "structuredContent",
        skip_serializing_if = "Option::is_none"
    )]
    pub structured_content: Option<Value>,

    /// Mark the tool execution result with `isError: true`.
    #[serde(default, alias = "isError", skip_serializing_if = "is_false")]
    pub is_error: bool,

    /// Progress notifications emitted when client passes `_meta.progressToken`.
    #[serde(default, alias = "progress", skip_serializing_if = "Vec::is_empty")]
    pub progress_steps: Vec<McpProgressStepConfig>,

    /// Log notifications emitted during tool execution.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<McpLogConfig>,

    /// Optional server-initiated `elicitation/create` round-trip during execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elicitation: Option<McpElicitationConfig>,

    /// Optional server-initiated `sampling/createMessage` round-trip during execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampling: Option<McpSamplingConfig>,
}

impl McpToolConfig {
    /// Convert inline tool response fields into a uniform [`McpResponseConfig`].
    #[must_use]
    pub fn to_response_config(&self) -> McpResponseConfig {
        McpResponseConfig {
            text: self.result.clone(),
            content: self.content.clone(),
            structured_content: self.structured_content.clone(),
            is_error: self.is_error,
            description: self.description.clone(),
            title: self.title.clone(),
            input_schema: Some(self.input_schema.clone()),
            output_schema: self.output_schema.clone(),
            progress: self.progress_steps.clone(),
            logs: self.logs.clone(),
            elicitation: self.elicitation.clone(),
            sampling: self.sampling.clone(),
            ..McpResponseConfig::default()
        }
    }
}

/// An MCP resource exposed via `resources/list` and `resources/read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpResourceConfig {
    pub uri: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, alias = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// UTF-8 text content (supports templates).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Base64-encoded binary blob content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
}

impl McpResourceConfig {
    /// Convert inline resource content into a uniform [`McpResponseConfig`].
    #[must_use]
    pub fn to_response_config(&self) -> McpResponseConfig {
        McpResponseConfig {
            uri: Some(self.uri.clone()),
            mime_type: self.mime_type.clone(),
            resource_text: self.text.clone(),
            resource_blob: self.blob.clone(),
            description: self.description.clone(),
            ..McpResponseConfig::default()
        }
    }
}

/// An MCP resource URI template exposed via `resources/templates/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpResourceTemplateConfig {
    #[serde(alias = "uriTemplate")]
    pub uri_template: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, alias = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// Prompt argument metadata for `prompts/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpPromptArgConfig {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
}

/// An MCP prompt exposed via `prompts/list` and `prompts/get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpPromptConfig {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<McpPromptArgConfig>,
    /// Prompt message array (`[{ role: "user", content: { type: "text", text: "..." } }]`).
    #[serde(default)]
    pub messages: Vec<Value>,
}

impl McpPromptConfig {
    /// Convert inline prompt into a uniform [`McpResponseConfig`].
    #[must_use]
    pub fn to_response_config(&self) -> McpResponseConfig {
        McpResponseConfig {
            description: self.description.clone(),
            messages: Some(self.messages.clone()),
            ..McpResponseConfig::default()
        }
    }
}

/// Protocol-specific options under `serve: { protocol: mcp, mcp: { ... } }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpServeOptions {
    /// Server name reported in `initialize` `serverInfo.name`.
    #[serde(default = "default_mcp_server_name")]
    pub server_name: String,

    /// Server version reported in `initialize` `serverInfo.version`.
    #[serde(default = "default_mcp_server_version")]
    pub server_version: String,

    /// Default MCP protocol version (default `"2025-11-25"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,

    /// Optional server instructions returned in `initialize`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,

    /// Session lifecycle and resumability configuration.
    #[serde(default)]
    pub sessions: McpSessionsConfig,

    /// Optional OAuth 2.1 Protected Resource Metadata & Bearer auth enforcement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<McpAuthConfig>,

    /// Optional page size for cursor pagination on `tools/list`, `resources/list`, `prompts/list`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<usize>,

    /// Origins a browser may call this server from, besides loopback ones
    /// (e.g. `"https://app.example.com"`, or `"*"` for any). Requests without
    /// an `Origin` header are never refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_origins: Vec<String>,

    /// Inline tools exposed by this MCP server (expanded to `<id>#tool:<name>` mocks).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<McpToolConfig>,

    /// Inline static/templated resources exposed by this MCP server (expanded to `<id>#resource:<name>` mocks).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<McpResourceConfig>,

    /// Resource URI templates exposed by `resources/templates/list`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resource_templates: Vec<McpResourceTemplateConfig>,

    /// Inline prompts exposed by `prompts/list` and `prompts/get` (expanded to `<id>#prompt:<name>` mocks).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompts: Vec<McpPromptConfig>,
}

impl Default for McpServeOptions {
    fn default() -> Self {
        Self {
            server_name: default_mcp_server_name(),
            server_version: default_mcp_server_version(),
            protocol_version: None,
            instructions: None,
            sessions: McpSessionsConfig::default(),
            auth: None,
            page_size: None,
            allowed_origins: Vec::new(),
            tools: Vec::new(),
            resources: Vec::new(),
            resource_templates: Vec::new(),
            prompts: Vec::new(),
        }
    }
}

const fn default_true() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(v: &bool) -> bool {
    !*v
}

const fn default_event_buffer_size() -> usize {
    256
}

fn default_bearer_methods() -> Vec<String> {
    vec!["header".to_string()]
}

fn default_log_level() -> String {
    "info".to_string()
}

const fn default_sampling_max_tokens() -> u64 {
    128
}

fn default_empty_object() -> Value {
    Value::Object(serde_json::Map::new())
}

fn default_tool_input_schema() -> Value {
    serde_json::json!({
        "type": "object",
        "properties": {}
    })
}

fn default_mcp_server_name() -> String {
    "ferrimock-mcp".to_string()
}

fn default_mcp_server_version() -> String {
    "1.0.0".to_string()
}
