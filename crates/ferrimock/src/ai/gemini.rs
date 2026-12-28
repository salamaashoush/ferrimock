//! Google Gemini (`protocol: gemini`) mock protocol driver.
//!
//! Supports both `:generateContent` (buffered JSON) and
//! `:streamGenerateContent?alt=sse` (SSE `data:` frames with `candidates`,
//! optional `thought: true` parts, `functionCall`, `finishReason`, and
//! `usageMetadata`).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use http::StatusCode;
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::ai::cadence::{
    DEFAULT_CADENCE_SEED, TokenCadence, render_template_str, sleep_if_nonzero,
};
use crate::ai::{
    ResolvedToolCall, ResolvedUsage, build_json_response, resolve_tool_calls, resolve_usage,
    should_fire_fault,
};
use crate::config::ai::{AiFaultConfig, AiFaultKind, AiResponseConfig, StreamMode};
use crate::types::{DynamicStreamFn, DynamicStreamOutcome, RequestContext, SseMessage, SseSinkMsg};

const DEFAULT_GEMINI_MODEL: &str = "gemini-2.5-flash";

/// Build a [`DynamicStreamFn`] for `protocol: gemini`.
#[must_use]
pub fn build_handler(config: Arc<AiResponseConfig>) -> DynamicStreamFn {
    let counter = Arc::new(AtomicU64::new(1));
    Arc::new(move |ctx: RequestContext| {
        let cfg = Arc::clone(&config);
        let seq = counter.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            let fault = cfg
                .fault
                .as_ref()
                .filter(|f| {
                    should_fire_fault(f, cfg.cadence.seed.unwrap_or(DEFAULT_CADENCE_SEED), seq)
                })
                .cloned();
            Ok(handle_gemini(&cfg, &ctx, fault).await)
        })
    })
}

fn should_stream(mode: StreamMode, ctx: &RequestContext) -> bool {
    match mode {
        StreamMode::True => true,
        StreamMode::False => false,
        StreamMode::Auto => {
            let alt_sse = ctx
                .query
                .get("alt")
                .is_some_and(|v| v.eq_ignore_ascii_case("sse"));
            alt_sse || ctx.path.contains("streamGenerateContent")
        }
    }
}

fn resolve_gemini_model(config: &AiResponseConfig, ctx: &RequestContext) -> String {
    if let Some(ref model_tpl) = config.model {
        return render_template_str(model_tpl, ctx);
    }
    // Extract from `/v1beta/models/<model>:generateContent` or `:streamGenerateContent`
    if let Some((_, after)) = ctx.path.split_once("/models/")
        && let Some((model_name, _)) = after.split_once(':')
        && !model_name.is_empty()
    {
        return model_name.to_string();
    }
    DEFAULT_GEMINI_MODEL.to_string()
}

fn gemini_headers() -> FxHashMap<String, String> {
    FxHashMap::default()
}

fn upfront_fault_response(
    fault: &AiFaultConfig,
    ctx: &RequestContext,
    mut headers: FxHashMap<String, String>,
) -> DynamicStreamOutcome {
    let (default_status, default_code, default_grpc, default_msg) = match fault.kind {
        AiFaultKind::RateLimit | AiFaultKind::Overloaded => (
            StatusCode::TOO_MANY_REQUESTS,
            429u16,
            "RESOURCE_EXHAUSTED",
            "Resource has been exhausted (e.g. check quota).",
        ),
        AiFaultKind::ContextLength => (
            StatusCode::BAD_REQUEST,
            400u16,
            "INVALID_ARGUMENT",
            "The input token count exceeds the maximum number of tokens allowed.",
        ),
        AiFaultKind::ServerError | AiFaultKind::Abort | AiFaultKind::MidStreamError => (
            StatusCode::INTERNAL_SERVER_ERROR,
            500u16,
            "INTERNAL",
            "An internal error has occurred.",
        ),
    };

    let status = fault
        .status
        .and_then(|s| StatusCode::from_u16(s).ok())
        .unwrap_or(default_status);
    let code_num = fault.status.unwrap_or(default_code);
    let grpc_status = fault.code.as_deref().unwrap_or(default_grpc);
    let message = fault
        .message
        .as_deref()
        .map_or_else(|| default_msg.to_string(), |m| render_template_str(m, ctx));

    if let Some(retry_after) = fault.retry_after {
        headers.insert("retry-after".to_string(), retry_after.to_string());
    } else if matches!(fault.kind, AiFaultKind::RateLimit | AiFaultKind::Overloaded) {
        headers.insert("retry-after".to_string(), "1".to_string());
    }

    let body = json!({
        "error": {
            "code": code_num,
            "message": message,
            "status": grpc_status,
        }
    });
    build_json_response(status, headers, &body)
}

