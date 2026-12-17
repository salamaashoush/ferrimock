//! QuickJS host helpers for 2026 AI / LLM / MCP mock scripts: `ai.*` and `mcp.*`.
//!
//! Installed onto `globalThis` so scripted handlers (`http.post(...)`, `sse(...)`)
//! can build wire-accurate OpenAI Chat, OpenAI Responses, Anthropic Messages,
//! Google Gemini, and MCP Streamable HTTP payloads and deterministic cadence
//! schedules without hand-assembling JSON envelopes.

// rquickjs `Func` targets must take FromJs params owned and the injected `Ctx`
// by value.
#![allow(clippy::needless_pass_by_value)]

use std::time::Duration;

use rquickjs::function::{Func, Opt};
use rquickjs::{Ctx, Object, Value};
use serde_json::{Value as JsonValue, json};

use crate::ai::cadence::{
    ChunkBy, DEFAULT_CADENCE_SEED, TokenCadence, chunk_string_chars, estimate_token_count,
};
use crate::config::ai::McpAuthConfig;

fn throw(message: impl std::fmt::Display) -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("ferrimock", "Error", message.to_string())
}

fn to_js<'js>(ctx: &Ctx<'js>, value: &JsonValue) -> rquickjs::Result<Value<'js>> {
    ferrijs::value::json_to_js(ctx, value)
}

fn from_js_opt(value: Option<Value<'_>>) -> rquickjs::Result<JsonValue> {
    match value.filter(|v| !v.is_undefined() && !v.is_null()) {
        None => Ok(JsonValue::Object(serde_json::Map::new())),
        Some(v) => ferrijs_serde::from_value(v).map_err(throw),
    }
}

fn parse_cadence_from_obj(obj: &serde_json::Map<String, JsonValue>) -> TokenCadence {
    let ttft = obj
        .get("ttftMs")
        .or_else(|| obj.get("ttft_ms"))
        .and_then(JsonValue::as_u64)
        .map_or(Duration::ZERO, Duration::from_millis);
    let inter_token = obj
        .get("interTokenMs")
        .or_else(|| obj.get("inter_token_ms"))
        .and_then(JsonValue::as_u64)
        .map(Duration::from_millis);
    let tokens_per_sec = obj
        .get("tokensPerSec")
        .or_else(|| obj.get("tokens_per_sec"))
        .and_then(JsonValue::as_f64);
    let jitter = obj
        .get("jitterMs")
        .or_else(|| obj.get("jitter_ms"))
        .and_then(JsonValue::as_u64)
        .map_or(Duration::ZERO, Duration::from_millis);
    let seed = obj
        .get("seed")
        .and_then(JsonValue::as_u64)
        .unwrap_or(DEFAULT_CADENCE_SEED);

    let chunk_by = if let Some(arr) = obj.get("tokens").and_then(JsonValue::as_array) {
        let explicit = arr
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        ChunkBy::Explicit(explicit)
    } else if let Some(n) = obj
        .get("fixedChars")
        .or_else(|| obj.get("fixed_chars"))
        .and_then(JsonValue::as_u64)
        .and_then(|n| usize::try_from(n).ok())
    {
        ChunkBy::FixedChars(n.max(1))
    } else {
        match obj.get("chunkBy").or_else(|| obj.get("chunk_by")).and_then(JsonValue::as_str) {
            Some("char") => ChunkBy::Char,
            _ => ChunkBy::Word,
        }
    };

    TokenCadence {
        ttft,
        inter_token,
        tokens_per_sec,
        jitter,
        seed,
        chunk_by,
    }
}

fn resolve_tokens(obj: &serde_json::Map<String, JsonValue>) -> (Vec<String>, String) {
    let cadence = parse_cadence_from_obj(obj);
    let content = obj
        .get("content")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let ctx = crate::types::RequestContext::new();
    let tokens = cadence.tokenize(content, &ctx);
    let full = if tokens.is_empty() {
        content.to_string()
    } else {
        tokens.concat()
    };
    (tokens, full)
}

