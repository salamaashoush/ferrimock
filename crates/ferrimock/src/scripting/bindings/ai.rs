//! First-class QuickJS AI / LLM bindings:
//! `ai.openai.{chat, responses}`, `ai.anthropic.messages`, `ai.gemini.generate`,
//! `ai.cadence`, and `AiResponse.{text, toolCall, toolCalls, thinking, error, stream}`.

// A function of a script's takes its arguments and `Ctx` by value.
#![allow(clippy::needless_pass_by_value)]

use std::time::Duration;

use ferrijs::host::Saved;
use ferrijs::js::{Ctx, Exception, Func, Object, Opt, OrThrow, Value};
use serde_json::{Value as JsonValue, json};

use super::response;
use crate::ai::cadence::{ChunkBy, DEFAULT_CADENCE_SEED, TokenCadence};
use crate::config::ai::{
    AiFaultConfig, AiFaultKind, AiProtocol, AiRateLimitConfig, AiResponseConfig, AiToolCallConfig,
    AiUsageConfig, CadenceConfig, ChunkByConfig, DurationSpec, StreamMode,
};
use crate::handler::AI_RESPONSE_MARKER_HEADER;
use crate::scripting::slots::{ScriptAiFilter, ScriptMockKind, ScriptMockSpec, with_slots};

fn to_js<'js>(ctx: &Ctx<'js>, value: &JsonValue) -> ferrijs::js::Result<Value<'js>> {
    ferrijs::value::json_to_js(ctx, value)
}

