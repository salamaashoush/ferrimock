//! OpenAI Chat Completions (`openai_chat`) and OpenAI Responses API
//! (`openai_responses`) mock protocol drivers.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use dashmap::DashMap;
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

const DEFAULT_OPENAI_MODEL: &str = "gpt-4o";
const DEFAULT_CREATED_TS: u64 = 1_740_000_000;

/// Build a [`DynamicStreamFn`] for `protocol: openai_chat`.
#[must_use]
pub fn build_chat_handler(config: Arc<AiResponseConfig>) -> DynamicStreamFn {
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
            Ok(handle_chat(&cfg, &ctx, seq, fault).await)
        })
    })
}

/// Build a [`DynamicStreamFn`] for `protocol: openai_responses`.
#[must_use]
pub fn build_responses_handler(config: Arc<AiResponseConfig>) -> DynamicStreamFn {
    let counter = Arc::new(AtomicU64::new(1));
    let state_store: Arc<DashMap<String, Value>> = Arc::new(DashMap::new());
    Arc::new(move |ctx: RequestContext| {
        let cfg = Arc::clone(&config);
        let store = Arc::clone(&state_store);
        let seq = counter.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            let fault = cfg
                .fault
                .as_ref()
                .filter(|f| {
                    should_fire_fault(f, cfg.cadence.seed.unwrap_or(DEFAULT_CADENCE_SEED), seq)
                })
                .cloned();
            Ok(handle_responses(&cfg, ctx, &store, seq, fault).await)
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

fn openai_headers(config: &AiResponseConfig, req_seq: u64) -> FxHashMap<String, String> {
    let mut headers = FxHashMap::default();
    let rl = config.rate_limit.as_ref();
    let request_id = rl
        .and_then(|r| r.request_id.clone())
        .unwrap_or_else(|| format!("req_ferrimock_{req_seq:08x}"));

    headers.insert("x-request-id".to_string(), request_id);
    headers.insert(
        "x-ratelimit-limit-requests".to_string(),
        rl.and_then(|r| r.limit_requests)
            .unwrap_or(5000)
            .to_string(),
    );
    headers.insert(
        "x-ratelimit-remaining-requests".to_string(),
        rl.and_then(|r| r.remaining_requests)
            .unwrap_or(4999)
            .to_string(),
    );
    headers.insert(
        "x-ratelimit-reset-requests".to_string(),
        rl.and_then(|r| r.reset_requests.clone())
            .unwrap_or_else(|| "12ms".to_string()),
    );
    headers.insert(
        "x-ratelimit-limit-tokens".to_string(),
        rl.and_then(|r| r.limit_tokens)
            .unwrap_or(800_000)
            .to_string(),
    );
    headers.insert(
        "x-ratelimit-remaining-tokens".to_string(),
        rl.and_then(|r| r.remaining_tokens)
            .unwrap_or(799_500)
            .to_string(),
    );
    headers.insert(
        "x-ratelimit-reset-tokens".to_string(),
        rl.and_then(|r| r.reset_tokens.clone())
            .unwrap_or_else(|| "1s".to_string()),
    );
    headers
}

fn upfront_fault_response(
    fault: &AiFaultConfig,
    ctx: &RequestContext,
    mut headers: FxHashMap<String, String>,
) -> DynamicStreamOutcome {
    let (default_status, default_type, default_code, default_msg) = match fault.kind {
        AiFaultKind::RateLimit => (
            StatusCode::TOO_MANY_REQUESTS,
            "tokens",
            "rate_limit_exceeded",
            "Rate limit reached for requests. Please try again later.",
        ),
        AiFaultKind::ContextLength => (
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "context_length_exceeded",
            "This model's maximum context length has been exceeded.",
        ),
        AiFaultKind::Overloaded => (
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "engine_overloaded",
            "The server is currently overloaded. Please try again later.",
        ),
        AiFaultKind::ServerError | AiFaultKind::Abort | AiFaultKind::MidStreamError => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "internal_error",
            "The server had an error while processing your request.",
        ),
    };

    let status = fault
        .status
        .and_then(|s| StatusCode::from_u16(s).ok())
        .unwrap_or(default_status);
    let err_type = fault.error_type.as_deref().unwrap_or(default_type);
    let code = fault.code.as_deref().unwrap_or(default_code);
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
            "message": message,
            "type": err_type,
            "param": Value::Null,
            "code": code,
        }
    });
    build_json_response(status, headers, &body)
}

