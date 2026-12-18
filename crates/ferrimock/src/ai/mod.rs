//! AI / LLM mock protocol drivers.
//!
//! Strictly LLM provider wire protocols backed by
//! [`crate::types::StreamingResponse::DynamicStream`]:
//! - [`request`]: Provider-agnostic request normalization (`AiRequestInfo`) & auto-protocol inference
//! - [`cadence`]: Deterministic `SplitMix64` token cadence, chunking, and template helpers
//! - [`openai`]: OpenAI Chat Completions (`openai_chat`) & Responses API (`openai_responses`)
//! - [`anthropic`]: Anthropic Messages API (`anthropic`)
//! - [`gemini`]: Google Gemini (`gemini`)

pub mod anthropic;
pub mod cadence;
pub mod gemini;
pub mod openai;
pub mod request;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use dashmap::DashMap;
use http::StatusCode;
use rustc_hash::FxHashMap;
use serde_json::Value;

use crate::ai::cadence::{
    DEFAULT_CADENCE_SEED, SplitMix64, estimate_prompt_tokens, estimate_token_count,
    render_json_templates, render_template_str,
};
use crate::ai::request::AiRequestInfo;
use crate::config::ai::{AiFaultConfig, AiProtocol, AiResponseConfig};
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

/// Lower an [`AiResponseConfig`] into a protocol-aware [`DynamicStreamFn`].
///
/// Automatically:
/// 1. Extracts normalized [`AiRequestInfo`] and injects `vars.ai` into `ctx`.
/// 2. Resolves `protocol` (explicit override, else auto-inferred from request
///    path/body, falling back to `AiProtocol::OpenaiChat`).
/// 3. Evaluates optional deterministic probabilistic `fault.rate` via `SplitMix64`.
#[must_use]
pub fn build_ai_handler(config: AiResponseConfig) -> DynamicStreamFn {
    let config = Arc::new(config);
    let counter = Arc::new(AtomicU64::new(1));
    let responses_state: Arc<DashMap<String, Value>> = Arc::new(DashMap::new());

    Arc::new(move |mut ctx: RequestContext| {
        let cfg = Arc::clone(&config);
        let store = Arc::clone(&responses_state);
        let seq = counter.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            let query_str = ctx.uri.split_once('?').map(|(_, q)| q);
            let info = AiRequestInfo::extract(&ctx.path, query_str, ctx.body_json.as_ref());
            let protocol = cfg
                .protocol
                .or(info.inferred_protocol)
                .unwrap_or(AiProtocol::OpenaiChat);

            let vars = ctx.vars.get_or_insert_with(serde_json::Map::new);
            vars.insert("ai".to_string(), info.to_template_value());

            let active_fault = cfg
                .fault
                .as_ref()
                .filter(|f| {
                    should_fire_fault(f, cfg.cadence.seed.unwrap_or(DEFAULT_CADENCE_SEED), seq)
                })
                .cloned();

            let outcome = match protocol {
                AiProtocol::OpenaiChat => openai::handle_chat(&cfg, &ctx, seq, active_fault).await,
                AiProtocol::OpenaiResponses => {
                    openai::handle_responses(&cfg, ctx, &store, seq, active_fault).await
                }
                AiProtocol::Anthropic => {
                    anthropic::handle_anthropic(&cfg, &ctx, seq, active_fault).await
                }
                AiProtocol::Gemini => gemini::handle_gemini(&cfg, &ctx, active_fault).await,
            };
            Ok(outcome)
        })
    })
}

/// Deterministic probabilistic fault evaluation using `SplitMix64`.
///
/// `rate: None` defaults to `1.0` (always fires).
#[must_use]
pub fn should_fire_fault(fault: &AiFaultConfig, seed: u64, req_seq: u64) -> bool {
    let Some(rate) = fault.rate else {
        return true;
    };
    if !rate.is_finite() || rate <= 0.0 {
        return false;
    }
    if rate >= 1.0 {
        return true;
    }
    let mixed = seed ^ req_seq.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut rng = SplitMix64::new(mixed);
    rng.next_f64() < rate
}

pub(crate) fn resolve_model(
    config: &AiResponseConfig,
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
    config: &AiResponseConfig,
    ctx: &RequestContext,
    id_prefix: &str,
) -> Vec<ResolvedToolCall> {
    config
        .tool_calls
        .iter()
        .enumerate()
        .map(|(idx, tc)| {
            let id = tc.id.as_deref().map_or_else(
                || format!("{id_prefix}_{:04}", idx + 1),
                |s| render_template_str(s, ctx),
            );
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
    config: &AiResponseConfig,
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

#[cfg(feature = "mcp")]
pub(crate) fn header_get_ci<'a>(
    headers: &'a FxHashMap<String, String>,
    name: &str,
) -> Option<&'a str> {
    if let Some(v) = headers.get(name) {
        return Some(v.as_str());
    }
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}