fn usage_metadata(usage: &ResolvedUsage) -> Value {
    json!({
        "promptTokenCount": usage.prompt_tokens,
        "candidatesTokenCount": usage.completion_tokens,
        "thoughtsTokenCount": usage.reasoning_tokens,
        "totalTokenCount": usage.total_tokens(),
    })
}

pub(crate) async fn handle_gemini(
    config: &AiResponseConfig,
    ctx: &RequestContext,
    active_fault: Option<AiFaultConfig>,
) -> DynamicStreamOutcome {
    let headers = gemini_headers();

    if let Some(ref fault) = active_fault
        && fault.after_tokens.is_none()
    {
        return upfront_fault_response(fault, ctx, headers);
    }

    let model = resolve_gemini_model(config, ctx);
    let cadence = TokenCadence::from_config(&config.cadence, config.tokens.as_deref());
    let content_text = config
        .content
        .as_deref()
        .map_or_default(|c| render_template_str(c, ctx));
    let thought_text = config
        .reasoning
        .as_deref()
        .map(|r| render_template_str(r, ctx));
    let tool_calls = resolve_tool_calls(config, ctx, "call");

    let tokens = if config.tokens.is_some()
        || matches!(
            config.cadence.chunk_by,
            Some(crate::config::ai::ChunkByConfig::Explicit(_))
        )
        || !content_text.is_empty()
    {
        cadence.tokenize(&content_text, ctx)
    } else {
        Vec::new()
    };
    let full_text = if tokens.is_empty() {
        content_text
    } else {
        tokens.concat()
    };

    let usage = resolve_usage(config, ctx, &full_text, thought_text.as_deref());
    let finish_reason = config
        .finish_reason
        .clone()
        .unwrap_or_else(|| "STOP".to_string());

    if !should_stream(config.stream, ctx) {
        sleep_if_nonzero(cadence.ttft).await;
        let body = build_generate_content_json(
            &model,
            thought_text.as_deref(),
            &full_text,
            &tool_calls,
            &finish_reason,
            &usage,
        );
        return build_json_response(StatusCode::OK, headers, &body);
    }

    let thought_tokens = thought_text
        .as_deref()
        .map_or_default(|t| cadence.tokenize(t, ctx));
    let fault = active_fault;
    let ctx_owned = ctx.clone();

    let (tx, rx) = mpsc::unbounded_channel();
    crate::task::spawn(async move {
        stream_gemini(
            tx,
            model,
            cadence,
            thought_tokens,
            tokens,
            tool_calls,
            finish_reason,
            usage,
            fault,
            ctx_owned,
        )
        .await;
    });

    DynamicStreamOutcome::Sse {
        status: StatusCode::OK,
        headers,
        rx,
    }
}

fn build_generate_content_json(
    model: &str,
    thought: Option<&str>,
    text: &str,
    tool_calls: &[ResolvedToolCall],
    finish_reason: &str,
    usage: &ResolvedUsage,
) -> Value {
    let mut parts = Vec::new();
    if let Some(t) = thought {
        parts.push(json!({ "text": t, "thought": true }));
    }
    if !text.is_empty() || (thought.is_none() && tool_calls.is_empty()) {
        parts.push(json!({ "text": text }));
    }
    for tc in tool_calls {
        parts.push(json!({
            "functionCall": {
                "name": tc.name,
                "args": tc.arguments_json,
            }
        }));
    }

    json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": parts,
            },
            "finishReason": finish_reason,
            "index": 0,
        }],
        "usageMetadata": usage_metadata(usage),
        "modelVersion": model,
    })
}