fn from_js_opt(value: Option<Value<'_>>) -> ferrijs::js::Result<JsonValue> {
    match value.filter(|v| !v.is_undefined() && !v.is_null()) {
        None => Ok(JsonValue::Object(serde_json::Map::new())),
        Some(v) => {
            let ctx = v.ctx().clone();
            ferrijs_serde::from_value(v).or_throw(&ctx)
        }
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
        match obj
            .get("chunkBy")
            .or_else(|| obj.get("chunk_by"))
            .and_then(JsonValue::as_str)
        {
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

fn parse_cadence_config(obj: &serde_json::Map<String, JsonValue>) -> CadenceConfig {
    let ttft = obj
        .get("ttftMs")
        .or_else(|| obj.get("ttft_ms"))
        .and_then(JsonValue::as_u64)
        .map(|ms| DurationSpec(Duration::from_millis(ms)));
    let inter_token = obj
        .get("interTokenMs")
        .or_else(|| obj.get("inter_token_ms"))
        .and_then(JsonValue::as_u64)
        .map(|ms| DurationSpec(Duration::from_millis(ms)));
    let tokens_per_sec = obj
        .get("tokensPerSec")
        .or_else(|| obj.get("tokens_per_sec"))
        .and_then(JsonValue::as_f64);
    let jitter = obj
        .get("jitterMs")
        .or_else(|| obj.get("jitter_ms"))
        .and_then(JsonValue::as_u64)
        .map(|ms| DurationSpec(Duration::from_millis(ms)));
    let seed = obj.get("seed").and_then(JsonValue::as_u64);
    let chunk_by = if let Some(n) = obj
        .get("fixedChars")
        .or_else(|| obj.get("fixed_chars"))
        .and_then(JsonValue::as_u64)
        .and_then(|n| usize::try_from(n).ok())
    {
        Some(ChunkByConfig::FixedChars(n.max(1)))
    } else {
        match obj
            .get("chunkBy")
            .or_else(|| obj.get("chunk_by"))
            .and_then(JsonValue::as_str)
        {
            Some("char") => Some(ChunkByConfig::Char),
            Some("word") => Some(ChunkByConfig::Word),
            _ => None,
        }
    };

    CadenceConfig {
        ttft,
        inter_token,
        tokens_per_sec,
        jitter,
        seed,
        chunk_by,
    }
}

fn apply_common_ai_opts(cfg: &mut AiResponseConfig, opts: &serde_json::Map<String, JsonValue>) {
    if let Some(m) = opts.get("model").and_then(JsonValue::as_str) {
        cfg.model = Some(m.to_string());
    }
    if let Some(fr) = opts
        .get("finishReason")
        .or_else(|| opts.get("finish_reason"))
        .and_then(JsonValue::as_str)
    {
        cfg.finish_reason = Some(fr.to_string());
    }
    if let Some(stream_val) = opts.get("stream") {
        if let Some(b) = stream_val.as_bool() {
            cfg.stream = if b {
                StreamMode::True
            } else {
                StreamMode::False
            };
        } else if stream_val.as_str() == Some("auto") {
            cfg.stream = StreamMode::Auto;
        }
    }
    if let Some(sig) = opts
        .get("thinkingSignature")
        .or_else(|| opts.get("thinking_signature"))
        .or_else(|| opts.get("signature"))
        .and_then(JsonValue::as_str)
    {
        cfg.thinking_signature = Some(sig.to_string());
    }
    if let Some(u) = opts.get("usage").and_then(JsonValue::as_object) {
        cfg.usage = Some(AiUsageConfig {
            prompt_tokens: u
                .get("promptTokens")
                .or_else(|| u.get("prompt_tokens"))
                .or_else(|| u.get("inputTokens"))
                .or_else(|| u.get("input_tokens"))
                .and_then(JsonValue::as_u64),
            completion_tokens: u
                .get("completionTokens")
                .or_else(|| u.get("completion_tokens"))
                .or_else(|| u.get("outputTokens"))
                .or_else(|| u.get("output_tokens"))
                .and_then(JsonValue::as_u64),
            reasoning_tokens: u
                .get("reasoningTokens")
                .or_else(|| u.get("reasoning_tokens"))
                .or_else(|| u.get("thoughtsTokens"))
                .and_then(JsonValue::as_u64),
        });
    }
    if let Some(cad) = opts.get("cadence").and_then(JsonValue::as_object) {
        cfg.cadence = parse_cadence_config(cad);
    } else if opts.contains_key("ttftMs")
        || opts.contains_key("interTokenMs")
        || opts.contains_key("tokensPerSec")
        || opts.contains_key("jitterMs")
        || opts.contains_key("seed")
        || opts.contains_key("chunkBy")
    {
        cfg.cadence = parse_cadence_config(opts);
    }
    if let Some(rl) = opts
        .get("rateLimit")
        .or_else(|| opts.get("rate_limit"))
        .and_then(JsonValue::as_object)
    {
        cfg.rate_limit = Some(AiRateLimitConfig {
            limit_requests: rl
                .get("limitRequests")
                .or_else(|| rl.get("limit_requests"))
                .and_then(JsonValue::as_u64),
            remaining_requests: rl
                .get("remainingRequests")
                .or_else(|| rl.get("remaining_requests"))
                .and_then(JsonValue::as_u64),
            reset_requests: rl
                .get("resetRequests")
                .or_else(|| rl.get("reset_requests"))
                .and_then(JsonValue::as_str)
                .map(str::to_string),
            limit_tokens: rl
                .get("limitTokens")
                .or_else(|| rl.get("limit_tokens"))
                .and_then(JsonValue::as_u64),
            remaining_tokens: rl
                .get("remainingTokens")
                .or_else(|| rl.get("remaining_tokens"))
                .and_then(JsonValue::as_u64),
            reset_tokens: rl
                .get("resetTokens")
                .or_else(|| rl.get("reset_tokens"))
                .and_then(JsonValue::as_str)
                .map(str::to_string),
            request_id: rl
                .get("requestId")
                .or_else(|| rl.get("request_id"))
                .and_then(JsonValue::as_str)
                .map(str::to_string),
        });
    }
}

/// `ai.cadence({ content?, tokens?, ttftMs?, interTokenMs?, tokensPerSec?, jitterMs?, seed?, chunkBy? })`
fn ai_cadence<'js>(ctx: Ctx<'js>, options: Opt<Value<'js>>) -> ferrijs::js::Result<Value<'js>> {
    let raw = from_js_opt(options.0)?;
    let obj = raw
        .as_object()
        .ok_or("ai.cadence expects an options object")
        .or_type_error(&ctx)?;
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

// ---------------------------------------------------------------------------
// First-class registration: ai.openai.{chat, responses}, ai.anthropic.messages,
// ai.gemini.generate
// ---------------------------------------------------------------------------

fn register_ai_handler<'js>(
    ctx: &Ctx<'js>,
    protocol: AiProtocol,
    first: Value<'js>,
    second: Option<Value<'js>>,
    third: Option<Object<'js>>,
) -> ferrijs::js::Result<()> {
    let (filter_obj, handler_val, opts_obj): (
        Option<Object<'js>>,
        Value<'js>,
        Option<Object<'js>>,
    ) = if first.is_function() {
        let opts = second.and_then(Value::into_object);
        (None, first, opts)
    } else {
        let filter = first.into_object();
        let handler = second.ok_or_else(|| {
            Exception::throw_type(ctx, "AI handler registration requires a resolver function")
        })?;
        (filter, handler, third)
    };

    let handler = handler_val
        .into_function()
        .ok_or_else(|| Exception::throw_type(ctx, "AI handler resolver must be a function"))?;

    let mut filter = ScriptAiFilter::default();
    let mut endpoint: Option<String> = None;
    let mut once = false;
    let mut times: Option<u32> = None;
    let mut id: Option<String> = None;

    if let Some(f) = filter_obj {
        filter.model = f.get::<_, Option<String>>("model")?;
        filter.prompt = f.get::<_, Option<String>>("prompt")?;
        filter.system = f.get::<_, Option<String>>("system")?;
        filter.tool_result = f
            .get::<_, Option<String>>("toolResult")?
            .or(f.get::<_, Option<String>>("tool_result")?);
        filter.has_tool_result = f
            .get::<_, Option<bool>>("hasToolResult")?
            .or(f.get::<_, Option<bool>>("has_tool_result")?);
        filter.stream = f.get::<_, Option<bool>>("stream")?;
        endpoint = f
            .get::<_, Option<String>>("url")?
            .or(f.get::<_, Option<String>>("endpoint")?);
    }

    if let Some(o) = opts_obj {
        once = o.get::<_, Option<bool>>("once")?.unwrap_or(false);
        times = o.get::<_, Option<u32>>("times")?;
        id = o.get::<_, Option<String>>("id")?;
        if endpoint.is_none() {
            endpoint = o
                .get::<_, Option<String>>("url")?
                .or(o.get::<_, Option<String>>("endpoint")?);
        }
    }

    let is_generator = super::register::is_generator_fn(&handler);
    let persistent = Saved::save(ctx, handler);
    with_slots(ctx, |slots| {
        let slot = slots.insert(persistent);
        slots.push_spec(ScriptMockSpec {
            kind: ScriptMockKind::Ai {
                protocol,
                filter: Box::new(filter),
                endpoint,
                times,
                id,
            },
            slot,
            once,
            is_generator,
        });
    });
    Ok(())
}

fn ai_openai_chat<'js>(
    ctx: Ctx<'js>,
    first: Value<'js>,
    second: Opt<Value<'js>>,
    third: Opt<Object<'js>>,
) -> ferrijs::js::Result<()> {
    register_ai_handler(&ctx, AiProtocol::OpenaiChat, first, second.0, third.0)
}

fn ai_openai_responses<'js>(
    ctx: Ctx<'js>,
    first: Value<'js>,
    second: Opt<Value<'js>>,
    third: Opt<Object<'js>>,
) -> ferrijs::js::Result<()> {
    register_ai_handler(&ctx, AiProtocol::OpenaiResponses, first, second.0, third.0)
}

fn ai_anthropic_messages<'js>(
    ctx: Ctx<'js>,
    first: Value<'js>,
    second: Opt<Value<'js>>,
    third: Opt<Object<'js>>,
) -> ferrijs::js::Result<()> {
    register_ai_handler(&ctx, AiProtocol::Anthropic, first, second.0, third.0)
}