/// `ai.cadence({ content?, tokens?, ttftMs?, interTokenMs?, tokensPerSec?, jitterMs?, seed?, chunkBy? })`
fn ai_cadence<'js>(ctx: Ctx<'js>, options: Opt<Value<'js>>) -> rquickjs::Result<Value<'js>> {
    let raw = from_js_opt(options.0)?;
    let obj = raw
        .as_object()
        .ok_or_else(|| throw("ai.cadence expects an options object"))?;
    let cadence = parse_cadence_from_obj(obj);
    let content = obj.get("content").and_then(JsonValue::as_str).unwrap_or("");
    let req_ctx = crate::types::RequestContext::new();
    let tokens = cadence.tokenize(content, &req_ctx);
    let count = obj
        .get("count")
        .and_then(JsonValue::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(tokens.len());
    let delays_ms: Vec<f64> = cadence
        .delay_schedule(count)
        .into_iter()
        .map(|d| d.as_secs_f64() * 1000.0)
        .collect();
    to_js(
        &ctx,
        &json!({
            "tokens": tokens,
            "delaysMs": delays_ms,
            "seed": cadence.seed,
        }),
    )
}

/// `ai.openaiChat({ model?, content?, reasoning?, finishReason? })`
fn ai_openai_chat<'js>(ctx: Ctx<'js>, options: Opt<Value<'js>>) -> rquickjs::Result<Value<'js>> {
    let raw = from_js_opt(options.0)?;
    let obj = raw
        .as_object()
        .ok_or_else(|| throw("ai.openaiChat expects an options object"))?;
    let model = obj.get("model").and_then(JsonValue::as_str).unwrap_or("gpt-4o");
    let (_, full) = resolve_tokens(obj);
    let finish_reason = obj
        .get("finishReason")
        .or_else(|| obj.get("finish_reason"))
        .and_then(JsonValue::as_str)
        .unwrap_or("stop");
    let completion_tokens = estimate_token_count(&full);
    let mut message = serde_json::Map::new();
    message.insert("role".to_string(), json!("assistant"));
    message.insert("content".to_string(), json!(full));
    if let Some(r) = obj.get("reasoning").and_then(JsonValue::as_str) {
        message.insert("reasoning_content".to_string(), json!(r));
    }
    to_js(
        &ctx,
        &json!({
            "id": "chatcmpl-ferrimock",
            "object": "chat.completion",
            "created": 1_740_000_000,
            "model": model,
            "choices": [{
                "index": 0,
                "message": JsonValue::Object(message),
                "finish_reason": finish_reason,
            }],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": completion_tokens,
                "total_tokens": 10 + completion_tokens,
            }
        }),
    )
}

/// `ai.openaiChatFrames({ model?, content?, tokens?, includeUsage? })`
fn ai_openai_chat_frames<'js>(
    ctx: Ctx<'js>,
    options: Opt<Value<'js>>,
) -> rquickjs::Result<Value<'js>> {
    let raw = from_js_opt(options.0)?;
    let obj = raw
        .as_object()
        .ok_or_else(|| throw("ai.openaiChatFrames expects an options object"))?;
    let model = obj.get("model").and_then(JsonValue::as_str).unwrap_or("gpt-4o");
    let (tokens, full) = resolve_tokens(obj);
    let include_usage = obj
        .get("includeUsage")
        .or_else(|| obj.get("include_usage"))
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);

    let mut frames = Vec::with_capacity(tokens.len() + 4);
    frames.push(json!({
        "data": json!({
            "id": "chatcmpl-ferrimock",
            "object": "chat.completion.chunk",
            "created": 1_740_000_000,
            "model": model,
            "choices": [{ "index": 0, "delta": { "role": "assistant", "content": "" }, "finish_reason": JsonValue::Null }]
        }).to_string()
    }));
    for tok in &tokens {
        frames.push(json!({
            "data": json!({
                "id": "chatcmpl-ferrimock",
                "object": "chat.completion.chunk",
                "created": 1_740_000_000,
                "model": model,
                "choices": [{ "index": 0, "delta": { "content": tok }, "finish_reason": JsonValue::Null }]
            }).to_string()
        }));
    }
    frames.push(json!({
        "data": json!({
            "id": "chatcmpl-ferrimock",
            "object": "chat.completion.chunk",
            "created": 1_740_000_000,
            "model": model,
            "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }]
        }).to_string()
    }));
    if include_usage {
        let comp = estimate_token_count(&full);
        frames.push(json!({
            "data": json!({
                "id": "chatcmpl-ferrimock",
                "object": "chat.completion.chunk",
                "created": 1_740_000_000,
                "model": model,
                "choices": [],
                "usage": { "prompt_tokens": 10, "completion_tokens": comp, "total_tokens": 10 + comp }
            }).to_string()
        }));
    }
    frames.push(json!({ "data": "[DONE]" }));
    to_js(&ctx, &JsonValue::Array(frames))
}

