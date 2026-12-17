//! Declarative `ai:` and `mcp:` mock configuration types.
//!
//! These structs deserialize from YAML/JSON mock collection files and lower into
//! protocol-aware [`crate::types::StreamingResponse::DynamicStream`] handlers
//! under [`crate::ai`].

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::response::parse_duration;

// ---------------------------------------------------------------------------
// Shared helpers: duration & stream mode
// ---------------------------------------------------------------------------

/// Duration specified either as a human string (`"50ms"`, `"1.5s"`) or an
/// integer number of milliseconds (`50`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurationSpec(pub Duration);

impl DurationSpec {
    #[must_use]
    pub const fn as_duration(&self) -> Duration {
        self.0
    }
}

impl From<Duration> for DurationSpec {
    fn from(d: Duration) -> Self {
        Self(d)
    }
}

impl Serialize for DurationSpec {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format!("{}ms", self.0.as_millis()))
    }
}

impl<'de> Deserialize<'de> for DurationSpec {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Millis(u64),
            Text(String),
        }

        match Raw::deserialize(deserializer)? {
            Raw::Millis(ms) => Ok(Self(Duration::from_millis(ms))),
            Raw::Text(text) => parse_duration(&text)
                .map(Self)
                .map_err(serde::de::Error::custom),
        }
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for DurationSpec {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "DurationSpec".into()
    }

    fn json_schema(_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let value = serde_json::json!({
            "description": "Duration as a string (e.g. \"50ms\", \"2s\") or integer milliseconds",
            "oneOf": [
                { "type": "string" },
                { "type": "integer", "minimum": 0 }
            ]
        });
        object_schema(value)
    }
}

/// Whether an AI endpoint responds with SSE streaming or buffered JSON.
///
/// Accepts YAML/JSON `auto`, `true`, `false` (or strings `"true"` / `"false"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StreamMode {
    /// Inspect the incoming request (`body_json.stream == true`, or for Gemini
    /// query `alt=sse` / path containing `streamGenerateContent`).
    #[default]
    Auto,
    /// Always stream SSE.
    True,
    /// Always return a single buffered JSON response.
    False,
}

impl Serialize for StreamMode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Auto => serializer.serialize_str("auto"),
            Self::True => serializer.serialize_bool(true),
            Self::False => serializer.serialize_bool(false),
        }
    }
}

impl<'de> Deserialize<'de> for StreamMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Bool(bool),
            Text(String),
        }

        match Raw::deserialize(deserializer)? {
            Raw::Bool(true) => Ok(Self::True),
            Raw::Bool(false) => Ok(Self::False),
            Raw::Text(s) => match s.trim().to_ascii_lowercase().as_str() {
                "auto" => Ok(Self::Auto),
                "true" | "always" | "yes" => Ok(Self::True),
                "false" | "never" | "no" => Ok(Self::False),
                other => Err(serde::de::Error::custom(format!(
                    "invalid stream mode '{other}': expected auto, true, or false"
                ))),
            },
        }
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for StreamMode {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "StreamMode".into()
    }

    fn json_schema(_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let value = serde_json::json!({
            "description": "Streaming mode: \"auto\" (follow request), true, or false",
            "oneOf": [
                { "type": "string", "enum": ["auto", "true", "false"] },
                { "type": "boolean" }
            ]
        });
        object_schema(value)
    }
}

// ---------------------------------------------------------------------------
// AI / LLM mock configuration
// ---------------------------------------------------------------------------

/// Supported AI/LLM wire protocols.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AiProtocol {
    /// OpenAI Chat Completions (`/v1/chat/completions`).
    OpenaiChat,
    /// OpenAI Responses API (`/v1/responses`).
    OpenaiResponses,
    /// Anthropic Messages API (`/v1/messages`).
    Anthropic,
    /// Google Gemini (`:generateContent` / `:streamGenerateContent`).
    Gemini,
}

/// How response text is split into streamed tokens.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ChunkByConfig {
    /// Split on word boundaries while preserving exact whitespace.
    #[default]
    Word,
    /// Emit one Unicode scalar character per chunk.
    Char,
    /// Emit fixed-size chunks of N Unicode scalar characters.
    FixedChars(usize),
    /// Emit an explicit list of token strings verbatim.
    Explicit(Vec<String>),
}

/// Deterministic token streaming cadence configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CadenceConfig {
    /// Time-to-first-token delay before the first streamed chunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft: Option<DurationSpec>,

    /// Fixed delay between subsequent tokens (takes precedence over `tokens_per_sec`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inter_token: Option<DurationSpec>,

    /// Target token generation rate (tokens per second).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_sec: Option<f64>,

    /// Maximum deterministic jitter added per token using SplitMix64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jitter: Option<DurationSpec>,

    /// Deterministic PRNG seed for jitter reproducibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,

    /// Token chunking strategy (`word`, `char`, `{ fixed_chars: N }`, `{ explicit: [...] }`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_by: Option<ChunkByConfig>,
}

/// Simulated tool / function call emitted by an AI mock.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AiToolCallConfig {
    /// Tool call identifier (`call_...` / `toolu_...` / `fc_...`). Auto-generated if omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,

    /// Function/tool name (supports Tera templates).
    pub name: String,

    /// Tool arguments (JSON object or JSON string; strings are template-rendered).
    #[serde(default = "default_empty_object")]
    pub arguments: Value,

    /// Number of characters per streamed argument delta chunk (default 16).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_chunk_chars: Option<usize>,
}