fn ai_gemini_generate<'js>(
    ctx: Ctx<'js>,
    first: Value<'js>,
    second: Opt<Value<'js>>,
    third: Opt<Object<'js>>,
) -> ferrijs::js::Result<()> {
    register_ai_handler(&ctx, AiProtocol::Gemini, first, second.0, third.0)
}

// ---------------------------------------------------------------------------
// AiResponse builders
// ---------------------------------------------------------------------------

fn make_ai_response<'js>(
    ctx: &Ctx<'js>,
    config: &AiResponseConfig,
) -> ferrijs::js::Result<Value<'js>> {
    response::configured(ctx, AI_RESPONSE_MARKER_HEADER, config)
}

fn ai_resp_text<'js>(
    ctx: Ctx<'js>,
    content: String,
    opts: Opt<Value<'js>>,
) -> ferrijs::js::Result<Value<'js>> {
    let mut cfg = AiResponseConfig {
        content: Some(content),
        ..AiResponseConfig::default()
    };
    let raw = from_js_opt(opts.0)?;
    if let Some(map) = raw.as_object() {
        apply_common_ai_opts(&mut cfg, map);
    }
    make_ai_response(&ctx, &cfg)
}

fn ai_resp_tool_call<'js>(
    ctx: Ctx<'js>,
    name: String,
    arguments: Opt<Value<'js>>,
    opts: Opt<Value<'js>>,
) -> ferrijs::js::Result<Value<'js>> {
    let args_val = from_js_opt(arguments.0)?;
    let raw_opts = from_js_opt(opts.0)?;
    let opts_map = raw_opts.as_object();
    let call_id = opts_map
        .and_then(|m| m.get("id").and_then(JsonValue::as_str))
        .map(str::to_string);
    let chunk_chars = opts_map
        .and_then(|m| {
            m.get("argumentChunkChars")
                .or_else(|| m.get("argument_chunk_chars"))
                .and_then(JsonValue::as_u64)
        })
        .and_then(|n| usize::try_from(n).ok());

    let mut cfg = AiResponseConfig {
        tool_calls: vec![AiToolCallConfig {
            id: call_id,
            name,
            arguments: args_val,
            argument_chunk_chars: chunk_chars,
        }],
        ..AiResponseConfig::default()
    };
    if let Some(map) = opts_map {
        apply_common_ai_opts(&mut cfg, map);
    }
    make_ai_response(&ctx, &cfg)
}