/// `ai.openaiResponsesFrames({ model?, content?, tokens? })`
fn ai_openai_responses_frames<'js>(
    ctx: Ctx<'js>,
    options: Opt<Value<'js>>,
) -> rquickjs::Result<Value<'js>> {
    let raw = from_js_opt(options.0)?;
    let obj = raw
        .as_object()
        .ok_or_else(|| throw("ai.openaiResponsesFrames expects an options object"))?;
    let model = obj.get("model").and_then(JsonValue::as_str).unwrap_or("gpt-4o");
    let (tokens, full) = resolve_tokens(obj);

    let mut seq = 0u64;
    let mut frames = Vec::new();
    let mut push = |event_type: &str, mut body: serde_json::Map<String, JsonValue>| {
        body.insert("type".to_string(), json!(event_type));
        body.insert("sequence_number".to_string(), json!(seq));
        seq += 1;
        frames.push(json!({
            "event": event_type,
            "data": JsonValue::Object(body).to_string(),
        }));
    };

    let init_resp = json!({
        "id": "resp_ferrimock",
        "object": "response",
        "status": "in_progress",
        "model": model,
        "output": [],
    });
    let mut m = serde_json::Map::new();
    m.insert("response".to_string(), init_resp.clone());
    push("response.created", m);

    let mut m = serde_json::Map::new();
    m.insert("response".to_string(), init_resp);
    push("response.in_progress", m);

    let mut m = serde_json::Map::new();
    m.insert("output_index".to_string(), json!(0));
    m.insert(
        "item".to_string(),
        json!({ "id": "msg_ferrimock", "type": "message", "status": "in_progress", "role": "assistant", "content": [] }),
    );
    push("response.output_item.added", m);

    let mut m = serde_json::Map::new();
    m.insert("item_id".to_string(), json!("msg_ferrimock"));
    m.insert("output_index".to_string(), json!(0));
    m.insert("content_index".to_string(), json!(0));
    m.insert(
        "part".to_string(),
        json!({ "type": "output_text", "text": "", "annotations": [] }),
    );
    push("response.content_part.added", m);

    for tok in &tokens {
        let mut dm = serde_json::Map::new();
        dm.insert("item_id".to_string(), json!("msg_ferrimock"));
        dm.insert("output_index".to_string(), json!(0));
        dm.insert("content_index".to_string(), json!(0));
        dm.insert("delta".to_string(), json!(tok));
        push("response.output_text.delta", dm);
    }

    let mut m = serde_json::Map::new();
    m.insert("item_id".to_string(), json!("msg_ferrimock"));
    m.insert("output_index".to_string(), json!(0));
    m.insert("content_index".to_string(), json!(0));
    m.insert("text".to_string(), json!(full));
    push("response.output_text.done", m);

    let mut m = serde_json::Map::new();
    m.insert("item_id".to_string(), json!("msg_ferrimock"));
    m.insert("output_index".to_string(), json!(0));
    m.insert("content_index".to_string(), json!(0));
    m.insert(
        "part".to_string(),
        json!({ "type": "output_text", "text": full, "annotations": [] }),
    );
    push("response.content_part.done", m);

    let completed_item = json!({
        "id": "msg_ferrimock",
        "type": "message",
        "status": "completed",
        "role": "assistant",
        "content": [{ "type": "output_text", "text": full, "annotations": [] }]
    });
    let mut m = serde_json::Map::new();
    m.insert("output_index".to_string(), json!(0));
    m.insert("item".to_string(), completed_item.clone());
    push("response.output_item.done", m);

    let comp = estimate_token_count(&full);
    let mut m = serde_json::Map::new();
    m.insert(
        "response".to_string(),
        json!({
            "id": "resp_ferrimock",
            "object": "response",
            "status": "completed",
            "model": model,
            "output": [completed_item],
            "output_text": full,
            "usage": { "input_tokens": 10, "output_tokens": comp, "total_tokens": 10 + comp },
        }),
    );
    push("response.completed", m);

    to_js(&ctx, &JsonValue::Array(frames))
}

