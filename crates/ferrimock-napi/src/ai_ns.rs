//! First-class AI / LLM namespace bindings: `ai.openaiChat()`,
//! `ai.openaiResponses()`, `ai.anthropicMessages()`, and `ai.geminiGenerate()`.

use crate::handler_bridge::js_to_handler_bridge;
use crate::http_ns::RequestHandler;
use crate::request_context::{AiRequestInfo, HandlerKind};
use crate::types::HandlerResponse;
use ferrimock::config::ai::{AiProtocol, AiResponseConfig};
use ferrimock::handler::{self, AI_RESPONSE_MARKER_HEADER};
use ferrimock::types::{
    AiMatcher, AiStringPattern, AiTextPattern, DynamicResponse, DynamicStreamOutcome, HostMatcher,
    MockDefinition, RequestContext, UrlPattern,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use smallvec::SmallVec;

/// Optional AI request matcher filter for `ai.openaiChat`, `ai.openaiResponses`,
/// `ai.anthropicMessages`, and `ai.geminiGenerate`.
#[napi(object)]
#[derive(Default)]
pub struct AiMatchFilter {
    /// Model name matcher (`"gpt-4o"`, `"gpt-4*"`, `"~^claude-"`).
    pub model: Option<String>,
    /// Last user prompt matcher (case-insensitive substring, `=exact`, or `~regex`).
    pub prompt: Option<String>,
    /// System / developer instruction matcher.
    pub system: Option<String>,
    /// Tool/function result name or call-id matcher.
    pub tool_result: Option<String>,
    /// Whether the conversation carries any tool result (`true` or `false`).
    pub has_tool_result: Option<bool>,
    /// Whether the client requested streaming (`true` or `false`).
    pub stream: Option<bool>,
    /// Optional URL or path scope (e.g. `"https://api.openai.com/v1/chat/completions"`).
    pub url: Option<String>,
}

/// Registration options for `ai.*` handlers.
#[napi(object)]
#[derive(Default)]
pub struct AiHandlerOptions {
    /// Deactivate the handler after its first successful response.
    pub once: Option<bool>,
    /// Match at most `times` requests before deactivating.
    pub times: Option<u32>,
    /// Optional explicit mock ID (useful for `server.verify(id, ...)`).
    pub id: Option<String>,
    /// Optional URL or path scope.
    pub url: Option<String>,
}

fn apply_endpoint(mock: &mut MockDefinition, endpoint: &str) {
    let (host, path) = match UrlPattern::split_absolute_url(endpoint) {
        Some((host, path)) => (Some(host), path),
        None => (None, endpoint),
    };
    mock.request.url_patterns = SmallVec::from_elem(UrlPattern::exact(path), 1);
    if let Some(host) = host {
        mock.request.host = Some(HostMatcher::exact(host));
    }
}

fn build_ai_handler_mock(
    protocol: AiProtocol,
    filter: Option<AiMatchFilter>,
    handler_fn: Function<'_, AiRequestInfo, Promise<Option<HandlerResponse>>>,
    options: Option<AiHandlerOptions>,
    id_prefix: &str,
    label: &str,
) -> Result<RequestHandler> {
    let bridge = js_to_handler_bridge(handler_fn, HandlerKind::Ai)?;

    let mut endpoint = options.as_ref().and_then(|o| o.url.clone());
    let mut matcher = AiMatcher {
        protocol: Some(protocol),
        ..AiMatcher::default()
    };

    if let Some(f) = filter {
        if endpoint.is_none() {
            endpoint = f.url;
        }
        matcher.model = f
            .model
            .as_deref()
            .map(AiStringPattern::parse)
            .transpose()
            .map_err(|e| Error::from_reason(e.to_string()))?;
        matcher.prompt = f
            .prompt
            .as_deref()
            .map(AiTextPattern::parse)
            .transpose()
            .map_err(|e| Error::from_reason(e.to_string()))?;
        matcher.system = f
            .system
            .as_deref()
            .map(AiTextPattern::parse)
            .transpose()
            .map_err(|e| Error::from_reason(e.to_string()))?;
        matcher.tool_result = f
            .tool_result
            .as_deref()
            .map(AiStringPattern::parse)
            .transpose()
            .map_err(|e| Error::from_reason(e.to_string()))?;
        matcher.has_tool_result = f.has_tool_result;
        matcher.stream = f.stream;
    }

    let mut mock_def = handler::http::post("*", bridge.handler_fn.clone());
    let suffix = mock_def.id.rsplit(':').next().unwrap_or("0").to_string();
    mock_def.id = format!("handler:{id_prefix}:{suffix}").into();
    mock_def.request.ai_matcher = Some(matcher);

    if let Some(ref ep) = endpoint {
        apply_endpoint(&mut mock_def, ep);
    }

    if let Some(opts) = options {
        mock_def.times = opts.times.or((opts.once == Some(true)).then_some(1));
        if let Some(custom_id) = opts.id {
            mock_def.id = custom_id.into();
        }
    }

    let origin = endpoint.as_deref().unwrap_or("*");
    let pattern = format!("{label} (origin: {origin})");

    Ok(RequestHandler::host_resolved(
        mock_def,
        bridge.fn_ref,
        Some(pattern),
    ))
}

/// Register an OpenAI Chat Completions (`/v1/chat/completions`) handler.
#[napi(namespace = "ai", js_name = "openaiChat")]
pub fn openai_chat(
    filter: Option<AiMatchFilter>,
    handler_fn: Function<'_, AiRequestInfo, Promise<Option<HandlerResponse>>>,
    options: Option<AiHandlerOptions>,
) -> Result<RequestHandler> {
    build_ai_handler_mock(
        AiProtocol::OpenaiChat,
        filter,
        handler_fn,
        options,
        "AI_OPENAI_CHAT",
        "ai openai.chat",
    )
}

/// Register an OpenAI Responses API (`/v1/responses`) handler.
#[napi(namespace = "ai", js_name = "openaiResponses")]
pub fn openai_responses(
    filter: Option<AiMatchFilter>,
    handler_fn: Function<'_, AiRequestInfo, Promise<Option<HandlerResponse>>>,
    options: Option<AiHandlerOptions>,
) -> Result<RequestHandler> {
    build_ai_handler_mock(
        AiProtocol::OpenaiResponses,
        filter,
        handler_fn,
        options,
        "AI_OPENAI_RESPONSES",
        "ai openai.responses",
    )
}

/// Register an Anthropic Messages API (`/v1/messages`) handler.
#[napi(namespace = "ai", js_name = "anthropicMessages")]
pub fn anthropic_messages(
    filter: Option<AiMatchFilter>,
    handler_fn: Function<'_, AiRequestInfo, Promise<Option<HandlerResponse>>>,
    options: Option<AiHandlerOptions>,
) -> Result<RequestHandler> {
    build_ai_handler_mock(
        AiProtocol::Anthropic,
        filter,
        handler_fn,
        options,
        "AI_ANTHROPIC",
        "ai anthropic.messages",
    )
}

/// Register a Google Gemini (`:generateContent` / `:streamGenerateContent`) handler.
#[napi(namespace = "ai", js_name = "geminiGenerate")]
pub fn gemini_generate(
    filter: Option<AiMatchFilter>,
    handler_fn: Function<'_, AiRequestInfo, Promise<Option<HandlerResponse>>>,
    options: Option<AiHandlerOptions>,
) -> Result<RequestHandler> {
    build_ai_handler_mock(
        AiProtocol::Gemini,
        filter,
        handler_fn,
        options,
        "AI_GEMINI",
        "ai gemini.generate",
    )
}

/// What `AiResponse.text("hi", { … })` and the others make.
#[napi(namespace = "ai", js_name = "respond")]
pub fn respond(made: String, args: Vec<serde_json::Value>) -> Result<serde_json::Value> {
    AiResponseConfig::from_code(&made, args)
        .and_then(|config| Ok(serde_json::to_value(config)?))
        .map_err(|e| Error::from_reason(e.to_string()))
}

/// Check whether a JS handler returned an `AiResponse.*` marker response.
pub(crate) fn is_ai_marker_response(dynamic: &DynamicResponse) -> bool {
    dynamic.headers.as_ref().is_some_and(|h| {
        h.keys()
            .any(|k| k.eq_ignore_ascii_case(AI_RESPONSE_MARKER_HEADER))
    })
}

/// Lower an `AiResponse.*` marker payload into a protocol-accurate
/// [`DynamicStreamOutcome`] (either buffered JSON or live SSE stream).
pub(crate) async fn lower_ai_marker_response(
    default_protocol: Option<AiProtocol>,
    dynamic: DynamicResponse,
    ctx: RequestContext,
) -> Result<DynamicStreamOutcome> {
    let mut cfg: AiResponseConfig = serde_json::from_slice(&dynamic.body)
        .map_err(|e| Error::from_reason(format!("Invalid AiResponse payload: {e}")))?;
    if cfg.protocol.is_none() {
        cfg.protocol = default_protocol;
    }
    let driver = ferrimock::ai::build_ai_handler(cfg);
    driver(ctx)
        .await
        .map_err(|e| Error::from_reason(format!("AI response generation failed: {e}")))
}