fn ai_resp_tool_calls<'js>(
    ctx: Ctx<'js>,
    calls: Value<'js>,
    opts: Opt<Value<'js>>,
) -> ferrijs::js::Result<Value<'js>> {
    let calls_json = from_js_opt(Some(calls))?;
    let arr = calls_json
        .as_array()
        .ok_or_else(|| Exception::throw_type(&ctx, "AiResponse.toolCalls expects an array"))?;
    let mut tool_calls = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(obj) = entry.as_object() else {
            return Err(Exception::throw_type(
                &ctx,
                "Each tool call must be an object with { name, arguments }",
            ));
        };
        let name = obj
            .get("name")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| Exception::throw_type(&ctx, "Tool call missing string 'name'"))?
            .to_string();
        let id = obj
            .get("id")
            .and_then(JsonValue::as_str)
            .map(str::to_string);
        let arguments = obj.get("arguments").cloned().unwrap_or_else(|| json!({}));
        let argument_chunk_chars = obj
            .get("argumentChunkChars")
            .or_else(|| obj.get("argument_chunk_chars"))
            .and_then(JsonValue::as_u64)
            .and_then(|n| usize::try_from(n).ok());
        tool_calls.push(AiToolCallConfig {
            id,
            name,
            arguments,
            argument_chunk_chars,
        });
    }
    let mut cfg = AiResponseConfig {
        tool_calls,
        ..AiResponseConfig::default()
    };
    let raw_opts = from_js_opt(opts.0)?;
    if let Some(map) = raw_opts.as_object() {
        apply_common_ai_opts(&mut cfg, map);
    }
    make_ai_response(&ctx, &cfg)
}

fn ai_resp_thinking<'js>(
    ctx: Ctx<'js>,
    reasoning: String,
    content: String,
    opts: Opt<Value<'js>>,
) -> ferrijs::js::Result<Value<'js>> {
    let mut cfg = AiResponseConfig {
        reasoning: Some(reasoning),
        content: Some(content),
        ..AiResponseConfig::default()
    };
    let raw_opts = from_js_opt(opts.0)?;
    if let Some(map) = raw_opts.as_object() {
        apply_common_ai_opts(&mut cfg, map);
    }
    make_ai_response(&ctx, &cfg)
}