/// `ai.anthropicFrames({ model?, content?, thinking?, tokens? })`
fn ai_anthropic_frames<'js>(
    ctx: Ctx<'js>,
    options: Opt<Value<'js>>,
) -> rquickjs::Result<Value<'js>> {
    let raw = from_js_opt(options.0)?;
    let obj = raw
        .as_object()
        .ok_or_else(|| throw("ai.anthropicFrames expects an options object"))?;
    let model = obj
        .get("model")
        .and_then(JsonValue::as_str)
        .unwrap_or("claude-sonnet-4-5-20250929");
    let (tokens, full) = resolve_tokens(obj);
    let thinking = obj.get("thinking").and_then(JsonValue::as_str);

    let mut frames = Vec::new();
    frames.push(json!({
        "event": "message_start",
        "data": json!({
            "type": "message_start",
            "message": {
                "id": "msg_ferrimock",
                "type": "message",
                "role": "assistant",
                "model": model,
                "content": [],
                "stop_reason": JsonValue::Null,
                "usage": { "input_tokens": 10, "output_tokens": 0 }
            }
        }).to_string(),
    }));

    let mut block_idx = 0usize;
    if let Some(thought) = thinking {
        frames.push(json!({
            "event": "content_block_start",
            "data": json!({ "type": "content_block_start", "index": block_idx, "content_block": { "type": "thinking", "thinking": "" } }).to_string(),
        }));
        for chunk in chunk_string_chars(thought, 16) {
            frames.push(json!({
                "event": "content_block_delta",
                "data": json!({ "type": "content_block_delta", "index": block_idx, "delta": { "type": "thinking_delta", "thinking": chunk } }).to_string(),
            }));
        }
        frames.push(json!({
            "event": "content_block_delta",
            "data": json!({ "type": "content_block_delta", "index": block_idx, "delta": { "type": "signature_delta", "signature": "sig_ferrimock" } }).to_string(),
        }));
        frames.push(json!({
            "event": "content_block_stop",
            "data": json!({ "type": "content_block_stop", "index": block_idx }).to_string(),
        }));
        block_idx += 1;
    }

    frames.push(json!({
        "event": "content_block_start",
        "data": json!({ "type": "content_block_start", "index": block_idx, "content_block": { "type": "text", "text": "" } }).to_string(),
    }));
    for tok in &tokens {
        frames.push(json!({
            "event": "content_block_delta",
            "data": json!({ "type": "content_block_delta", "index": block_idx, "delta": { "type": "text_delta", "text": tok } }).to_string(),
        }));
    }
    frames.push(json!({
        "event": "content_block_stop",
        "data": json!({ "type": "content_block_stop", "index": block_idx }).to_string(),
    }));

    frames.push(json!({
        "event": "message_delta",
        "data": json!({
            "type": "message_delta",
            "delta": { "stop_reason": "end_turn", "stop_sequence": JsonValue::Null },
            "usage": { "output_tokens": estimate_token_count(&full) }
        }).to_string(),
    }));
    frames.push(json!({
        "event": "message_stop",
        "data": json!({ "type": "message_stop" }).to_string(),
    }));

    to_js(&ctx, &JsonValue::Array(frames))
}

/// `ai.geminiFrames({ model?, content?, tokens? })`
fn ai_gemini_frames<'js>(ctx: Ctx<'js>, options: Opt<Value<'js>>) -> rquickjs::Result<Value<'js>> {
    let raw = from_js_opt(options.0)?;
    let obj = raw
        .as_object()
        .ok_or_else(|| throw("ai.geminiFrames expects an options object"))?;
    let model = obj
        .get("model")
        .and_then(JsonValue::as_str)
        .unwrap_or("gemini-2.5-flash");
    let (tokens, full) = resolve_tokens(obj);
    let comp = estimate_token_count(&full);

    let mut frames = Vec::with_capacity(tokens.len().max(1));
    for (idx, tok) in tokens.iter().enumerate() {
        let is_last = idx + 1 == tokens.len();
        let frame = if is_last {
            json!({
                "candidates": [{
                    "content": { "role": "model", "parts": [{ "text": tok }] },
                    "finishReason": "STOP",
                    "index": 0,
                }],
                "usageMetadata": {
                    "promptTokenCount": 10,
                    "candidatesTokenCount": comp,
                    "thoughtsTokenCount": 0,
                    "totalTokenCount": 10 + comp,
                },
                "modelVersion": model,
            })
        } else {
            json!({
                "candidates": [{
                    "content": { "role": "model", "parts": [{ "text": tok }] },
                    "index": 0,
                }],
                "modelVersion": model,
            })
        };
        frames.push(json!({ "data": frame.to_string() }));
    }

    to_js(&ctx, &JsonValue::Array(frames))
}