/// Token usage overrides for AI responses.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AiUsageConfig {
    #[serde(
        default,
        alias = "input_tokens",
        skip_serializing_if = "Option::is_none"
    )]
    pub prompt_tokens: Option<u64>,

    #[serde(
        default,
        alias = "output_tokens",
        skip_serializing_if = "Option::is_none"
    )]
    pub completion_tokens: Option<u64>,

    #[serde(
        default,
        alias = "thoughts_tokens",
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_tokens: Option<u64>,
}

/// Rate-limit header overrides for AI provider responses.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AiRateLimitConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_requests: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_tokens: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

/// Fault kind for AI failure injection (upfront or mid-stream).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AiFaultKind {
    /// Rate limit exceeded (429 + Retry-After).
    RateLimit,
    /// Context window exceeded (400).
    ContextLength,
    /// Upstream overloaded (Anthropic 529 / Gemini 429 / OpenAI 503).
    Overloaded,
    /// Internal server error (500).
    ServerError,
    /// Abort the HTTP stream mid-flight with a transport error.
    Abort,
    /// Emit a protocol-native mid-stream error event (e.g. `response.failed`, Anthropic `event: error`).
    MidStreamError,
}

/// Fault injection configuration for AI mocks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AiFaultConfig {
    /// Fault category.
    pub kind: AiFaultKind,

    /// Optional explicit HTTP status override for upfront errors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,

    /// Custom error message (supports templates).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,

    /// Provider-specific error code override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,

    /// Provider-specific error type override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_type: Option<String>,

    /// `Retry-After` header value in seconds (for 429 / 529 faults).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<u64>,

    /// If set, stream `after_tokens` content tokens normally before firing the fault mid-stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_tokens: Option<usize>,
}

/// Top-level `ai:` block on a [`super::MockConfig`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AiConfig {
    /// Wire protocol (`openai_chat`, `openai_responses`, `anthropic`, `gemini`).
    pub protocol: AiProtocol,

    /// Model name to report (supports Tera templates; defaults to request model or provider default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    /// Streaming behavior: `auto` (default), `true`, or `false`.
    #[serde(default)]
    pub stream: StreamMode,

    /// Assistant response text (supports Tera templates).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,

    /// Explicit token list shorthand (overrides `cadence.chunk_by`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Vec<String>>,

    /// Reasoning / thinking text (OpenAI `reasoning_content`, Anthropic `thinking`, Gemini `thought: true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,

    /// Thinking signature for Anthropic extended thinking `signature_delta`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_signature: Option<String>,

    /// Tool / function calls to emit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<AiToolCallConfig>,

    /// Explicit finish/stop reason override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,

    /// Token usage counts override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AiUsageConfig>,

    /// Deterministic token streaming cadence.
    #[serde(default)]
    pub cadence: CadenceConfig,

    /// Provider rate-limit headers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<AiRateLimitConfig>,

    /// Enable stateful `previous_response_id` tracking (`openai_responses`).
    #[serde(default)]
    pub stateful: bool,

    /// When `stateful: true`, return 404 if `previous_response_id` is unknown.
    #[serde(default, alias = "strict")]
    pub strict_state: bool,

    /// Optional upfront or mid-stream fault injection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault: Option<AiFaultConfig>,

    /// Extra HTTP headers added to every response.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

// ---------------------------------------------------------------------------
// MCP Streamable HTTP mock configuration
// ---------------------------------------------------------------------------

/// Session lifecycle and resumability settings for an MCP server mock.
#[derive(Debug, Clone, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Serialize, Deserialize)]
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

/// An MCP tool definition exposed via `tools/list` and invoked via `tools/call`.
#[derive(Debug, Clone, Serialize, Deserialize)]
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

    /// Shorthand text returned as `[{ "type": "text", "text": "..." }]` (supports templates).
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
    #[serde(default, alias = "isError")]
    pub is_error: bool,

    /// Progress notifications emitted when client passes `_meta.progressToken`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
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

/// An MCP resource exposed via `resources/list` and `resources/read`.
#[derive(Debug, Clone, Serialize, Deserialize)]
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

/// An MCP resource URI template exposed via `resources/templates/list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpPromptArgConfig {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
}

/// An MCP prompt exposed via `prompts/list` and `prompts/get`.
#[derive(Debug, Clone, Serialize, Deserialize)]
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

/// Top-level `mcp:` block on a [`super::MockConfig`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpConfig {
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

    /// Tools exposed by this MCP server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<McpToolConfig>,

    /// Static/templated resources exposed by this MCP server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<McpResourceConfig>,

    /// Resource URI templates exposed by `resources/templates/list`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resource_templates: Vec<McpResourceTemplateConfig>,

    /// Prompts exposed by `prompts/list` and `prompts/get`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompts: Vec<McpPromptConfig>,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            server_name: default_mcp_server_name(),
            server_version: default_mcp_server_version(),
            protocol_version: None,
            instructions: None,
            sessions: McpSessionsConfig::default(),
            auth: None,
            tools: Vec::new(),
            resources: Vec::new(),
            resource_templates: Vec::new(),
            prompts: Vec::new(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_event_buffer_size() -> usize {
    256
}

fn default_bearer_methods() -> Vec<String> {
    vec!["header".to_string()]
}

fn default_log_level() -> String {
    "info".to_string()
}

fn default_sampling_max_tokens() -> u64 {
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

#[cfg(feature = "schema")]
fn object_schema(value: Value) -> schemars::Schema {
    if let Value::Object(map) = value {
        map.into()
    } else {
        serde_json::Map::new().into()
    }
}