fn ai_resp_error<'js>(ctx: Ctx<'js>, opts: Value<'js>) -> ferrijs::js::Result<Value<'js>> {
    let raw = from_js_opt(Some(opts))?;
    let map = raw
        .as_object()
        .ok_or_else(|| Exception::throw_type(&ctx, "AiResponse.error expects an options object"))?;
    let kind_str = map
        .get("kind")
        .and_then(JsonValue::as_str)
        .unwrap_or("server_error");
    let kind = match kind_str {
        "rate_limit" | "rateLimit" => AiFaultKind::RateLimit,
        "context_length" | "contextLength" => AiFaultKind::ContextLength,
        "overloaded" => AiFaultKind::Overloaded,
        "abort" => AiFaultKind::Abort,
        "mid_stream_error" | "midStreamError" => AiFaultKind::MidStreamError,
        _ => AiFaultKind::ServerError,
    };
    let fault = AiFaultConfig {
        kind,
        rate: map.get("rate").and_then(JsonValue::as_f64),
        status: map
            .get("status")
            .and_then(JsonValue::as_u64)
            .and_then(|s| u16::try_from(s).ok()),
        message: map
            .get("message")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        code: map
            .get("code")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        error_type: map
            .get("errorType")
            .or_else(|| map.get("error_type"))
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        retry_after: map
            .get("retryAfter")
            .or_else(|| map.get("retry_after"))
            .and_then(JsonValue::as_u64),
        after_tokens: map
            .get("afterTokens")
            .or_else(|| map.get("after_tokens"))
            .and_then(JsonValue::as_u64)
            .and_then(|n| usize::try_from(n).ok()),
    };
    let mut cfg = AiResponseConfig {
        fault: Some(fault),
        ..AiResponseConfig::default()
    };
    if let Some(content) = map.get("content").and_then(JsonValue::as_str) {
        cfg.content = Some(content.to_string());
    }
    apply_common_ai_opts(&mut cfg, map);
    make_ai_response(&ctx, &cfg)
}

fn ai_resp_stream<'js>(
    ctx: Ctx<'js>,
    tokens_or_text: Value<'js>,
    opts: Opt<Value<'js>>,
) -> ferrijs::js::Result<Value<'js>> {
    let first = from_js_opt(Some(tokens_or_text))?;
    let mut cfg = AiResponseConfig {
        stream: StreamMode::True,
        ..AiResponseConfig::default()
    };
    match first {
        JsonValue::Array(arr) => {
            cfg.tokens = Some(
                arr.into_iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect(),
            );
        }
        JsonValue::String(s) => {
            cfg.content = Some(s);
        }
        JsonValue::Object(map) => {
            if let Some(s) = map.get("content").and_then(JsonValue::as_str) {
                cfg.content = Some(s.to_string());
            }
            if let Some(arr) = map.get("tokens").and_then(JsonValue::as_array) {
                cfg.tokens = Some(
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect(),
                );
            }
            apply_common_ai_opts(&mut cfg, &map);
        }
        _ => {}
    }
    let raw_opts = from_js_opt(opts.0)?;
    if let Some(map) = raw_opts.as_object() {
        apply_common_ai_opts(&mut cfg, map);
    }
    cfg.stream = StreamMode::True;
    make_ai_response(&ctx, &cfg)
}

/// Extract an [`AiResponseConfig`] if `value` was created by `AiResponse.*`.
pub fn extract_ai_response_config(value: &Value<'_>) -> Option<AiResponseConfig> {
    response::config_of(value, AI_RESPONSE_MARKER_HEADER)
}

