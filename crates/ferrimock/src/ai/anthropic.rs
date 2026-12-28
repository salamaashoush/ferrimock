//! Anthropic Messages API (`protocol: anthropic`) mock protocol driver.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use http::StatusCode;
use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::ai::cadence::{
    DEFAULT_CADENCE_SEED, TokenCadence, chunk_string_chars, render_template_str, sleep_if_nonzero,
};
use crate::ai::{
    ResolvedToolCall, ResolvedUsage, build_json_response, resolve_model, resolve_tool_calls,
    resolve_usage, should_fire_fault,
};
use crate::config::ai::{AiFaultConfig, AiFaultKind, AiResponseConfig, StreamMode};
use crate::types::{DynamicStreamFn, DynamicStreamOutcome, RequestContext, SseMessage, SseSinkMsg};

const DEFAULT_ANTHROPIC_MODEL: &str = "claude-sonnet-4-5-20250929";
const DEFAULT_THINKING_SIGNATURE: &str = "EqoBCkYIARgCKkBferrimockSignature0123456789abcdef";

/// Build a [`DynamicStreamFn`] for `protocol: anthropic`.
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
            Ok(handle_anthropic(&cfg, &ctx, seq, fault).await)
        })
    })
}

fn should_stream(mode: StreamMode, ctx: &RequestContext) -> bool {
    match mode {
        StreamMode::True => true,
        StreamMode::False => false,
        StreamMode::Auto => ctx
            .body_json
            .as_ref()
            .and_then(|v| v.get("stream"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

fn anthropic_headers(config: &AiResponseConfig, req_seq: u64) -> FxHashMap<String, String> {
    let mut headers = FxHashMap::default();
    let rl = config.rate_limit.as_ref();
    let request_id = rl
        .and_then(|r| r.request_id.clone())
        .unwrap_or_else(|| format!("req_anthropic_{req_seq:08x}"));

    headers.insert("request-id".to_string(), request_id);
    headers.insert(
        "anthropic-ratelimit-requests-limit".to_string(),
        rl.and_then(|r| r.limit_requests)
            .unwrap_or(1000)
            .to_string(),
    );
    headers.insert(
        "anthropic-ratelimit-requests-remaining".to_string(),
        rl.and_then(|r| r.remaining_requests)
            .unwrap_or(999)
            .to_string(),
    );
    headers.insert(
        "anthropic-ratelimit-requests-reset".to_string(),
        rl.and_then(|r| r.reset_requests.clone())
            .unwrap_or_else(|| "2026-01-01T00:01:00Z".to_string()),
    );
    headers.insert(
        "anthropic-ratelimit-tokens-limit".to_string(),
        rl.and_then(|r| r.limit_tokens)
            .unwrap_or(400_000)
            .to_string(),
    );
    headers.insert(
        "anthropic-ratelimit-tokens-remaining".to_string(),
        rl.and_then(|r| r.remaining_tokens)
            .unwrap_or(399_000)
            .to_string(),
    );
    headers.insert(
        "anthropic-ratelimit-tokens-reset".to_string(),
        rl.and_then(|r| r.reset_tokens.clone())
            .unwrap_or_else(|| "2026-01-01T00:01:00Z".to_string()),
    );
    headers
}

fn upfront_fault_response(
    fault: &AiFaultConfig,
    ctx: &RequestContext,
    mut headers: FxHashMap<String, String>,
) -> DynamicStreamOutcome {
    let overloaded_status = StatusCode::from_u16(529).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    let (default_status, default_type, default_msg) = match fault.kind {
        AiFaultKind::Overloaded => (overloaded_status, "overloaded_error", "Overloaded"),
        AiFaultKind::RateLimit => (
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            "Number of request tokens has exceeded your per-minute rate limit.",
        ),
        AiFaultKind::ContextLength => (
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "prompt is too long: exceeded context window",
        ),
        AiFaultKind::ServerError | AiFaultKind::Abort | AiFaultKind::MidStreamError => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "api_error",
            "Internal server error",
        ),
    };

    let status = fault
        .status
        .and_then(|s| StatusCode::from_u16(s).ok())
        .unwrap_or(default_status);
    let err_type = fault.error_type.as_deref().unwrap_or(default_type);
    let message = fault
        .message
        .as_deref()
        .map_or_else(|| default_msg.to_string(), |m| render_template_str(m, ctx));

    if let Some(retry_after) = fault.retry_after {
        headers.insert("retry-after".to_string(), retry_after.to_string());
    } else if matches!(fault.kind, AiFaultKind::RateLimit | AiFaultKind::Overloaded) {
        headers.insert("retry-after".to_string(), "5".to_string());
    }

    let body = json!({
        "type": "error",
        "error": {
            "type": err_type,
            "message": message,
        }
    });
    build_json_response(status, headers, &body)
}

pub(crate) async fn handle_anthropic(
    config: &AiResponseConfig,
    ctx: &RequestContext,
    req_seq: u64,
    active_fault: Option<AiFaultConfig>,
) -> DynamicStreamOutcome {
    let headers = anthropic_headers(config, req_seq);

    if let Some(ref fault) = active_fault
        && fault.after_tokens.is_none()
    {
        return upfront_fault_response(fault, ctx, headers);
    }

    let model = resolve_model(config, ctx, DEFAULT_ANTHROPIC_MODEL);
    let cadence = TokenCadence::from_config(&config.cadence, config.tokens.as_deref());
    let content_text = config
        .content
        .as_deref()
        .map_or_default(|c| render_template_str(c, ctx));
    let thinking_text = config
        .reasoning
        .as_deref()
        .map(|r| render_template_str(r, ctx));
    let signature = config.thinking_signature.as_deref().map_or_else(
        || DEFAULT_THINKING_SIGNATURE.to_string(),
        |s| render_template_str(s, ctx),
    );
    let tool_calls = resolve_tool_calls(config, ctx, "toolu");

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

    let usage = resolve_usage(config, ctx, &full_text, thinking_text.as_deref());
    let stop_reason = config.finish_reason.clone().unwrap_or_else(|| {
        if tool_calls.is_empty() {
            "end_turn".to_string()
        } else {
            "tool_use".to_string()
        }
    });
    let msg_id = format!("msg_ferrimock_{req_seq:08x}");

    if !should_stream(config.stream, ctx) {
        sleep_if_nonzero(cadence.ttft).await;
        let body = build_message_json(
            &msg_id,
            &model,
            thinking_text.as_deref(),
            &signature,
            &full_text,
            &tool_calls,
            &stop_reason,
            &usage,
        );
        return build_json_response(StatusCode::OK, headers, &body);
    }

    let thinking_tokens = thinking_text
        .as_deref()
        .map_or_default(|t| cadence.tokenize(t, ctx));
    let has_thinking = thinking_text.is_some();
    let has_text = !tokens.is_empty() || (!has_thinking && tool_calls.is_empty());
    let fault = active_fault;
    let ctx_owned = ctx.clone();

    let (tx, rx) = mpsc::unbounded_channel();
    crate::task::spawn(async move {
        stream_anthropic(
            tx,
            msg_id,
            model,
            cadence,
            has_thinking,
            thinking_tokens,
            signature,
            has_text,
            tokens,
            tool_calls,
            stop_reason,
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

fn build_message_json(
    msg_id: &str,
    model: &str,
    thinking: Option<&str>,
    signature: &str,
    text: &str,
    tool_calls: &[ResolvedToolCall],
    stop_reason: &str,
    usage: &ResolvedUsage,
) -> Value {
    let mut blocks = Vec::new();
    if let Some(thought) = thinking {
        blocks.push(json!({
            "type": "thinking",
            "thinking": thought,
            "signature": signature,
        }));
    }
    if !text.is_empty() || (thinking.is_none() && tool_calls.is_empty()) {
        blocks.push(json!({
            "type": "text",
            "text": text,
        }));
    }
    for tc in tool_calls {
        blocks.push(json!({
            "type": "tool_use",
            "id": tc.id,
            "name": tc.name,
            "input": tc.arguments_json,
        }));
    }

    json!({
        "id": msg_id,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": blocks,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": {
            "input_tokens": usage.prompt_tokens,
            "output_tokens": usage.completion_tokens,
        }
    })
}

async fn stream_anthropic(
    tx: mpsc::UnboundedSender<SseSinkMsg>,
    msg_id: String,
    model: String,
    cadence: TokenCadence,
    has_thinking: bool,
    thinking_tokens: Vec<String>,
    signature: String,
    has_text: bool,
    tokens: Vec<String>,
    tool_calls: Vec<ResolvedToolCall>,
    stop_reason: String,
    usage: ResolvedUsage,
    fault: Option<AiFaultConfig>,
    ctx: RequestContext,
) {
    let emit = |event_name: &str, payload: &Value| -> bool {
        tx.send(SseSinkMsg::Message(SseMessage {
            id: None,
            event: Some(event_name.to_string()),
            data: payload.to_string(),
            retry: None,
        }))
        .is_ok()
    };

    let schedule = cadence.delay_schedule((thinking_tokens.len() + tokens.len()).max(1));
    let mut step_idx = 0usize;

    if let Some(&ttft) = schedule.first() {
        sleep_if_nonzero(ttft).await;
    }

    // 1. message_start
    if !emit(
        "message_start",
        &json!({
            "type": "message_start",
            "message": {
                "id": msg_id,
                "type": "message",
                "role": "assistant",
                "model": model,
                "content": [],
                "stop_reason": Value::Null,
                "stop_sequence": Value::Null,
                "usage": {
                    "input_tokens": usage.prompt_tokens,
                    "output_tokens": 0,
                }
            }
        }),
    ) {
        return;
    }

    let mut block_index = 0usize;

    // 2. Optional thinking block
    if has_thinking {
        if !emit(
            "content_block_start",
            &json!({
                "type": "content_block_start",
                "index": block_index,
                "content_block": {
                    "type": "thinking",
                    "thinking": "",
                }
            }),
        ) {
            return;
        }

        for thought in &thinking_tokens {
            if step_idx > 0
                && let Some(&delay) = schedule.get(step_idx)
            {
                sleep_if_nonzero(delay).await;
            }
            step_idx += 1;
            if !emit(
                "content_block_delta",
                &json!({
                    "type": "content_block_delta",
                    "index": block_index,
                    "delta": {
                        "type": "thinking_delta",
                        "thinking": thought,
                    }
                }),
            ) {
                return;
            }
        }

        if !emit(
            "content_block_delta",
            &json!({
                "type": "content_block_delta",
                "index": block_index,
                "delta": {
                    "type": "signature_delta",
                    "signature": signature,
                }
            }),
        ) {
            return;
        }

        if !emit(
            "content_block_stop",
            &json!({
                "type": "content_block_stop",
                "index": block_index,
            }),
        ) {
            return;
        }
        block_index += 1;
    }

    // 3. Text block
    if has_text {
        if !emit(
            "content_block_start",
            &json!({
                "type": "content_block_start",
                "index": block_index,
                "content_block": {
                    "type": "text",
                    "text": "",
                }
            }),
        ) {
            return;
        }

        let mut emitted = 0usize;
        for tok in &tokens {
            if let Some(ref f) = fault
                && let Some(limit) = f.after_tokens
                && emitted >= limit
            {
                emit_anthropic_mid_stream_fault(&tx, f, &ctx).await;
                return;
            }

            if step_idx > 0
                && let Some(&delay) = schedule.get(step_idx)
            {
                sleep_if_nonzero(delay).await;
            }
            step_idx += 1;
            if !emit(
                "content_block_delta",
                &json!({
                    "type": "content_block_delta",
                    "index": block_index,
                    "delta": {
                        "type": "text_delta",
                        "text": tok,
                    }
                }),
            ) {
                return;
            }
            emitted += 1;
        }

        if let Some(ref f) = fault
            && let Some(limit) = f.after_tokens
            && emitted >= limit
        {
            emit_anthropic_mid_stream_fault(&tx, f, &ctx).await;
            return;
        }

        if !emit(
            "content_block_stop",
            &json!({
                "type": "content_block_stop",
                "index": block_index,
            }),
        ) {
            return;
        }
        block_index += 1;
    }

    // 4. Tool use blocks
    let inter = cadence.base_inter_token();
    for tc in &tool_calls {
        if !emit(
            "content_block_start",
            &json!({
                "type": "content_block_start",
                "index": block_index,
                "content_block": {
                    "type": "tool_use",
                    "id": tc.id,
                    "name": tc.name,
                    "input": {},
                }
            }),
        ) {
            return;
        }

        for slice in chunk_string_chars(&tc.arguments_str, tc.chunk_chars) {
            sleep_if_nonzero(inter).await;
            if !emit(
                "content_block_delta",
                &json!({
                    "type": "content_block_delta",
                    "index": block_index,
                    "delta": {
                        "type": "input_json_delta",
                        "partial_json": slice,
                    }
                }),
            ) {
                return;
            }
        }

        if !emit(
            "content_block_stop",
            &json!({
                "type": "content_block_stop",
                "index": block_index,
            }),
        ) {
            return;
        }
        block_index += 1;
    }

    // 5. message_delta
    if !emit(
        "message_delta",
        &json!({
            "type": "message_delta",
            "delta": {
                "stop_reason": stop_reason,
                "stop_sequence": Value::Null,
            },
            "usage": {
                "output_tokens": usage.completion_tokens,
            }
        }),
    ) {
        return;
    }

    // 6. message_stop
    let _ = emit("message_stop", &json!({ "type": "message_stop" }));
    let _ = tx.send(SseSinkMsg::Close);
}

async fn emit_anthropic_mid_stream_fault(
    tx: &mpsc::UnboundedSender<SseSinkMsg>,
    fault: &AiFaultConfig,
    ctx: &RequestContext,
) {
    if matches!(fault.kind, AiFaultKind::Abort) {
        crate::task::sleep(Duration::from_millis(10)).await;
        let _ = tx.send(SseSinkMsg::Error);
        return;
    }
    let default_type = match fault.kind {
        AiFaultKind::RateLimit => "rate_limit_error",
        AiFaultKind::ServerError => "api_error",
        _ => "overloaded_error",
    };
    let err_type = fault.error_type.as_deref().unwrap_or(default_type);
    let message = fault
        .message
        .as_deref()
        .map_or_else(|| "Overloaded".to_string(), |m| render_template_str(m, ctx));

    let payload = json!({
        "type": "error",
        "error": {
            "type": err_type,
            "message": message,
        }
    });
    let _ = tx.send(SseSinkMsg::Message(SseMessage {
        id: None,
        event: Some("error".to_string()),
        data: payload.to_string(),
        retry: None,
    }));
    let _ = tx.send(SseSinkMsg::Close);
}
