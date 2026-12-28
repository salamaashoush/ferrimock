//! First-class QuickJS AI / LLM bindings:
//! `ai.openai.{chat, responses}`, `ai.anthropic.messages`, `ai.gemini.generate`,
//! `ai.cadence`, and `AiResponse.{text, toolCall, toolCalls, thinking, error, stream}`.

// A function of a script's takes its arguments and `Ctx` by value.
#![allow(clippy::needless_pass_by_value)]

use ferrijs::js::{Class, Ctx, Exception, Func, Object, Opt, OrThrow, Rest, Value};
use serde_json::{Value as JsonValue, json};

use super::handler::{Handler, define};
use super::response;
use crate::ai::cadence::TokenCadence;
use crate::config::ai::{AiProtocol, AiResponseConfig, CadenceConfig, ChunkByConfig};
use crate::handler::AI_RESPONSE_MARKER_HEADER;
use crate::scripting::slots::{ScriptAiFilter, ScriptMockKind};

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

/// `ai.cadence({ content, tokens, count, ttft: "30ms", tokensPerSec: 120, seed: 42 })`:
/// the pieces that a text is sent in, and how long each of them takes.
fn ai_cadence<'js>(ctx: Ctx<'js>, options: Opt<Value<'js>>) -> ferrijs::js::Result<Value<'js>> {
    let JsonValue::Object(mut options) = from_js_opt(options.0)? else {
        return Err(Exception::throw_type(
            &ctx,
            "ai.cadence expects an options object",
        ));
    };
    let content = options.remove("content");
    let tokens = options.remove("tokens");
    let count = options.remove("count").and_then(|count| count.as_u64());
    let mut config: CadenceConfig =
        crate::config::from_code(options.into(), &["chunkBy"]).or_throw(&ctx)?;
    if let Some(tokens) = tokens {
        config.chunk_by = Some(ChunkByConfig::Explicit(
            serde_json::from_value(tokens).or_throw(&ctx)?,
        ));
    }
    let cadence = TokenCadence::from_config(&config, None);
    let content = content.as_ref().and_then(JsonValue::as_str).unwrap_or("");
    let tokens = cadence.tokenize(content, &crate::types::RequestContext::new());
    let count = count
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
) -> ferrijs::js::Result<Class<'js, Handler>> {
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
    let mut times: Option<u32> = None;
    let mut id: Option<String> = None;

    if let Some(f) = filter_obj {
        filter.model = f.get::<_, Option<String>>("model")?;
        filter.prompt = f.get::<_, Option<String>>("prompt")?;
        filter.system = f.get::<_, Option<String>>("system")?;
        filter.tool_result = f.get::<_, Option<String>>("toolResult")?;
        filter.has_tool_result = f.get::<_, Option<bool>>("hasToolResult")?;
        filter.stream = f.get::<_, Option<bool>>("stream")?;
        endpoint = f.get::<_, Option<String>>("url")?;
    }

    if let Some(o) = opts_obj {
        times = super::register::parse_times(Some(&o))?;
        id = o.get::<_, Option<String>>("id")?;
        if endpoint.is_none() {
            endpoint = o.get::<_, Option<String>>("url")?;
        }
    }

    let kind = ScriptMockKind::Ai {
        protocol,
        filter: Box::new(filter),
        endpoint,
        id,
    };
    define(ctx, kind, handler, times)
}

fn ai_openai_chat<'js>(
    ctx: Ctx<'js>,
    first: Value<'js>,
    second: Opt<Value<'js>>,
    third: Opt<Option<Object<'js>>>,
) -> ferrijs::js::Result<Class<'js, Handler>> {
    register_ai_handler(
        &ctx,
        AiProtocol::OpenaiChat,
        first,
        second.0,
        third.0.flatten(),
    )
}

fn ai_openai_responses<'js>(
    ctx: Ctx<'js>,
    first: Value<'js>,
    second: Opt<Value<'js>>,
    third: Opt<Option<Object<'js>>>,
) -> ferrijs::js::Result<Class<'js, Handler>> {
    register_ai_handler(
        &ctx,
        AiProtocol::OpenaiResponses,
        first,
        second.0,
        third.0.flatten(),
    )
}

fn ai_anthropic_messages<'js>(
    ctx: Ctx<'js>,
    first: Value<'js>,
    second: Opt<Value<'js>>,
    third: Opt<Option<Object<'js>>>,
) -> ferrijs::js::Result<Class<'js, Handler>> {
    register_ai_handler(
        &ctx,
        AiProtocol::Anthropic,
        first,
        second.0,
        third.0.flatten(),
    )
}

fn ai_gemini_generate<'js>(
    ctx: Ctx<'js>,
    first: Value<'js>,
    second: Opt<Value<'js>>,
    third: Opt<Option<Object<'js>>>,
) -> ferrijs::js::Result<Class<'js, Handler>> {
    register_ai_handler(&ctx, AiProtocol::Gemini, first, second.0, third.0.flatten())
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

/// `AiResponse.text("hi", { model: "m" })` and the others.
fn ai_response(
    made: &'static str,
) -> impl for<'js> Fn(Ctx<'js>, Rest<Value<'js>>) -> ferrijs::js::Result<Value<'js>> {
    move |ctx, args| {
        let args = args.0.into_iter().map(|arg| {
            if arg.is_undefined() {
                Ok(JsonValue::Null)
            } else {
                ferrijs_serde::from_value(arg).or_throw(&ctx)
            }
        });
        let args = args.collect::<ferrijs::js::Result<Vec<JsonValue>>>()?;
        let config = AiResponseConfig::from_code(made, args).or_type_error(&ctx)?;
        make_ai_response(&ctx, &config)
    }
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
    for made in [
        "text",
        "toolCall",
        "toolCalls",
        "thinking",
        "error",
        "stream",
    ] {
        let make = ferrijs::js::Function::new(ctx.clone(), ai_response(made))?;
        ai_resp.set(made, make)?;
    }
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
                                const c1 = ai.cadence({ content: "Hello world!", ttft: "10ms", interToken: "5ms", jitter: "3ms", seed: 7 });
                                const c2 = ai.cadence({ content: "Hello world!", ttft: "10ms", interToken: "5ms", jitter: "3ms", seed: 7 });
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