async fn stream_gemini(
    tx: mpsc::UnboundedSender<SseSinkMsg>,
    model: String,
    cadence: TokenCadence,
    thought_tokens: Vec<String>,
    tokens: Vec<String>,
    tool_calls: Vec<ResolvedToolCall>,
    finish_reason: String,
    usage: ResolvedUsage,
    fault: Option<AiFaultConfig>,
    ctx: RequestContext,
) {
    let send_data = |payload: &Value| -> bool {
        tx.send(SseSinkMsg::Message(SseMessage {
            id: None,
            event: None,
            data: payload.to_string(),
            retry: None,
        }))
        .is_ok()
    };

    let total_steps = (thought_tokens.len() + tokens.len() + tool_calls.len()).max(1);
    let schedule = cadence.delay_schedule(total_steps);
    let mut step_idx = 0usize;

    // 1. Optional thought parts
    for thought in &thought_tokens {
        if let Some(&delay) = schedule.get(step_idx) {
            sleep_if_nonzero(delay).await;
        }
        step_idx += 1;
        let frame = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{ "text": thought, "thought": true }],
                },
                "index": 0,
            }],
            "modelVersion": model,
        });
        if !send_data(&frame) {
            return;
        }
    }

    // 2. Text token parts
    let has_tool_calls = !tool_calls.is_empty();
    let mut emitted = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        if let Some(ref f) = fault
            && let Some(limit) = f.after_tokens
            && emitted >= limit
        {
            emit_gemini_mid_stream_fault(&tx, f, &ctx).await;
            return;
        }

        if let Some(&delay) = schedule.get(step_idx) {
            sleep_if_nonzero(delay).await;
        }
        step_idx += 1;

        let is_final = !has_tool_calls && idx + 1 == tokens.len();
        let frame = if is_final {
            json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{ "text": tok }],
                    },
                    "finishReason": finish_reason,
                    "index": 0,
                }],
                "usageMetadata": usage_metadata(&usage),
                "modelVersion": model,
            })
        } else {
            json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{ "text": tok }],
                    },
                    "index": 0,
                }],
                "modelVersion": model,
            })
        };
        if !send_data(&frame) {
            return;
        }
        emitted += 1;
    }

    if let Some(ref f) = fault
        && let Some(limit) = f.after_tokens
        && emitted >= limit
    {
        emit_gemini_mid_stream_fault(&tx, f, &ctx).await;
        return;
    }

    // 3. Function call parts
    for (idx, tc) in tool_calls.iter().enumerate() {
        if let Some(&delay) = schedule.get(step_idx) {
            sleep_if_nonzero(delay).await;
        }
        step_idx += 1;
        let is_final = idx + 1 == tool_calls.len();
        let frame = if is_final {
            json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{
                            "functionCall": {
                                "name": tc.name,
                                "args": tc.arguments_json,
                            }
                        }],
                    },
                    "finishReason": finish_reason,
                    "index": 0,
                }],
                "usageMetadata": usage_metadata(&usage),
                "modelVersion": model,
            })
        } else {
            json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{
                            "functionCall": {
                                "name": tc.name,
                                "args": tc.arguments_json,
                            }
                        }],
                    },
                    "index": 0,
                }],
                "modelVersion": model,
            })
        };
        if !send_data(&frame) {
            return;
        }
    }

    // If neither text tokens nor tool calls emitted the terminal finishReason + usageMetadata frame
    if tokens.is_empty() && tool_calls.is_empty() {
        let frame = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{ "text": "" }],
                },
                "finishReason": finish_reason,
                "index": 0,
            }],
            "usageMetadata": usage_metadata(&usage),
            "modelVersion": model,
        });
        let _ = send_data(&frame);
    }

    let _ = tx.send(SseSinkMsg::Close);
}

async fn emit_gemini_mid_stream_fault(
    tx: &mpsc::UnboundedSender<SseSinkMsg>,
    fault: &AiFaultConfig,
    ctx: &RequestContext,
) {
    if matches!(fault.kind, AiFaultKind::Abort) {
        crate::task::sleep(Duration::from_millis(10)).await;
        let _ = tx.send(SseSinkMsg::Error);
        return;
    }
    let code_num = fault.status.unwrap_or(429);
    let grpc_status = fault.code.as_deref().unwrap_or("RESOURCE_EXHAUSTED");
    let message = fault.message.as_deref().map_or_else(
        || "Resource has been exhausted mid-stream.".to_string(),
        |m| render_template_str(m, ctx),
    );
    let payload = json!({
        "error": {
            "code": code_num,
            "message": message,
            "status": grpc_status,
        }
    });
    let _ = tx.send(SseSinkMsg::Message(SseMessage {
        id: None,
        event: None,
        data: payload.to_string(),
        retry: None,
    }));
    let _ = tx.send(SseSinkMsg::Close);
}
