//! 2026 AI / LLM / MCP mock protocol engine.
//!
//! Provides wire-accurate protocol drivers backed by
//! [`crate::types::StreamingResponse::DynamicStream`]:
//! - [`cadence`]: Deterministic `SplitMix64` token cadence, chunking, and template helpers
//! - [`openai`]: OpenAI Chat Completions (`openai_chat`) & Responses API (`openai_responses`)
//! - [`anthropic`]: Anthropic Messages API (`anthropic`)
//! - [`gemini`]: Google Gemini (`gemini`)
//! - [`mcp`]: Full MCP Streamable HTTP (`2025-03-26` / `2025-06-18` / `2025-11-25`) + OAuth 2.1

pub mod anthropic;
pub mod cadence;
pub mod gemini;
pub mod mcp;
pub mod openai;

use std::sync::Arc;

use bytes::Bytes;
use http::StatusCode;
use rustc_hash::FxHashMap;
use serde_json::Value;

use crate::ai::cadence::{
    estimate_prompt_tokens, estimate_token_count, render_json_templates, render_template_str,
};
use crate::config::ai::{AiConfig, AiProtocol};
use crate::types::{DynamicResponse, DynamicStreamFn, DynamicStreamOutcome, RequestContext};

/// Resolved tool/function call ready for serialization or streaming.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedToolCall {
    pub id: String,
    pub name: String,
    pub arguments_json: Value,
    pub arguments_str: String,
    pub chunk_chars: usize,
}

/// Resolved token usage statistics.
#[derive(Debug, Clone, Copy)]
#[allow(clippy::struct_field_names)]
pub(crate) struct ResolvedUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
}

impl ResolvedUsage {
    #[must_use]
    pub const fn total_tokens(self) -> u64 {
        self.prompt_tokens
            .saturating_add(self.completion_tokens)
            .saturating_add(self.reasoning_tokens)
    }
}

/// Lower an [`AiConfig`] into a protocol-specific [`DynamicStreamFn`].
#[must_use]
pub fn build_ai_handler(config: AiConfig) -> DynamicStreamFn {
    let config = Arc::new(config);
    match config.protocol {
        AiProtocol::OpenaiChat => openai::build_chat_handler(config),
        AiProtocol::OpenaiResponses => openai::build_responses_handler(config),
        AiProtocol::Anthropic => anthropic::build_handler(config),
        AiProtocol::Gemini => gemini::build_handler(config),
    }
}

pub(crate) fn resolve_model(
    config: &AiConfig,
    ctx: &RequestContext,
    default_model: &str,
) -> String {
    if let Some(ref tpl) = config.model {
        return render_template_str(tpl, ctx);
    }
    if let Some(req_model) = ctx
        .body_json
        .as_ref()
        .and_then(|v| v.get("model"))
        .and_then(Value::as_str)
        && !req_model.is_empty()
    {
        return req_model.to_string();
    }
    default_model.to_string()
}

pub(crate) fn resolve_tool_calls(
    config: &AiConfig,
    ctx: &RequestContext,
    id_prefix: &str,
) -> Vec<ResolvedToolCall> {
    config
        .tool_calls
        .iter()
        .enumerate()
        .map(|(idx, tc)| {
            let id = tc
                .id
                .as_deref()
                .map_or_else(|| format!("{id_prefix}_{:04}", idx + 1), |s| render_template_str(s, ctx));
            let name = render_template_str(&tc.name, ctx);
            let rendered_args = render_json_templates(&tc.arguments, ctx);
            let (arguments_json, arguments_str) = match rendered_args {
                Value::String(s) => {
                    let parsed = serde_json::from_str::<Value>(&s)
                        .unwrap_or_else(|_| Value::String(s.clone()));
                    (parsed, s)
                }
                other => {
                    let serialized = other.to_string();
                    (other, serialized)
                }
            };
            ResolvedToolCall {
                id,
                name,
                arguments_json,
                arguments_str,
                chunk_chars: tc.argument_chunk_chars.unwrap_or(16).max(1),
            }
        })
        .collect()
}

pub(crate) fn resolve_usage(
    config: &AiConfig,
    ctx: &RequestContext,
    content: &str,
    reasoning: Option<&str>,
) -> ResolvedUsage {
    let prompt_tokens = config
        .usage
        .as_ref()
        .and_then(|u| u.prompt_tokens)
        .unwrap_or_else(|| estimate_prompt_tokens(ctx.body_json.as_ref()));
    let completion_tokens = config
        .usage
        .as_ref()
        .and_then(|u| u.completion_tokens)
        .unwrap_or_else(|| estimate_token_count(content));
    let reasoning_tokens = config
        .usage
        .as_ref()
        .and_then(|u| u.reasoning_tokens)
        .unwrap_or_else(|| reasoning.map_or(0, estimate_token_count));
    ResolvedUsage {
        prompt_tokens,
        completion_tokens,
        reasoning_tokens,
    }
}

pub(crate) fn build_json_response(
    status: StatusCode,
    mut headers: FxHashMap<String, String>,
    body: &Value,
) -> DynamicStreamOutcome {
    headers.insert("content-type".to_string(), "application/json".to_string());
    DynamicStreamOutcome::Buffered(DynamicResponse {
        status: Some(status),
        headers: Some(headers),
        body: Bytes::from(body.to_string()),
        ..DynamicResponse::default()
    })
}

pub(crate) fn header_get_ci<'a>(headers: &'a FxHashMap<String, String>, name: &str) -> Option<&'a str> {
    if let Some(v) = headers.get(name) {
        return Some(v.as_str());
    }
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}