// ---------------------------------------------------------------------------
// OpenAI Chat Completions (`protocol: openai_chat`)
// ---------------------------------------------------------------------------

pub(crate) async fn handle_chat(
    config: &AiResponseConfig,
    ctx: &RequestContext,
    req_seq: u64,
    active_fault: Option<AiFaultConfig>,
) -> DynamicStreamOutcome {
    let headers = openai_headers(config, req_seq);

    if let Some(ref fault) = active_fault
        && fault.after_tokens.is_none()
    {
        return upfront_fault_response(fault, ctx, headers);
    }

    let model = resolve_model(config, ctx, DEFAULT_OPENAI_MODEL);
    let cadence = TokenCadence::from_config(&config.cadence, config.tokens.as_deref());
    let content_text = config
        .content
        .as_deref()
        .map_or_default(|c| render_template_str(c, ctx));
    let reasoning_text = config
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
    let full_content = if tokens.is_empty() {
        content_text
    } else {
        tokens.concat()
    };

    let usage = resolve_usage(config, ctx, &full_content, reasoning_text.as_deref());
    let finish_reason = config.finish_reason.clone().unwrap_or_else(|| {
        if tool_calls.is_empty() {
            "stop".to_string()
        } else {
            "tool_calls".to_string()
        }
    });
    let completion_id = format!("chatcmpl-ferrimock-{req_seq:08x}");

    if !should_stream(config.stream, ctx) {
        sleep_if_nonzero(cadence.ttft).await;
        let body = build_chat_completion_json(
            &completion_id,
            &model,
            &full_content,
            reasoning_text.as_deref(),
            &tool_calls,
            &finish_reason,
            &usage,
        );
        return build_json_response(StatusCode::OK, headers, &body);
    }

    let include_usage = ctx
        .body_json
        .as_ref()
        .and_then(|v| v.get("stream_options"))
        .and_then(|so| so.get("include_usage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let reasoning_tokens = reasoning_text
        .as_deref()
        .map_or_default(|r| cadence.tokenize(r, ctx));
    let fault = active_fault;
    let ctx_owned = ctx.clone();

    let (tx, rx) = mpsc::unbounded_channel();
    crate::task::spawn(async move {
        stream_chat_completion(
            tx,
            completion_id,
            model,
            cadence,
            reasoning_tokens,
            tokens,
            tool_calls,
            finish_reason,
            usage,
            include_usage,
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

fn build_chat_completion_json(
    completion_id: &str,
    model: &str,
    content: &str,
    reasoning: Option<&str>,
    tool_calls: &[ResolvedToolCall],
    finish_reason: &str,
    usage: &ResolvedUsage,
) -> Value {
    let mut message = serde_json::Map::new();
    message.insert("role".to_string(), json!("assistant"));
    if content.is_empty() && !tool_calls.is_empty() {
        message.insert("content".to_string(), Value::Null);
    } else {
        message.insert("content".to_string(), json!(content));
    }
    if let Some(r) = reasoning {
        message.insert("reasoning_content".to_string(), json!(r));
    }
    if !tool_calls.is_empty() {
        let tc_json: Vec<Value> = tool_calls
            .iter()
            .map(|tc| {
                json!({
                    "id": tc.id,
                    "type": "function",
                    "function": {
                        "name": tc.name,
                        "arguments": tc.arguments_str,
                    }
                })
            })
            .collect();
        message.insert("tool_calls".to_string(), Value::Array(tc_json));
    }

    let mut usage_obj = serde_json::Map::new();
    usage_obj.insert("prompt_tokens".to_string(), json!(usage.prompt_tokens));
    usage_obj.insert(
        "completion_tokens".to_string(),
        json!(usage.completion_tokens),
    );
    usage_obj.insert("total_tokens".to_string(), json!(usage.total_tokens()));
    if usage.reasoning_tokens > 0 {
        usage_obj.insert(
            "completion_tokens_details".to_string(),
            json!({ "reasoning_tokens": usage.reasoning_tokens }),
        );
    }

    json!({
        "id": completion_id,
        "object": "chat.completion",
        "created": DEFAULT_CREATED_TS,
        "model": model,
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "logprobs": Value::Null,
            "finish_reason": finish_reason,
        }],
        "usage": Value::Object(usage_obj),
    })
}

async fn stream_chat_completion(
    tx: mpsc::UnboundedSender<SseSinkMsg>,
    completion_id: String,
    model: String,
    cadence: TokenCadence,
    reasoning_tokens: Vec<String>,
    tokens: Vec<String>,
    tool_calls: Vec<ResolvedToolCall>,
    finish_reason: String,
    usage: ResolvedUsage,
    include_usage: bool,
    fault: Option<AiFaultConfig>,
    ctx: RequestContext,
) {
    let total_steps = 1 + reasoning_tokens.len() + tokens.len();
    let schedule = cadence.delay_schedule(total_steps);
    let mut step_idx = 0usize;

    let send_data = |data: String| -> bool {
        tx.send(SseSinkMsg::Message(SseMessage {
            id: None,
            event: None,
            data,
            retry: None,
        }))
        .is_ok()
    };

    // Role chunk (applies TTFT delay)
    if let Some(&delay) = schedule.get(step_idx) {
        sleep_if_nonzero(delay).await;
    }
    step_idx += 1;
    let role_chunk = json!({
        "id": completion_id,
        "object": "chat.completion.chunk",
        "created": DEFAULT_CREATED_TS,
        "model": model,
        "choices": [{
            "index": 0,
            "delta": { "role": "assistant", "content": "" },
            "logprobs": Value::Null,
            "finish_reason": Value::Null,
        }]
    });
    if !send_data(role_chunk.to_string()) {
        return;
    }

    // Reasoning chunks (e.g., o1/o3/deepseek style reasoning_content)
    for rtok in &reasoning_tokens {
        if let Some(&delay) = schedule.get(step_idx) {
            sleep_if_nonzero(delay).await;
        }
        step_idx += 1;
        let chunk = json!({
            "id": completion_id,
            "object": "chat.completion.chunk",
            "created": DEFAULT_CREATED_TS,
            "model": model,
            "choices": [{
                "index": 0,
                "delta": { "reasoning_content": rtok },
                "logprobs": Value::Null,
                "finish_reason": Value::Null,
            }]
        });
        if !send_data(chunk.to_string()) {
            return;
        }
    }

    // Content token deltas
    let mut emitted_tokens = 0usize;
    for tok in &tokens {
        if let Some(ref f) = fault
            && let Some(limit) = f.after_tokens
            && emitted_tokens >= limit
        {
            emit_chat_mid_stream_fault(&tx, f, &ctx).await;
            return;
        }

        if let Some(&delay) = schedule.get(step_idx) {
            sleep_if_nonzero(delay).await;
        }
        step_idx += 1;
        let chunk = json!({
            "id": completion_id,
            "object": "chat.completion.chunk",
            "created": DEFAULT_CREATED_TS,
            "model": model,
            "choices": [{
                "index": 0,
                "delta": { "content": tok },
                "logprobs": Value::Null,
                "finish_reason": Value::Null,
            }]
        });
        if !send_data(chunk.to_string()) {
            return;
        }
        emitted_tokens += 1;
    }

    // Mid-stream fault if `after_tokens` equals total emitted token count
    if let Some(ref f) = fault
        && let Some(limit) = f.after_tokens
        && emitted_tokens >= limit
    {
        emit_chat_mid_stream_fault(&tx, f, &ctx).await;
        return;
    }

    // Streamed tool calls (initial header delta + sliced argument deltas)
    let inter = cadence.base_inter_token();
    for (idx, tc) in tool_calls.iter().enumerate() {
        sleep_if_nonzero(inter).await;
        let init_chunk = json!({
            "id": completion_id,
            "object": "chat.completion.chunk",
            "created": DEFAULT_CREATED_TS,
            "model": model,
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": idx,
                        "id": tc.id,
                        "type": "function",
                        "function": {
                            "name": tc.name,
                            "arguments": ""
                        }
                    }]
                },
                "logprobs": Value::Null,
                "finish_reason": Value::Null,
            }]
        });
        if !send_data(init_chunk.to_string()) {
            return;
        }

        for slice in chunk_string_chars(&tc.arguments_str, tc.chunk_chars) {
            sleep_if_nonzero(inter).await;
            let arg_chunk = json!({
                "id": completion_id,
                "object": "chat.completion.chunk",
                "created": DEFAULT_CREATED_TS,
                "model": model,
                "choices": [{
                    "index": 0,
                    "delta": {
                        "tool_calls": [{
                            "index": idx,
                            "function": {
                                "arguments": slice
                            }
                        }]
                    },
                    "logprobs": Value::Null,
                    "finish_reason": Value::Null,
                }]
            });
            if !send_data(arg_chunk.to_string()) {
                return;
            }
        }
    }

    // Final stop chunk
    let stop_chunk = json!({
        "id": completion_id,
        "object": "chat.completion.chunk",
        "created": DEFAULT_CREATED_TS,
        "model": model,
        "choices": [{
            "index": 0,
            "delta": {},
            "logprobs": Value::Null,
            "finish_reason": finish_reason,
        }]
    });
    if !send_data(stop_chunk.to_string()) {
        return;
    }

    // Optional usage chunk when `stream_options.include_usage == true`
    if include_usage {
        let mut usage_obj = serde_json::Map::new();
        usage_obj.insert("prompt_tokens".to_string(), json!(usage.prompt_tokens));
        usage_obj.insert(
            "completion_tokens".to_string(),
            json!(usage.completion_tokens),
        );
        usage_obj.insert("total_tokens".to_string(), json!(usage.total_tokens()));
        if usage.reasoning_tokens > 0 {
            usage_obj.insert(
                "completion_tokens_details".to_string(),
                json!({ "reasoning_tokens": usage.reasoning_tokens }),
            );
        }
        let usage_chunk = json!({
            "id": completion_id,
            "object": "chat.completion.chunk",
            "created": DEFAULT_CREATED_TS,
            "model": model,
            "choices": [],
            "usage": Value::Object(usage_obj),
        });
        if !send_data(usage_chunk.to_string()) {
            return;
        }
    }

    let _ = send_data("[DONE]".to_string());
    let _ = tx.send(SseSinkMsg::Close);
}

