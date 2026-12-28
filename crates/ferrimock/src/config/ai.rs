//! Declarative AI / LLM mock configuration types (`match.ai` and `response.ai`).
//!
//! Strictly LLM provider configuration (OpenAI Chat, OpenAI Responses, Anthropic
//! Messages, Google Gemini). MCP configuration lives in [`super::mcp`].

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::duration::DurationSpec;
use crate::types::{AiMatcher, AiStringPattern, AiTextPattern};

// ---------------------------------------------------------------------------
// Shared helpers: duration & stream mode
// ---------------------------------------------------------------------------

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
// AI / LLM request matcher (`match.ai`)
// ---------------------------------------------------------------------------

/// Declarative AI / LLM request matcher under `match.ai`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AiMatchConfig {
    /// Optional wire protocol filter (`openai_chat`, `openai_responses`, `anthropic`, `gemini`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<AiProtocol>,

    /// Model name matcher (exact, glob `*`/`?`, or `~regex`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,

    /// Last user prompt matcher (case-insensitive substring, `=exact`, or `~regex`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,

    /// System / developer instruction matcher (case-insensitive substring, `=exact`, or `~regex`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,

    /// Tool/function result name or call-id matcher (exact, glob, or `~regex`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_result: Option<String>,

    /// Whether the conversation carries at least one tool result (`true` / `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_tool_result: Option<bool>,

    /// Whether the client requested streaming (`true` / `false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
}

impl AiMatchConfig {
    /// Compile into a runtime [`AiMatcher`].
    pub fn into_ai_matcher(self) -> crate::Result<AiMatcher> {
        if self.protocol.is_none()
            && self.model.is_none()
            && self.prompt.is_none()
            && self.system.is_none()
            && self.tool_result.is_none()
            && self.has_tool_result.is_none()
            && self.stream.is_none()
        {
            return Err(crate::mp_err!(
                "match.ai requires at least one of protocol, model, prompt, system, tool_result, has_tool_result, or stream"
            ));
        }

        Ok(AiMatcher {
            protocol: self.protocol,
            model: self
                .model
                .as_deref()
                .map(AiStringPattern::parse)
                .transpose()?,
            prompt: self
                .prompt
                .as_deref()
                .map(AiTextPattern::parse)
                .transpose()?,
            system: self
                .system
                .as_deref()
                .map(AiTextPattern::parse)
                .transpose()?,
            tool_result: self
                .tool_result
                .as_deref()
                .map(AiStringPattern::parse)
                .transpose()?,
            has_tool_result: self.has_tool_result,
            stream: self.stream,
        })
    }
}

// ---------------------------------------------------------------------------
// AI / LLM response configuration (`response.ai`)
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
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

    /// Optional trigger probability in `0.0..=1.0` (defaults to `1.0`, deterministic via SplitMix64).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate: Option<f64>,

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

/// Declarative AI / LLM response under `response.ai`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AiResponseConfig {
    /// Optional wire protocol (`openai_chat`, `openai_responses`, `anthropic`, `gemini`).
    /// When omitted, automatically inferred from the incoming request path & body (fallback: `openai_chat`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<AiProtocol>,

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
    #[serde(default)]
    pub strict_state: bool,

    /// Optional upfront or mid-stream fault injection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault: Option<AiFaultConfig>,
}

impl AiResponseConfig {
    /// What `AiResponse.text("hi", { model: "m" })` and the others of it make:
    /// `made` is `text`, and `args` are what it was called with. The options are
    /// those of `response.ai` in a file.
    ///
    /// # Errors
    ///
    /// Returns an error where there is no such option, or the value is wrong.
    pub fn from_code(made: &str, args: Vec<Value>) -> crate::Result<Self> {
        const FAULT: [&str; 8] = [
            "kind",
            "rate",
            "status",
            "message",
            "code",
            "errorType",
            "retryAfter",
            "afterTokens",
        ];
        let mut args = args.into_iter();
        let mut next = || args.next().filter(|held| !held.is_null());
        let mut said: Vec<(&str, Value)> = Vec::new();
        match made {
            "text" => said.extend(next().map(|content| ("content", content))),
            "thinking" => {
                said.extend(next().map(|reasoning| ("reasoning", reasoning)));
                said.extend(next().map(|content| ("content", content)));
            }
            "toolCall" => {
                let mut call = serde_json::Map::new();
                call.extend(next().map(|name| ("name".to_string(), name)));
                call.extend(next().map(|given| ("arguments".to_string(), given)));
                said.push(("toolCalls", vec![Value::from(call)].into()));
            }
            "toolCalls" => said.extend(next().map(|calls| ("toolCalls", calls))),
            "stream" => {
                said.push(("stream", true.into()));
                said.extend(next().map(|sent| {
                    let name = if sent.is_array() { "tokens" } else { "content" };
                    (name, sent)
                }));
            }
            "error" => {}
            _ => return Err(crate::mp_err!("there is no `AiResponse.{made}`")),
        }
        let mut options = match next() {
            Some(Value::Object(options)) => options,
            None => serde_json::Map::new(),
            Some(_) => {
                return Err(crate::mp_err!(
                    "the options of `AiResponse.{made}` are an object"
                ));
            }
        };
        options.retain(|_, held| !held.is_null());
        if made == "error" {
            let of_it = FAULT.iter();
            let of_it =
                of_it.filter_map(|name| Some(((*name).to_string(), options.remove(*name)?)));
            said.push(("fault", of_it.collect::<serde_json::Map<_, _>>().into()));
        }
        if made == "toolCall"
            && let Some((_, Value::Array(calls))) = said.first_mut()
            && let Some(call) = calls.first_mut().and_then(Value::as_object_mut)
        {
            for name in ["id", "argumentChunkChars"] {
                call.extend(options.remove(name).map(|held| (name.to_string(), held)));
            }
        }
        options.extend(
            said.into_iter()
                .map(|(name, held)| (name.to_string(), held)),
        );
        super::from_code(
            options.into(),
            &[
                "usage",
                "cadence",
                "chunkBy",
                "rateLimit",
                "toolCalls",
                "fault",
            ],
        )
    }
}

fn default_empty_object() -> Value {
    Value::Object(serde_json::Map::new())
}

#[cfg(feature = "schema")]
fn object_schema(value: Value) -> schemars::Schema {
    if let Value::Object(map) = value {
        map.into()
    } else {
        serde_json::Map::new().into()
    }
}