// ---------------------------------------------------------------------------
// MCP QuickJS helpers (`globalThis.mcp`)
// ---------------------------------------------------------------------------

fn mcp_result<'js>(ctx: Ctx<'js>, id: Value<'js>, result: Value<'js>) -> rquickjs::Result<Value<'js>> {
    let id_json: JsonValue = ferrijs_serde::from_value(id).map_err(throw)?;
    let res_json: JsonValue = ferrijs_serde::from_value(result).map_err(throw)?;
    to_js(
        &ctx,
        &json!({
            "jsonrpc": "2.0",
            "id": id_json,
            "result": res_json,
        }),
    )
}

fn mcp_error<'js>(
    ctx: Ctx<'js>,
    id: Value<'js>,
    code: i64,
    message: String,
    data: Opt<Value<'js>>,
) -> rquickjs::Result<Value<'js>> {
    let id_json: JsonValue = ferrijs_serde::from_value(id).map_err(throw)?;
    let mut err = serde_json::Map::new();
    err.insert("code".to_string(), json!(code));
    err.insert("message".to_string(), json!(message));
    if let Some(d) = data.0.filter(|v| !v.is_undefined() && !v.is_null()) {
        let d_json: JsonValue = ferrijs_serde::from_value(d).map_err(throw)?;
        err.insert("data".to_string(), d_json);
    }
    to_js(
        &ctx,
        &json!({
            "jsonrpc": "2.0",
            "id": id_json,
            "error": JsonValue::Object(err),
        }),
    )
}

fn mcp_progress<'js>(
    ctx: Ctx<'js>,
    progress_token: Value<'js>,
    progress: f64,
    total: Opt<f64>,
    message: Opt<String>,
) -> rquickjs::Result<Value<'js>> {
    let token_json: JsonValue = ferrijs_serde::from_value(progress_token).map_err(throw)?;
    let mut params = serde_json::Map::new();
    params.insert("progressToken".to_string(), token_json);
    params.insert("progress".to_string(), json!(progress));
    if let Some(t) = total.0 {
        params.insert("total".to_string(), json!(t));
    }
    if let Some(m) = message.0 {
        params.insert("message".to_string(), json!(m));
    }
    to_js(
        &ctx,
        &json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": JsonValue::Object(params),
        }),
    )
}

fn mcp_tool_result<'js>(
    ctx: Ctx<'js>,
    content_or_text: Value<'js>,
    structured_content: Opt<Value<'js>>,
    is_error: Opt<bool>,
) -> rquickjs::Result<Value<'js>> {
    let content_json: JsonValue = ferrijs_serde::from_value(content_or_text).map_err(throw)?;
    let content = match content_json {
        JsonValue::String(text) => json!([{ "type": "text", "text": text }]),
        JsonValue::Array(blocks) => JsonValue::Array(blocks),
        other => json!([{ "type": "text", "text": other.to_string() }]),
    };

    let mut out = serde_json::Map::new();
    out.insert("content".to_string(), content);
    if let Some(sc) = structured_content
        .0
        .filter(|v| !v.is_undefined() && !v.is_null())
    {
        let sc_json: JsonValue = ferrijs_serde::from_value(sc).map_err(throw)?;
        out.insert("structuredContent".to_string(), sc_json);
    }
    if is_error.0 == Some(true) {
        out.insert("isError".to_string(), json!(true));
    }
    to_js(&ctx, &JsonValue::Object(out))
}