async fn emit_chat_mid_stream_fault(
    tx: &mpsc::UnboundedSender<SseSinkMsg>,
    fault: &AiFaultConfig,
    ctx: &RequestContext,
) {
    if matches!(fault.kind, AiFaultKind::Abort) {
        // Give the HTTP transport a brief beat to flush already-emitted chunks
        // before terminating the body stream with an I/O error.
        crate::task::sleep(Duration::from_millis(10)).await;
        let _ = tx.send(SseSinkMsg::Error);
        return;
    }
    let message = fault.message.as_deref().map_or_else(
        || "Mid-stream server error".to_string(),
        |m| render_template_str(m, ctx),
    );
    let err_type = fault.error_type.as_deref().unwrap_or("server_error");
    let code = fault.code.as_deref().unwrap_or("stream_error");
    let payload = json!({
        "error": {
            "message": message,
            "type": err_type,
            "code": code,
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

// ---------------------------------------------------------------------------
// OpenAI Responses API (`protocol: openai_responses`)
// ---------------------------------------------------------------------------

pub(crate) async fn handle_responses(
    config: &AiResponseConfig,
    mut ctx: RequestContext,
    state_store: &Arc<DashMap<String, Value>>,
    req_seq: u64,
    active_fault: Option<AiFaultConfig>,
) -> DynamicStreamOutcome {
    let headers = openai_headers(config, req_seq);

    if let Some(ref fault) = active_fault
        && fault.after_tokens.is_none()
    {
        return upfront_fault_response(fault, &ctx, headers);
    }

    // Stateful `previous_response_id` resolution
    let previous_response_id = ctx
        .body_json
        .as_ref()
        .and_then(|v| v.get("previous_response_id"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let mut prior_state: Option<Value> = None;
    if config.stateful
        && let Some(ref prev_id) = previous_response_id
    {
        if let Some(entry) = state_store.get(prev_id) {
            prior_state = Some(entry.value().clone());
        } else if config.strict_state {
            let err_body = json!({
                "error": {
                    "message": format!("Previous response with id '{prev_id}' not found."),
                    "type": "invalid_request_error",
                    "param": "previous_response_id",
                    "code": "previous_response_not_found",
                }
            });
            return build_json_response(StatusCode::NOT_FOUND, headers, &err_body);
        }
    }

    // Always expose `vars.previous_response` (null on first turn, object on follow-ups)
    // when stateful mode is enabled so templates can branch with `{% if vars.previous_response %}`.
    if config.stateful {
        let vars = ctx.vars.get_or_insert_with(serde_json::Map::new);
        vars.insert(
            "previous_response".to_string(),
            prior_state.clone().unwrap_or(Value::Null),
        );
    }

    let model = resolve_model(config, &ctx, DEFAULT_OPENAI_MODEL);
    let cadence = TokenCadence::from_config(&config.cadence, config.tokens.as_deref());
    let content_text = config
        .content
        .as_deref()
        .map_or_default(|c| render_template_str(c, &ctx));
    let tool_calls = resolve_tool_calls(config, &ctx, "call");

    let tokens = if config.tokens.is_some()
        || matches!(
            config.cadence.chunk_by,
            Some(crate::config::ai::ChunkByConfig::Explicit(_))
        )
        || !content_text.is_empty()
    {
        cadence.tokenize(&content_text, &ctx)
    } else {
        Vec::new()
    };
    let full_text = if tokens.is_empty() {
        content_text
    } else {
        tokens.concat()
    };
    let has_text_item = !full_text.is_empty() || tool_calls.is_empty();

    let usage = resolve_usage(config, &ctx, &full_text, None);
    let response_id = format!("resp_ferrimock_{req_seq:08x}");
    let msg_id = format!("msg_ferrimock_{req_seq:08x}");

    let completed_response = build_responses_object(
        &response_id,
        &model,
        "completed",
        previous_response_id.as_deref(),
        prior_state.as_ref(),
        has_text_item.then_some((msg_id.as_str(), full_text.as_str())),
        &tool_calls,
        &usage,
        None,
    );

    if !should_stream(config.stream, &ctx) {
        sleep_if_nonzero(cadence.ttft).await;
        if config.stateful {
            state_store.insert(response_id, completed_response.clone());
        }
        return build_json_response(StatusCode::OK, headers, &completed_response);
    }

    let fault = active_fault;
    let stateful = config.stateful;
    let store = Arc::clone(state_store);

    let (tx, rx) = mpsc::unbounded_channel();
    crate::task::spawn(async move {
        stream_responses(
            tx,
            response_id,
            msg_id,
            model,
            previous_response_id,
            prior_state,
            cadence,
            has_text_item,
            tokens,
            full_text,
            tool_calls,
            completed_response,
            stateful,
            store,
            fault,
            ctx,
        )
        .await;
    });

    DynamicStreamOutcome::Sse {
        status: StatusCode::OK,
        headers,
        rx,
    }
}

fn build_responses_object(
    response_id: &str,
    model: &str,
    status: &str,
    previous_response_id: Option<&str>,
    prior_state: Option<&Value>,
    text_item: Option<(&str, &str)>,
    tool_calls: &[ResolvedToolCall],
    usage: &ResolvedUsage,
    error: Option<Value>,
) -> Value {
    let mut output = Vec::new();
    let mut output_text = String::new();

    if let Some((msg_id, text)) = text_item {
        output_text.push_str(text);
        output.push(json!({
            "id": msg_id,
            "type": "message",
            "status": status,
            "role": "assistant",
            "content": [{
                "type": "output_text",
                "text": text,
                "annotations": [],
            }]
        }));
    }

    for (idx, tc) in tool_calls.iter().enumerate() {
        output.push(json!({
            "id": format!("fc_{response_id}_{idx}"),
            "type": "function_call",
            "status": status,
            "call_id": tc.id,
            "name": tc.name,
            "arguments": tc.arguments_str,
        }));
    }

    let mut metadata = serde_json::Map::new();
    if let Some(prev_id) = previous_response_id {
        metadata.insert("linked_previous_response_id".to_string(), json!(prev_id));
    }
    if let Some(prior) = prior_state
        && let Some(prev_text) = prior.get("output_text").and_then(Value::as_str)
    {
        metadata.insert("previous_output_text".to_string(), json!(prev_text));
    }

    let mut obj = serde_json::Map::new();
    obj.insert("id".to_string(), json!(response_id));
    obj.insert("object".to_string(), json!("response"));
    obj.insert("created_at".to_string(), json!(DEFAULT_CREATED_TS));
    obj.insert("status".to_string(), json!(status));
    obj.insert("model".to_string(), json!(model));
    obj.insert(
        "previous_response_id".to_string(),
        previous_response_id.map_or(Value::Null, |id| json!(id)),
    );
    obj.insert("output".to_string(), Value::Array(output));
    obj.insert("output_text".to_string(), json!(output_text));
    obj.insert("metadata".to_string(), Value::Object(metadata));
    obj.insert(
        "usage".to_string(),
        json!({
            "input_tokens": usage.prompt_tokens,
            "output_tokens": usage.completion_tokens,
            "total_tokens": usage.total_tokens(),
        }),
    );
    obj.insert("error".to_string(), error.unwrap_or(Value::Null));
    Value::Object(obj)
}

async fn stream_responses(
    tx: mpsc::UnboundedSender<SseSinkMsg>,
    response_id: String,
    msg_id: String,
    model: String,
    previous_response_id: Option<String>,
    prior_state: Option<Value>,
    cadence: TokenCadence,
    has_text_item: bool,
    tokens: Vec<String>,
    full_text: String,
    tool_calls: Vec<ResolvedToolCall>,
    completed_response: Value,
    stateful: bool,
    state_store: Arc<DashMap<String, Value>>,
    fault: Option<AiFaultConfig>,
    ctx: RequestContext,
) {
    let mut seq = 0u64;
    let mut emit = |event_type: &str, mut payload: serde_json::Map<String, Value>| -> bool {
        payload.insert("type".to_string(), json!(event_type));
        payload.insert("sequence_number".to_string(), json!(seq));
        seq += 1;
        tx.send(SseSinkMsg::Message(SseMessage {
            id: None,
            event: Some(event_type.to_string()),
            data: Value::Object(payload).to_string(),
            retry: None,
        }))
        .is_ok()
    };

    let schedule = cadence.delay_schedule(tokens.len().max(1));
    if let Some(&ttft) = schedule.first() {
        sleep_if_nonzero(ttft).await;
    }

    let initial_response = json!({
        "id": response_id,
        "object": "response",
        "created_at": DEFAULT_CREATED_TS,
        "status": "in_progress",
        "model": model,
        "previous_response_id": previous_response_id,
        "output": [],
        "error": Value::Null,
    });

    // 0: response.created
    let mut created_map = serde_json::Map::new();
    created_map.insert("response".to_string(), initial_response.clone());
    if !emit("response.created", created_map) {
        return;
    }

    // 1: response.in_progress
    let mut in_prog_map = serde_json::Map::new();
    in_prog_map.insert("response".to_string(), initial_response);
    if !emit("response.in_progress", in_prog_map) {
        return;
    }

    let mut output_index = 0usize;

    if has_text_item {
        let mut added_item = serde_json::Map::new();
        added_item.insert("output_index".to_string(), json!(output_index));
        added_item.insert(
            "item".to_string(),
            json!({
                "id": msg_id,
                "type": "message",
                "status": "in_progress",
                "role": "assistant",
                "content": [],
            }),
        );
        if !emit("response.output_item.added", added_item) {
            return;
        }

        let mut part_added = serde_json::Map::new();
        part_added.insert("item_id".to_string(), json!(msg_id));
        part_added.insert("output_index".to_string(), json!(output_index));
        part_added.insert("content_index".to_string(), json!(0));
        part_added.insert(
            "part".to_string(),
            json!({ "type": "output_text", "text": "", "annotations": [] }),
        );
        if !emit("response.content_part.added", part_added) {
            return;
        }

        let mut emitted = 0usize;
        for (i, tok) in tokens.iter().enumerate() {
            if let Some(ref f) = fault
                && let Some(limit) = f.after_tokens
                && emitted >= limit
            {
                emit_responses_failed(
                    &tx,
                    &mut emit,
                    f,
                    &ctx,
                    &response_id,
                    &model,
                    previous_response_id.as_deref(),
                    prior_state.as_ref(),
                )
                .await;
                return;
            }
            if i > 0
                && let Some(&delay) = schedule.get(i)
            {
                sleep_if_nonzero(delay).await;
            }
            let mut delta_map = serde_json::Map::new();
            delta_map.insert("item_id".to_string(), json!(msg_id));
            delta_map.insert("output_index".to_string(), json!(output_index));
            delta_map.insert("content_index".to_string(), json!(0));
            delta_map.insert("delta".to_string(), json!(tok));
            if !emit("response.output_text.delta", delta_map) {
                return;
            }
            emitted += 1;
        }

        if let Some(ref f) = fault
            && let Some(limit) = f.after_tokens
            && emitted >= limit
        {
            emit_responses_failed(
                &tx,
                &mut emit,
                f,
                &ctx,
                &response_id,
                &model,
                previous_response_id.as_deref(),
                prior_state.as_ref(),
            )
            .await;
            return;
        }

        let mut text_done = serde_json::Map::new();
        text_done.insert("item_id".to_string(), json!(msg_id));
        text_done.insert("output_index".to_string(), json!(output_index));
        text_done.insert("content_index".to_string(), json!(0));
        text_done.insert("text".to_string(), json!(full_text));
        if !emit("response.output_text.done", text_done) {
            return;
        }

        let mut part_done = serde_json::Map::new();
        part_done.insert("item_id".to_string(), json!(msg_id));
        part_done.insert("output_index".to_string(), json!(output_index));
        part_done.insert("content_index".to_string(), json!(0));
        part_done.insert(
            "part".to_string(),
            json!({ "type": "output_text", "text": full_text, "annotations": [] }),
        );
        if !emit("response.content_part.done", part_done) {
            return;
        }

        let mut item_done = serde_json::Map::new();
        item_done.insert("output_index".to_string(), json!(output_index));
        item_done.insert(
            "item".to_string(),
            json!({
                "id": msg_id,
                "type": "message",
                "status": "completed",
                "role": "assistant",
                "content": [{
                    "type": "output_text",
                    "text": full_text,
                    "annotations": [],
                }]
            }),
        );
        if !emit("response.output_item.done", item_done) {
            return;
        }
        output_index += 1;
    }

    let inter = cadence.base_inter_token();
    for (idx, tc) in tool_calls.iter().enumerate() {
        let fc_id = format!("fc_{response_id}_{idx}");
        let mut fc_added = serde_json::Map::new();
        fc_added.insert("output_index".to_string(), json!(output_index));
        fc_added.insert(
            "item".to_string(),
            json!({
                "id": fc_id,
                "type": "function_call",
                "status": "in_progress",
                "call_id": tc.id,
                "name": tc.name,
                "arguments": "",
            }),
        );
        if !emit("response.output_item.added", fc_added) {
            return;
        }

        for slice in chunk_string_chars(&tc.arguments_str, tc.chunk_chars) {
            sleep_if_nonzero(inter).await;
            let mut arg_delta = serde_json::Map::new();
            arg_delta.insert("item_id".to_string(), json!(fc_id));
            arg_delta.insert("output_index".to_string(), json!(output_index));
            arg_delta.insert("delta".to_string(), json!(slice));
            if !emit("response.function_call_arguments.delta", arg_delta) {
                return;
            }
        }

        let mut arg_done = serde_json::Map::new();
        arg_done.insert("item_id".to_string(), json!(fc_id));
        arg_done.insert("output_index".to_string(), json!(output_index));
        arg_done.insert("arguments".to_string(), json!(tc.arguments_str));
        if !emit("response.function_call_arguments.done", arg_done) {
            return;
        }

        let mut fc_done = serde_json::Map::new();
        fc_done.insert("output_index".to_string(), json!(output_index));
        fc_done.insert(
            "item".to_string(),
            json!({
                "id": fc_id,
                "type": "function_call",
                "status": "completed",
                "call_id": tc.id,
                "name": tc.name,
                "arguments": tc.arguments_str,
            }),
        );
        if !emit("response.output_item.done", fc_done) {
            return;
        }
        output_index += 1;
    }

    // Persist stateful response BEFORE emitting `response.completed` so follow-up
    // requests immediately observe the stored `response_id`.
    if stateful {
        state_store.insert(response_id, completed_response.clone());
    }

    let mut completed_map = serde_json::Map::new();
    completed_map.insert("response".to_string(), completed_response);
    let _ = emit("response.completed", completed_map);
    let _ = tx.send(SseSinkMsg::Close);
}

async fn emit_responses_failed(
    tx: &mpsc::UnboundedSender<SseSinkMsg>,
    emit: &mut impl FnMut(&str, serde_json::Map<String, Value>) -> bool,
    fault: &AiFaultConfig,
    ctx: &RequestContext,
    response_id: &str,
    model: &str,
    previous_response_id: Option<&str>,
    prior_state: Option<&Value>,
) {
    if matches!(fault.kind, AiFaultKind::Abort) {
        crate::task::sleep(Duration::from_millis(10)).await;
        let _ = tx.send(SseSinkMsg::Error);
        return;
    }

    let code = fault.code.as_deref().unwrap_or("server_error");
    let message = fault.message.as_deref().map_or_else(
        || "Response generation failed mid-stream".to_string(),
        |m| render_template_str(m, ctx),
    );
    let failed_resp = build_responses_object(
        response_id,
        model,
        "failed",
        previous_response_id,
        prior_state,
        None,
        &[],
        &ResolvedUsage {
            prompt_tokens: 0,
            completion_tokens: 0,
            reasoning_tokens: 0,
        },
        Some(json!({
            "code": code,
            "message": message,
        })),
    );
    let mut map = serde_json::Map::new();
    map.insert("response".to_string(), failed_resp);
    let _ = emit("response.failed", map);
    let _ = tx.send(SseSinkMsg::Close);
}