pub fn install(ctx: &Ctx<'_>) -> ferrijs::js::Result<()> {
    let openai = Object::new(ctx.clone())?;
    openai.set("chat", Func::from(ai_openai_chat))?;
    openai.set("responses", Func::from(ai_openai_responses))?;

    let anthropic = Object::new(ctx.clone())?;
    anthropic.set("messages", Func::from(ai_anthropic_messages))?;

    let gemini = Object::new(ctx.clone())?;
    gemini.set("generate", Func::from(ai_gemini_generate))?;

    let ai = Object::new(ctx.clone())?;
    ai.set("cadence", Func::from(ai_cadence))?;
    ai.set("openai", openai)?;
    ai.set("anthropic", anthropic)?;
    ai.set("gemini", gemini)?;
    ctx.globals().set("ai", ai)?;

    let ai_resp = Object::new(ctx.clone())?;
    ai_resp.set("text", Func::from(ai_resp_text))?;
    ai_resp.set("toolCall", Func::from(ai_resp_tool_call))?;
    ai_resp.set("toolCalls", Func::from(ai_resp_tool_calls))?;
    ai_resp.set("thinking", Func::from(ai_resp_thinking))?;
    ai_resp.set("error", Func::from(ai_resp_error))?;
    ai_resp.set("stream", Func::from(ai_resp_stream))?;
    ctx.globals().set("AiResponse", ai_resp)?;

    Ok(())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use crate::engine::{MockMatcher, MockRegistry};
    use crate::scripting::{ScriptEngine, ScriptEngineConfig, ScriptHost};
    use crate::types::{DynamicStreamOutcome, RequestContext, SseSinkMsg, StreamingResponse};
    use ferrijs::RunOptions;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    #[tokio::test]
    async fn a_protocols_response_is_an_http_response() {
        let engine = ScriptEngine::new(ScriptEngineConfig::default())
            .await
            .expect("engine");
        let source = r#"
            const seen = [];
            for (const [response, marker] of [
                [AiResponse.text("hi"), "x-ferrimock-ai-response"],
                [McpResponse.text("hi"), "x-ferrimock-mcp-response"],
            ]) {
                seen.push([
                    response instanceof HttpResponse, response instanceof Response, response.status,
                    response.headers.get(marker), response.headers.get("content-type"),
                    JSON.stringify(await response.clone().json()).includes('"hi"'), response.bodyUsed,
                ]);
            }
            return seen"#;
        let run = engine
            .runtime()
            .eval_script(source, &[], RunOptions::default())
            .await;
        let one = json!([true, true, 200, "1", "application/json", true, false]);
        assert_eq!(run.result.expect("runs"), json!([one, one]));
    }

    #[tokio::test]
    async fn quickjs_ai_cadence_remains_deterministic() {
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
                                JSON.stringify({
                                    sameCadence: JSON.stringify(c1.delaysMs) === JSON.stringify(c2.delaysMs),
                                    tokenCount: c1.tokens.length,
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
        assert_eq!(json.get("sameCadence"), Some(&json!(true)));
        assert_eq!(json.get("tokenCount"), Some(&json!(2)));
    }

    #[tokio::test]
    async fn quickjs_ai_first_class_dsl_end_to_end() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("ai.ts");
        std::fs::write(
            &file,
            r#"
            import { ai, AiResponse } from "ferrimock";

            ai.openai.chat(({ prompt, hasToolResult, toolResults }) => {
                if (hasToolResult) {
                    return AiResponse.text(`Final: ${toolResults[0].content}`);
                }
                return AiResponse.toolCall("deploy_service", { target: prompt });
            });

            ai.anthropic.messages(({ prompt }) =>
                AiResponse.thinking("checking status", `Anthropic saw: ${prompt}`)
            );

            ai.gemini.generate(({ model }) =>
                AiResponse.text(`Gemini model=${model}`)
            );
            "#,
        )
        .unwrap();

        let host = ScriptHost::new();
        let defs = host.load_file(&file, Some(dir.path())).await.unwrap();
        assert_eq!(defs.len(), 3);

        let registry = MockRegistry::new();
        for d in defs {
            registry.add_mock(d);
        }
        let matcher = MockMatcher::new(registry);

        // Turn 1: OpenAI Chat returns tool call
        let turn1 = json!({
            "model": "gpt-4o",
            "stream": false,
            "messages": [{ "role": "user", "content": "prod" }]
        })
        .to_string();
        let m1 = matcher
            .find_match(
                &::http::Method::POST,
                "/v1/chat/completions",
                None,
                &::http::HeaderMap::new(),
                Some(turn1.as_bytes()),
            )
            .expect("openai chat matched");
        let Some(StreamingResponse::DynamicStream(sf1)) = &m1.mock.streaming else {
            panic!("expected DynamicStream");
        };
        let ctx1 = RequestContext::from_request(
            "POST",
            "/v1/chat/completions",
            None,
            &::http::HeaderMap::new(),
            Some(turn1.as_bytes()),
        );
        match sf1(ctx1).await.unwrap() {
            DynamicStreamOutcome::Buffered(resp) => {
                let v: Value = serde_json::from_slice(&resp.body).unwrap();
                assert_eq!(
                    v["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
                    "deploy_service"
                );
            }
            DynamicStreamOutcome::Sse { .. } => panic!("expected buffered JSON"),
        }

        // Turn 2: OpenAI Chat with tool result returns text streamed via SSE
        let turn2 = json!({
            "model": "gpt-4o",
            "stream": true,
            "messages": [
                { "role": "user", "content": "prod" },
                { "role": "assistant", "content": null, "tool_calls": [{ "id": "call_1", "type": "function", "function": { "name": "deploy_service", "arguments": "{}" } }] },
                { "role": "tool", "tool_call_id": "call_1", "content": "deployed ok" }
            ]
        })
        .to_string();
        let ctx2 = RequestContext::from_request(
            "POST",
            "/v1/chat/completions",
            None,
            &::http::HeaderMap::new(),
            Some(turn2.as_bytes()),
        );
        match sf1(ctx2).await.unwrap() {
            DynamicStreamOutcome::Sse { mut rx, .. } => {
                let mut combined = String::new();
                while let Some(msg) = rx.recv().await {
                    match msg {
                        SseSinkMsg::Message(m) => combined.push_str(&m.data),
                        SseSinkMsg::Close => break,
                        SseSinkMsg::Error => panic!("unexpected error"),
                    }
                }
                assert!(combined.contains("Final:"));
                assert!(combined.contains("deployed"));
                assert!(combined.contains("[DONE]"));
            }
            DynamicStreamOutcome::Buffered(_) => panic!("expected SSE stream"),
        }

        // Anthropic streaming with thinking
        let anth = json!({
            "model": "claude-sonnet-4-5-20250929",
            "stream": true,
            "messages": [{ "role": "user", "content": "health" }]
        })
        .to_string();
        let m2 = matcher
            .find_match(
                &::http::Method::POST,
                "/v1/messages",
                None,
                &::http::HeaderMap::new(),
                Some(anth.as_bytes()),
            )
            .expect("anthropic matched");
        let Some(StreamingResponse::DynamicStream(sf2)) = &m2.mock.streaming else {
            panic!("expected DynamicStream");
        };
        let ctx3 = RequestContext::from_request(
            "POST",
            "/v1/messages",
            None,
            &::http::HeaderMap::new(),
            Some(anth.as_bytes()),
        );
        match sf2(ctx3).await.unwrap() {
            DynamicStreamOutcome::Sse { mut rx, .. } => {
                let mut text = String::new();
                while let Some(msg) = rx.recv().await {
                    match msg {
                        SseSinkMsg::Message(m) => text.push_str(&m.data),
                        SseSinkMsg::Close => break,
                        SseSinkMsg::Error => panic!("unexpected error"),
                    }
                }
                assert!(text.contains("thinking_delta"));
                assert!(text.contains("Anthropic"));
            }
            DynamicStreamOutcome::Buffered(_) => panic!("expected SSE stream"),
        }

        // Gemini buffered JSON
        let gem = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hello" }] }]
        })
        .to_string();
        let m3 = matcher
            .find_match(
                &::http::Method::POST,
                "/v1beta/models/gemini-2.5-pro:generateContent",
                None,
                &::http::HeaderMap::new(),
                Some(gem.as_bytes()),
            )
            .expect("gemini matched");
        let Some(StreamingResponse::DynamicStream(sf3)) = &m3.mock.streaming else {
            panic!("expected DynamicStream");
        };
        let ctx4 = RequestContext::from_request(
            "POST",
            "/v1beta/models/gemini-2.5-pro:generateContent",
            None,
            &::http::HeaderMap::new(),
            Some(gem.as_bytes()),
        );
        match sf3(ctx4).await.unwrap() {
            DynamicStreamOutcome::Buffered(resp) => {
                let v: Value = serde_json::from_slice(&resp.body).unwrap();
                assert_eq!(
                    v["candidates"][0]["content"]["parts"][0]["text"],
                    "Gemini model=gemini-2.5-pro"
                );
            }
            DynamicStreamOutcome::Sse { .. } => panic!("expected buffered"),
        }
    }
}