fn mcp_oauth_metadata<'js>(
    ctx: Ctx<'js>,
    resource: String,
    authorization_servers: Value<'js>,
    scopes_supported: Opt<Value<'js>>,
) -> rquickjs::Result<Value<'js>> {
    let servers: Vec<String> = ferrijs_serde::from_value(authorization_servers).map_err(throw)?;
    let scopes: Vec<String> = match scopes_supported.0.filter(|v| !v.is_undefined() && !v.is_null())
    {
        Some(v) => ferrijs_serde::from_value(v).map_err(throw)?,
        None => Vec::new(),
    };
    let auth = McpAuthConfig {
        resource: Some(resource),
        authorization_servers: servers,
        scopes_supported: scopes,
        bearer_methods_supported: vec!["header".to_string()],
        resource_metadata_url: None,
        require_bearer: true,
        valid_tokens: Vec::new(),
    };
    let body = crate::ai::mcp::build_oauth_metadata_json(&auth, "/mcp");
    to_js(&ctx, &body)
}

pub fn install(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    let ai = Object::new(ctx.clone())?;
    ai.set("cadence", Func::from(ai_cadence))?;
    ai.set("openaiChat", Func::from(ai_openai_chat))?;
    ai.set("openaiChatFrames", Func::from(ai_openai_chat_frames))?;
    ai.set(
        "openaiResponsesFrames",
        Func::from(ai_openai_responses_frames),
    )?;
    ai.set("anthropicFrames", Func::from(ai_anthropic_frames))?;
    ai.set("geminiFrames", Func::from(ai_gemini_frames))?;
    ctx.globals().set("ai", ai)?;

    let mcp = Object::new(ctx.clone())?;
    mcp.set("result", Func::from(mcp_result))?;
    mcp.set("error", Func::from(mcp_error))?;
    mcp.set("progress", Func::from(mcp_progress))?;
    mcp.set("toolResult", Func::from(mcp_tool_result))?;
    mcp.set("oauthMetadata", Func::from(mcp_oauth_metadata))?;
    ctx.globals().set("mcp", mcp)?;

    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use crate::scripting::{ScriptEngine, ScriptEngineConfig};
    use ferrijs::RunOptions;

    #[tokio::test]
    async fn quickjs_ai_and_mcp_helpers_work_deterministically() {
        let engine = ScriptEngine::new(ScriptEngineConfig::default())
            .await
            .expect("engine");
        let run = engine
            .runtime()
            .run(
                RunOptions::default(),
                Box::new(|ctx| {
                    Box::pin(async move {
                        let out: String = ctx
                            .eval(
                                r#"
                                const c1 = ai.cadence({ content: "Hello world!", ttftMs: 10, interTokenMs: 5, jitterMs: 3, seed: 7 });
                                const c2 = ai.cadence({ content: "Hello world!", ttftMs: 10, interTokenMs: 5, jitterMs: 3, seed: 7 });
                                const respFrames = ai.openaiResponsesFrames({ model: "gpt-4o", content: "Hi there" });
                                const mcpRes = mcp.result(1, mcp.toolResult("ok", { answer: 42 }));
                                const meta = mcp.oauthMetadata("https://mcp.test/mcp", ["https://auth.test"], ["mcp:tools"]);
                                JSON.stringify({
                                    sameCadence: JSON.stringify(c1.delaysMs) === JSON.stringify(c2.delaysMs),
                                    tokenCount: c1.tokens.length,
                                    respSeqs: respFrames.map(f => JSON.parse(f.data).sequence_number),
                                    mcpStructured: mcpRes.result.structuredContent.answer,
                                    metaResource: meta.resource,
                                });
                                "#,
                            )
                            .map_err(|e| ferrijs::ScriptError::internal(e.to_string()))?;
                        Ok(out)
                    })
                }),
            )
            .await;

        let json: serde_json::Value =
            serde_json::from_str(&run.result.expect("script ok")).expect("valid json");
        assert_eq!(json.get("sameCadence"), Some(&serde_json::json!(true)));
        assert_eq!(json.get("tokenCount"), Some(&serde_json::json!(2)));
        let seqs = json
            .get("respSeqs")
            .and_then(serde_json::Value::as_array)
            .expect("seqs array");
        for (i, v) in seqs.iter().enumerate() {
            assert_eq!(v.as_u64(), Some(i as u64));
        }
        assert_eq!(json.get("mcpStructured"), Some(&serde_json::json!(42)));
        assert_eq!(
            json.get("metaResource"),
            Some(&serde_json::json!("https://mcp.test/mcp"))
        );
    }
}
