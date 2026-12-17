//! Deterministic LLM streaming SSE wire-grammar & tool-call JSON reassembly DFAs.
//!
//! Works both offline on raw SSE byte streams (from recorded HARs or fixtures)
//! and online against live HTTP endpoints via [`check_ai_endpoint`].
//!
//! Supported wire protocols:
//! - [`AiStreamProtocol::OpenAiChat`] (`chat.completion.chunk` + `[DONE]`)
//! - [`AiStreamProtocol::OpenAiResponses`] (`response.created` .. `response.completed`)
//! - [`AiStreamProtocol::Anthropic`] (`message_start` .. `message_stop`)
//! - [`AiStreamProtocol::Gemini`] (`candidates` + `functionCall` + `usageMetadata`)

use std::collections::BTreeMap;
use std::collections::btree_map::Entry as BTreeEntry;
use std::time::{Duration, Instant};

use ferrimock::spec::validate::{ValidationDirection, validate_value_against_json_schema};
use ferrimock::streaming::SseFrameParser;
use ferrimock::types::SseMessage;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::report::CheckReport;
use crate::verdict::{
    CheckCategory, CheckConfig, CheckFinding, ConcreteRequest, Counterexample, DiagnosticSeverity,
    FindingVerdict,
};

/// LLM streaming SSE wire protocol validated by [`check_sse_stream`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiStreamProtocol {
    OpenAiChat,
    OpenAiResponses,
    Anthropic,
    Gemini,
}

impl AiStreamProtocol {
    /// Human-readable kebab/snake label for diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai_chat",
            Self::OpenAiResponses => "openai_responses",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }
}

/// A tool/function call reassembled from streamed SSE deltas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReassembledToolCall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub raw_arguments: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parsed_arguments: Option<Value>,
}

/// Result of deterministic DFA verification on an LLM SSE stream.
#[derive(Debug, Clone, Default)]
pub struct AiStreamCheckResult {
    pub findings: Vec<CheckFinding>,
    pub proved_count: usize,
    pub reassembled_text: String,
    pub tool_calls: Vec<ReassembledToolCall>,
}

/// Verify raw SSE bytes against the deterministic protocol DFA for `protocol`,
/// validating reassembled tool call arguments against `expected_tool_schemas`
/// (keyed by tool/function name).
#[must_use]
#[allow(clippy::implicit_hasher)]
pub fn check_sse_stream(
    protocol: AiStreamProtocol,
    raw_sse: &[u8],
    expected_tool_schemas: &FxHashMap<String, Value>,
) -> AiStreamCheckResult {
    let text = match std::str::from_utf8(raw_sse) {
        Ok(s) => s,
        Err(err) => {
            return AiStreamCheckResult {
                findings: vec![ai_finding(
                    "AI-00",
                    "ai-stream-invalid-utf8",
                    protocol.as_str(),
                    format!("SSE stream is not valid UTF-8: {err}"),
                    Some("Ensure the endpoint emits valid UTF-8 SSE frames."),
                )],
                proved_count: 0,
                reassembled_text: String::new(),
                tool_calls: Vec::new(),
            };
        }
    };

    let (frames, truncated_tail) = parse_sse_frames(text);
    let mut res = match protocol {
        AiStreamProtocol::OpenAiChat => check_openai_chat(&frames, expected_tool_schemas),
        AiStreamProtocol::OpenAiResponses => check_openai_responses(&frames, expected_tool_schemas),
        AiStreamProtocol::Anthropic => check_anthropic(&frames, expected_tool_schemas),
        AiStreamProtocol::Gemini => check_gemini(&frames, expected_tool_schemas),
    };
    if let Some(tail) = truncated_tail {
        res.findings.push(ai_finding(
            "AI-00",
            "ai-sse-truncated-frame",
            protocol.as_str(),
            format!(
                "SSE stream ended with an unterminated/truncated trailing frame (missing `\\n\\n`): `{tail}`"
            ),
            Some("Terminate every SSE event frame with a blank line (`\\n\\n`)."),
        ));
    }
    res
}

/// Issue a streaming POST request against a live AI endpoint and verify the
/// returned SSE wire stream against `protocol`'s deterministic DFA using the
/// default 30-second timeout.
///
/// If `tool_schemas` is empty, tool parameter schemas are automatically
/// extracted from `body["tools"]` according to `protocol`.
#[allow(clippy::implicit_hasher)]
pub async fn check_ai_endpoint(
    url: &str,
    protocol: AiStreamProtocol,
    headers: &[(String, String)],
    body: Value,
    tool_schemas: &FxHashMap<String, Value>,
) -> CheckReport {
    check_ai_endpoint_with_timeout(
        url,
        protocol,
        headers,
        body,
        tool_schemas,
        Duration::from_secs(30),
    )
    .await
}

/// Issue a streaming POST request against a live AI endpoint with an explicit
/// request timeout and verify the returned SSE wire stream against `protocol`'s
/// deterministic DFA.
///
/// If `tool_schemas` is empty, tool parameter schemas are automatically
/// extracted from `body["tools"]` according to `protocol`.
#[allow(clippy::implicit_hasher)]
pub async fn check_ai_endpoint_with_timeout(
    url: &str,
    protocol: AiStreamProtocol,
    headers: &[(String, String)],
    body: Value,
    tool_schemas: &FxHashMap<String, Value>,
    timeout: Duration,
) -> CheckReport {
    let start = Instant::now();
    let cfg = CheckConfig::default().with_rules(vec![CheckCategory::Ai]);
    let mut findings = Vec::new();
    let mut proved_count = 0usize;

    let inferred_schemas;
    let effective_schemas = if tool_schemas.is_empty() {
        inferred_schemas = extract_tool_schemas_from_request(protocol, &body);
        &inferred_schemas
    } else {
        tool_schemas
    };

    let client = match reqwest::Client::builder().timeout(timeout).build() {
        Ok(c) => c,
        Err(err) => {
            findings.push(ai_finding(
                "AI-00",
                "ai-endpoint-client-error",
                url,
                format!("Failed to construct HTTP client: {err}"),
                None,
            ));
            let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
            return CheckReport::from_parts(findings, proved_count, 0, elapsed_ms, &cfg);
        }
    };

    let mut req = client
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ACCEPT, "text/event-stream");
    for (name, value) in headers {
        req = req.header(name.as_str(), value.as_str());
    }

    let req_body_str = body.to_string();
    let resp = match req.body(req_body_str.clone()).send().await {
        Ok(r) => r,
        Err(err) => {
            let mut cx_req = ConcreteRequest::new("POST", url);
            cx_req.headers = headers.to_vec();
            cx_req.body = Some(req_body_str);
            let mut f = ai_finding(
                "AI-00",
                "ai-endpoint-request-failed",
                url,
                format!("HTTP request to AI endpoint failed: {err}"),
                Some("Verify the endpoint URL is reachable and accepts streaming POST requests."),
            );
            f.counterexample = Some(Counterexample::single(
                format!("POST {url} failed: {err}"),
                cx_req,
                Some("HTTP 200 text/event-stream".to_string()),
                Some(format!("transport error: {err}")),
                false,
            ));
            findings.push(f);
            let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
            return CheckReport::from_parts(findings, proved_count, 0, elapsed_ms, &cfg);
        }
    };

    let status = resp.status();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let raw_bytes = match resp.bytes().await {
        Ok(b) => b,
        Err(err) => {
            findings.push(ai_finding(
                "AI-00",
                "ai-endpoint-read-failed",
                url,
                format!("Failed to read streaming response body: {err}"),
                None,
            ));
            let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
            return CheckReport::from_parts(findings, proved_count, 0, elapsed_ms, &cfg);
        }
    };

    if !status.is_success() {
        let mut cx_req = ConcreteRequest::new("POST", url);
        cx_req.headers = headers.to_vec();
        cx_req.body = Some(req_body_str);
        let mut f = ai_finding(
            "AI-00",
            "ai-endpoint-http-status",
            url,
            format!("Expected HTTP 2xx SSE response, got HTTP {}", status.as_u16()),
            Some("Check API credentials, model name, and request payload."),
        );
        f.counterexample = Some(Counterexample::single(
            format!("POST {url} returned HTTP {}", status.as_u16()),
            cx_req,
            Some("HTTP 200 text/event-stream".to_string()),
            Some(format!("HTTP {} ({content_type})", status.as_u16())),
            true,
        ));
        findings.push(f);
        let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        return CheckReport::from_parts(findings, proved_count, 0, elapsed_ms, &cfg);
    }

    if content_type.to_ascii_lowercase().contains("text/event-stream") {
        proved_count += 1;
    } else {
        findings.push(ai_finding(
            "AI-00",
            "ai-endpoint-content-type",
            url,
            format!(
                "Expected Content-Type containing `text/event-stream`, got `{content_type}`"
            ),
            Some("Ensure streaming mode is enabled and `Content-Type: text/event-stream` is set."),
        ));
    }

    let stream_res = check_sse_stream(protocol, &raw_bytes, effective_schemas);
    proved_count += stream_res.proved_count;
    for mut finding in stream_res.findings {
        if finding.counterexample.is_none() {
            let mut cx_req = ConcreteRequest::new("POST", url);
            cx_req.headers = headers.to_vec();
            cx_req.body = Some(req_body_str.clone());
            finding.counterexample = Some(Counterexample::single(
                format!("SSE stream violation on POST {url}: {}", finding.message),
                cx_req,
                None,
                Some(finding.message.clone()),
                true,
            ));
        }
        findings.push(finding);
    }

    let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    CheckReport::from_parts(findings, proved_count, 0, elapsed_ms, &cfg)
}

/// Extract tool parameter JSON Schemas from an LLM request payload (`body["tools"]`).
#[must_use]
pub fn extract_tool_schemas_from_request(
    protocol: AiStreamProtocol,
    body: &Value,
) -> FxHashMap<String, Value> {
    let mut schemas = FxHashMap::default();
    let Some(tools) = body.get("tools").and_then(Value::as_array) else {
        return schemas;
    };

    for tool in tools {
        let Some(obj) = tool.as_object() else {
            continue;
        };
        match protocol {
            AiStreamProtocol::OpenAiChat => {
                if let Some(func) = obj.get("function").and_then(Value::as_object)
                    && let Some(name) = func.get("name").and_then(Value::as_str)
                    && !name.is_empty()
                    && let Some(params) = func.get("parameters")
                    && params.is_object()
                {
                    schemas.insert(name.to_string(), params.clone());
                }
            }
            AiStreamProtocol::OpenAiResponses => {
                if let Some(name) = obj.get("name").and_then(Value::as_str)
                    && !name.is_empty()
                    && let Some(params) = obj.get("parameters")
                    && params.is_object()
                {
                    schemas.insert(name.to_string(), params.clone());
                } else if let Some(func) = obj.get("function").and_then(Value::as_object)
                    && let Some(name) = func.get("name").and_then(Value::as_str)
                    && !name.is_empty()
                    && let Some(params) = func.get("parameters")
                    && params.is_object()
                {
                    schemas.insert(name.to_string(), params.clone());
                }
            }
            AiStreamProtocol::Anthropic => {
                if let Some(name) = obj.get("name").and_then(Value::as_str)
                    && !name.is_empty()
                    && let Some(input_schema) = obj.get("input_schema")
                    && input_schema.is_object()
                {
                    schemas.insert(name.to_string(), input_schema.clone());
                }
            }
            AiStreamProtocol::Gemini => {
                let decls = obj
                    .get("functionDeclarations")
                    .or_else(|| obj.get("function_declarations"))
                    .and_then(Value::as_array);
                if let Some(decls) = decls {
                    for decl in decls {
                        if let Some(d_obj) = decl.as_object()
                            && let Some(name) = d_obj.get("name").and_then(Value::as_str)
                            && !name.is_empty()
                            && let Some(params) = d_obj.get("parameters")
                            && params.is_object()
                        {
                            schemas.insert(name.to_string(), params.clone());
                        }
                    }
                }
            }
        }
    }

    schemas
}

fn parse_sse_frames(text: &str) -> (Vec<SseMessage>, Option<String>) {
    let mut parser = SseFrameParser::default();
    let frames = parser.push(text);
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let trailing = normalized
        .rsplit_once("\n\n")
        .map_or(normalized.as_str(), |(_, tail)| tail);
    let has_unterminated_frame = trailing.lines().any(|line| {
        let trimmed = line.trim();
        !trimmed.is_empty() && !trimmed.starts_with(':')
    });
    let truncated_tail = has_unterminated_frame.then(|| trailing.trim().to_string());
    (frames, truncated_tail)
}

fn ai_finding(
    code: &str,
    rule: &str,
    subject: impl Into<String>,
    message: impl Into<String>,
    fix_hint: Option<&str>,
) -> CheckFinding {
    CheckFinding {
        code: code.to_string(),
        rule: rule.to_string(),
        category: CheckCategory::Ai,
        severity: DiagnosticSeverity::Error,
        verdict: FindingVerdict::Violated,
        subject: subject.into(),
        message: message.into(),
        location: None,
        fix_hint: fix_hint.map(str::to_string),
        counterexample: None,
    }
}

fn validate_tool_call_json(
    code: &str,
    invalid_json_rule: &str,
    schema_rule: &str,
    tool_call: &mut ReassembledToolCall,
    expected_tool_schemas: &FxHashMap<String, Value>,
    findings: &mut Vec<CheckFinding>,
    proved_count: &mut usize,
) {
    let raw = tool_call.raw_arguments.trim();
    let parsed = match serde_json::from_str::<Value>(raw) {
        Ok(v) => {
            *proved_count += 1;
            v
        }
        Err(err) => {
            findings.push(ai_finding(
                code,
                invalid_json_rule,
                format!("tool:{}", tool_call.name),
                format!(
                    "Reassembled tool call `{}` arguments are not valid JSON: {err} (raw: `{raw}`)",
                    tool_call.name
                ),
                Some("Ensure streamed tool call argument fragments concatenate to valid JSON."),
            ));
            return;
        }
    };

    if let Some(schema) = expected_tool_schemas.get(&tool_call.name) {
        let violations =
            validate_value_against_json_schema(schema, &parsed, ValidationDirection::Request);
        if violations.is_empty() {
            *proved_count += 1;
        } else {
            let summary = violations
                .iter()
                .map(|v| format!("{} [{}]: {}", v.pointer, v.keyword, v.message))
                .collect::<Vec<_>>()
                .join("; ");
            findings.push(ai_finding(
                code,
                schema_rule,
                format!("tool:{}", tool_call.name),
                format!(
                    "Reassembled tool call `{}` arguments violated expected JSON Schema: {summary}",
                    tool_call.name
                ),
                Some("Ensure emitted tool arguments conform to the declared function schema."),
            ));
        }
    }

    tool_call.parsed_arguments = Some(parsed);
}

// ============================================================================
// 1. OpenAI Chat Completions DFA (`AI-01`)
// ============================================================================

struct OpenAiChatToolState {
    id: Option<String>,
    name: Option<String>,
    args: String,
    initialized: bool,
    flagged_uninitialized: bool,
}

fn check_openai_chat(
    frames: &[SseMessage],
    expected_tool_schemas: &FxHashMap<String, Value>,
) -> AiStreamCheckResult {
    let mut findings = Vec::new();
    let mut proved_count = 0usize;
    let mut reassembled_text = String::new();

    if frames.is_empty() {
        findings.push(ai_finding(
            "AI-01",
            "ai-openai-chat-empty-stream",
            "openai_chat",
            "OpenAI Chat SSE stream contained zero frames",
            Some("Emit at least one `chat.completion.chunk` frame followed by `data: [DONE]`."),
        ));
        return AiStreamCheckResult {
            findings,
            proved_count,
            reassembled_text,
            tool_calls: Vec::new(),
        };
    }

    let mut saw_done = false;
    let mut saw_error_frame = false;
    let mut expected_id: Option<String> = None;
    let mut expected_model: Option<String> = None;
    let mut finish_counts: BTreeMap<u64, usize> = BTreeMap::new();
    let mut tools_by_idx: BTreeMap<(u64, u64), OpenAiChatToolState> = BTreeMap::new();

    for (frame_idx, frame) in frames.iter().enumerate() {
        let data = frame.data.trim();
        if data.is_empty() {
            continue;
        }

        if saw_done {
            findings.push(ai_finding(
                "AI-01",
                "ai-openai-chat-trailing-after-done",
                format!("openai_chat#frame[{frame_idx}]"),
                format!("Unexpected SSE frame after `data: [DONE]` sentinel: `{data}`"),
                Some("Terminate the SSE stream immediately after emitting `data: [DONE]`."),
            ));
            continue;
        }

        if data == "[DONE]" {
            saw_done = true;
            proved_count += 1;
            continue;
        }

        let chunk = match serde_json::from_str::<Value>(data) {
            Ok(v) => v,
            Err(err) => {
                findings.push(ai_finding(
                    "AI-01",
                    "ai-openai-chat-invalid-json",
                    format!("openai_chat#frame[{frame_idx}]"),
                    format!("Frame {frame_idx} data is not valid JSON: {err}"),
                    Some("Ensure every non-sentinel OpenAI Chat SSE frame contains valid JSON."),
                ));
                continue;
            }
        };

        let Some(obj) = chunk.as_object() else {
            findings.push(ai_finding(
                "AI-01",
                "ai-openai-chat-non-object",
                format!("openai_chat#frame[{frame_idx}]"),
                "OpenAI Chat SSE frame payload must be a JSON object",
                None,
            ));
            continue;
        };

        if obj.contains_key("error") {
            saw_error_frame = true;
            findings.push(ai_finding(
                "AI-01",
                "ai-openai-chat-stream-error",
                format!("openai_chat#frame[{frame_idx}]"),
                format!(
                    "OpenAI Chat stream emitted a mid-stream error object: {}",
                    obj.get("error").unwrap_or(&Value::Null)
                ),
                None,
            ));
            continue;
        }

        match obj.get("object").and_then(Value::as_str) {
            Some("chat.completion.chunk") => proved_count += 1,
            other => findings.push(ai_finding(
                "AI-01",
                "ai-openai-chat-invalid-object",
                format!("openai_chat#frame[{frame_idx}]"),
                format!(
                    "Expected `object: \"chat.completion.chunk\"`, got `{}`",
                    other.unwrap_or("<missing>")
                ),
                Some("Set `object` to `\"chat.completion.chunk\"` on every streamed chunk."),
            )),
        }

        if let Some(id) = obj.get("id").and_then(Value::as_str) {
            if let Some(ref prev_id) = expected_id {
                if prev_id != id {
                    findings.push(ai_finding(
                        "AI-01",
                        "ai-openai-chat-inconsistent-id",
                        format!("openai_chat#frame[{frame_idx}]"),
                        format!("Chunk `id` changed mid-stream from `{prev_id}` to `{id}`"),
                        Some("Keep `id` constant across all chunks of a single completion stream."),
                    ));
                }
            } else {
                expected_id = Some(id.to_string());
                proved_count += 1;
            }
        } else {
            findings.push(ai_finding(
                "AI-01",
                "ai-openai-chat-missing-id",
                format!("openai_chat#frame[{frame_idx}]"),
                "OpenAI Chat chunk is missing string field `id`",
                None,
            ));
        }

        if let Some(model) = obj.get("model").and_then(Value::as_str) {
            if let Some(ref prev_model) = expected_model {
                if prev_model != model {
                    findings.push(ai_finding(
                        "AI-01",
                        "ai-openai-chat-inconsistent-model",
                        format!("openai_chat#frame[{frame_idx}]"),
                        format!(
                            "Chunk `model` changed mid-stream from `{prev_model}` to `{model}`"
                        ),
                        Some("Keep `model` constant across all chunks of a completion stream."),
                    ));
                }
            } else {
                expected_model = Some(model.to_string());
                proved_count += 1;
            }
        } else {
            findings.push(ai_finding(
                "AI-01",
                "ai-openai-chat-missing-model",
                format!("openai_chat#frame[{frame_idx}]"),
                "OpenAI Chat chunk is missing string field `model`",
                None,
            ));
        }

        if let Some(choices) = obj.get("choices").and_then(Value::as_array) {
            for choice in choices {
                let choice_idx = choice.get("index").and_then(Value::as_u64).unwrap_or(0);

                if let Some(delta) = choice.get("delta").and_then(Value::as_object) {
                    if let Some(content) = delta.get("content").and_then(Value::as_str) {
                        reassembled_text.push_str(content);
                    }
                    if let Some(tc_arr) = delta.get("tool_calls").and_then(Value::as_array) {
                        for tc in tc_arr {
                            let Some(tc_idx) = tc.get("index").and_then(Value::as_u64) else {
                                findings.push(ai_finding(
                                    "AI-01",
                                    "ai-openai-chat-tool-missing-index",
                                    format!("openai_chat#frame[{frame_idx}]"),
                                    "Streamed tool_call delta is missing integer `index`",
                                    None,
                                ));
                                continue;
                            };

                            let entry =
                                tools_by_idx.entry((choice_idx, tc_idx)).or_insert_with(|| {
                                    OpenAiChatToolState {
                                        id: None,
                                        name: None,
                                        args: String::new(),
                                        initialized: false,
                                        flagged_uninitialized: false,
                                    }
                                });

                            let tc_id = tc
                                .get("id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty());
                            let func = tc.get("function").and_then(Value::as_object);
                            let tc_name = func
                                .and_then(|f| f.get("name"))
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty());
                            let tc_args = func
                                .and_then(|f| f.get("arguments"))
                                .and_then(Value::as_str);

                            if entry.initialized {
                                if let Some(id) = tc_id
                                    && entry.id.as_deref() != Some(id)
                                {
                                    findings.push(ai_finding(
                                        "AI-01",
                                        "ai-openai-chat-tool-id-changed",
                                        format!("openai_chat#tool[{tc_idx}]"),
                                        format!(
                                            "Tool call index {tc_idx} changed `id` mid-stream"
                                        ),
                                        None,
                                    ));
                                }
                                if let Some(name) = tc_name
                                    && entry.name.as_deref() != Some(name)
                                {
                                    findings.push(ai_finding(
                                        "AI-01",
                                        "ai-openai-chat-tool-name-changed",
                                        format!("openai_chat#tool[{tc_idx}]"),
                                        format!(
                                            "Tool call index {tc_idx} changed `function.name` mid-stream"
                                        ),
                                        None,
                                    ));
                                }
                            } else if let (Some(id), Some(name)) = (tc_id, tc_name) {
                                entry.id = Some(id.to_string());
                                entry.name = Some(name.to_string());
                                entry.initialized = true;
                                proved_count += 1;
                            } else if tc_args.is_some() && !entry.flagged_uninitialized {
                                entry.flagged_uninitialized = true;
                                findings.push(ai_finding(
                                    "AI-01",
                                    "ai-openai-chat-uninitialized-tool-call",
                                    format!("openai_chat#tool[{tc_idx}]"),
                                    format!(
                                        "Tool call index {tc_idx} streamed `arguments` before being initialized with `id` and `function.name`"
                                    ),
                                    Some(
                                        "Emit an initial tool_call delta carrying `id` and `function.name` before argument fragments.",
                                    ),
                                ));
                            }

                            if let Some(frag) = tc_args {
                                entry.args.push_str(frag);
                            }
                        }
                    }
                }

                if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str)
                    && !fr.is_empty()
                {
                    let count = finish_counts.entry(choice_idx).or_insert(0);
                    *count += 1;
                    if *count > 1 {
                        findings.push(ai_finding(
                            "AI-01",
                            "ai-openai-chat-duplicate-finish-reason",
                            format!("openai_chat#choice[{choice_idx}]"),
                            format!(
                                "Choice {choice_idx} emitted multiple terminal `finish_reason` values (duplicate: `{fr}`)"
                            ),
                            Some("Emit a non-null `finish_reason` exactly once per choice."),
                        ));
                    } else {
                        proved_count += 1;
                    }
                }
            }
        }

        if let Some(usage) = obj.get("usage").and_then(Value::as_object)
            && let (Some(prompt), Some(completion), Some(total)) = (
                usage.get("prompt_tokens").and_then(Value::as_u64),
                usage.get("completion_tokens").and_then(Value::as_u64),
                usage.get("total_tokens").and_then(Value::as_u64),
            )
        {
            if prompt.saturating_add(completion) == total {
                proved_count += 1;
            } else {
                findings.push(ai_finding(
                    "AI-01",
                    "ai-openai-chat-usage-mismatch",
                    format!("openai_chat#frame[{frame_idx}]"),
                    format!(
                        "Usage mismatch: `total_tokens` ({total}) != `prompt_tokens` ({prompt}) + `completion_tokens` ({completion})"
                    ),
                    Some("Ensure `total_tokens == prompt_tokens + completion_tokens`."),
                ));
            }
        }
    }

    if !saw_error_frame {
        if !saw_done {
            findings.push(ai_finding(
                "AI-01",
                "ai-openai-chat-missing-done",
                "openai_chat",
                "OpenAI Chat SSE stream ended without literal `data: [DONE]` sentinel",
                Some("Always emit `data: [DONE]\\n\\n` as the final SSE frame."),
            ));
        }
        if finish_counts.is_empty() {
            findings.push(ai_finding(
                "AI-01",
                "ai-openai-chat-missing-finish-reason",
                "openai_chat",
                "OpenAI Chat SSE stream ended without a terminal `finish_reason`",
                Some("Emit a final choice chunk with a non-null `finish_reason` before `[DONE]`."),
            ));
        }
    }

    let mut tool_calls = Vec::with_capacity(tools_by_idx.len());
    for ((choice_idx, tc_idx), state) in tools_by_idx {
        let name = state
            .name
            .unwrap_or_else(|| format!("<uninitialized-{choice_idx}-{tc_idx}>"));
        let raw_arguments = if state.args.trim().is_empty() {
            "{}".to_string()
        } else {
            state.args
        };
        let mut tc = ReassembledToolCall {
            id: state.id,
            name,
            raw_arguments,
            parsed_arguments: None,
        };
        if state.initialized {
            validate_tool_call_json(
                "AI-01",
                "ai-openai-chat-invalid-tool-json",
                "ai-openai-chat-tool-schema-violation",
                &mut tc,
                expected_tool_schemas,
                &mut findings,
                &mut proved_count,
            );
        }
        tool_calls.push(tc);
    }

    AiStreamCheckResult {
        findings,
        proved_count,
        reassembled_text,
        tool_calls,
    }
}

// ============================================================================
// 2. OpenAI Responses API DFA (`AI-02`)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResponsesLifecycle {
    Start,
    Created,
    Queued,
    InProgress,
    Terminal,
}

struct ResponsesOutputItem {
    item_type: String,
    call_id: Option<String>,
    name: Option<String>,
    closed: bool,
    func_arg_deltas: String,
    text_deltas_by_content: BTreeMap<u64, String>,
}

fn check_openai_responses(
    frames: &[SseMessage],
    expected_tool_schemas: &FxHashMap<String, Value>,
) -> AiStreamCheckResult {
    let mut findings = Vec::new();
    let mut proved_count = 0usize;
    let mut reassembled_text = String::new();
    let mut tool_calls = Vec::new();

    if frames.is_empty() {
        findings.push(ai_finding(
            "AI-02",
            "ai-openai-responses-empty-stream",
            "openai_responses",
            "OpenAI Responses SSE stream contained zero frames",
            Some("Emit `response.created` through `response.completed` events."),
        ));
        return AiStreamCheckResult {
            findings,
            proved_count,
            reassembled_text,
            tool_calls,
        };
    }

    let mut expected_seq = 0u64;
    let mut lifecycle = ResponsesLifecycle::Start;
    let mut terminal_count = 0usize;
    let mut terminal_was_completed = false;
    let mut next_output_index = 0u64;
    let mut items: BTreeMap<u64, ResponsesOutputItem> = BTreeMap::new();

    for (frame_idx, frame) in frames.iter().enumerate() {
        let data = frame.data.trim();
        if data.is_empty() {
            continue;
        }

        let payload = match serde_json::from_str::<Value>(data) {
            Ok(v) => v,
            Err(err) => {
                findings.push(ai_finding(
                    "AI-02",
                    "ai-openai-responses-invalid-json",
                    format!("openai_responses#frame[{frame_idx}]"),
                    format!("Frame {frame_idx} data is not valid JSON: {err}"),
                    None,
                ));
                continue;
            }
        };

        let Some(obj) = payload.as_object() else {
            findings.push(ai_finding(
                "AI-02",
                "ai-openai-responses-non-object",
                format!("openai_responses#frame[{frame_idx}]"),
                "OpenAI Responses SSE frame payload must be a JSON object",
                None,
            ));
            continue;
        };

        let Some(event_type) = obj.get("type").and_then(Value::as_str) else {
            findings.push(ai_finding(
                "AI-02",
                "ai-openai-responses-missing-type",
                format!("openai_responses#frame[{frame_idx}]"),
                "OpenAI Responses SSE frame is missing string field `type`",
                None,
            ));
            continue;
        };

        // SSE `event:` must match JSON `type`
        match frame.event.as_deref() {
            Some(sse_event) if sse_event == event_type => proved_count += 1,
            Some(sse_event) => findings.push(ai_finding(
                "AI-02",
                "ai-openai-responses-event-type-mismatch",
                format!("openai_responses#frame[{frame_idx}]"),
                format!("SSE `event: {sse_event}` does not match JSON `type: {event_type}`"),
                Some("Ensure the SSE `event:` header matches the JSON payload `type`."),
            )),
            None => findings.push(ai_finding(
                "AI-02",
                "ai-openai-responses-missing-event-header",
                format!("openai_responses#frame[{frame_idx}]"),
                format!("Missing SSE `event: {event_type}` header on frame {frame_idx}"),
                Some("Emit `event: <type>` alongside every OpenAI Responses JSON frame."),
            )),
        }

        // Strict gap-free monotonic sequence_number (0, 1, 2, ...)
        match obj.get("sequence_number").and_then(Value::as_u64) {
            Some(seq) if seq == expected_seq => {
                expected_seq += 1;
                proved_count += 1;
            }
            Some(seq) => {
                findings.push(ai_finding(
                    "AI-02",
                    "ai-openai-responses-sequence-gap",
                    format!("openai_responses#frame[{frame_idx}]"),
                    format!(
                        "Expected `sequence_number` {expected_seq}, got {seq} on event `{event_type}`"
                    ),
                    Some("Increment `sequence_number` strictly by 1 starting from 0 with no gaps."),
                ));
                expected_seq = seq.saturating_add(1);
            }
            None => {
                findings.push(ai_finding(
                    "AI-02",
                    "ai-openai-responses-missing-sequence",
                    format!("openai_responses#frame[{frame_idx}]"),
                    format!("Missing integer `sequence_number` on event `{event_type}`"),
                    None,
                ));
                expected_seq += 1;
            }
        }

        // Lifecycle transitions
        if lifecycle == ResponsesLifecycle::Terminal {
            findings.push(ai_finding(
                "AI-02",
                "ai-openai-responses-trailing-after-terminal",
                format!("openai_responses#frame[{frame_idx}]"),
                format!("Unexpected event `{event_type}` emitted after terminal response event"),
                Some("Close the SSE stream immediately after the terminal response event."),
            ));
            continue;
        }

        match event_type {
            "response.created" => {
                if lifecycle == ResponsesLifecycle::Start {
                    lifecycle = ResponsesLifecycle::Created;
                    proved_count += 1;
                } else {
                    findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-invalid-start",
                        format!("openai_responses#frame[{frame_idx}]"),
                        "`response.created` must be the very first event in the stream",
                        None,
                    ));
                }
            }
            "response.queued" => {
                if matches!(
                    lifecycle,
                    ResponsesLifecycle::Created | ResponsesLifecycle::Queued
                ) {
                    lifecycle = ResponsesLifecycle::Queued;
                    proved_count += 1;
                } else {
                    findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-invalid-queued",
                        format!("openai_responses#frame[{frame_idx}]"),
                        "`response.queued` is only valid after `response.created` and before `response.in_progress`",
                        None,
                    ));
                }
            }
            "response.in_progress" => {
                if matches!(
                    lifecycle,
                    ResponsesLifecycle::Created | ResponsesLifecycle::Queued
                ) {
                    lifecycle = ResponsesLifecycle::InProgress;
                    proved_count += 1;
                } else {
                    findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-invalid-in-progress",
                        format!("openai_responses#frame[{frame_idx}]"),
                        "`response.in_progress` must follow `response.created` (or `response.queued`)",
                        None,
                    ));
                }
            }
            "response.completed" | "response.failed" | "response.incomplete" => {
                if lifecycle == ResponsesLifecycle::Start {
                    findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-invalid-start",
                        format!("openai_responses#frame[{frame_idx}]"),
                        format!(
                            "Terminal event `{event_type}` arrived before `response.created`"
                        ),
                        None,
                    ));
                }
                terminal_count += 1;
                terminal_was_completed = event_type == "response.completed";
                lifecycle = ResponsesLifecycle::Terminal;
                proved_count += 1;
            }
            _ => {
                if lifecycle == ResponsesLifecycle::Start {
                    findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-invalid-start",
                        format!("openai_responses#frame[{frame_idx}]"),
                        format!(
                            "First event must be `response.created`, got `{event_type}`"
                        ),
                        None,
                    ));
                    lifecycle = ResponsesLifecycle::InProgress;
                } else if matches!(
                    lifecycle,
                    ResponsesLifecycle::Created | ResponsesLifecycle::Queued
                ) {
                    findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-missing-in-progress",
                        format!("openai_responses#frame[{frame_idx}]"),
                        format!(
                            "Expected `response.in_progress` after `response.created`/`response.queued`, got `{event_type}`"
                        ),
                        None,
                    ));
                    lifecycle = ResponsesLifecycle::InProgress;
                }
            }
        }

        // Output item & delta tracking
        match event_type {
            "response.output_item.added" => {
                let Some(out_idx) = obj.get("output_index").and_then(Value::as_u64) else {
                    findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-missing-output-index",
                        format!("openai_responses#frame[{frame_idx}]"),
                        "`response.output_item.added` is missing integer `output_index`",
                        None,
                    ));
                    continue;
                };
                if out_idx != next_output_index {
                    findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-noncontiguous-output-index",
                        format!("openai_responses#output[{out_idx}]"),
                        format!(
                            "Expected contiguous `output_index` {next_output_index}, got {out_idx}"
                        ),
                        Some("Assign contiguous 0-based `output_index` values."),
                    ));
                }
                next_output_index = next_output_index.max(out_idx.saturating_add(1));

                let item_obj = obj.get("item").and_then(Value::as_object);
                let item_type = item_obj
                    .and_then(|i| i.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                let call_id = item_obj
                    .and_then(|i| i.get("call_id").or_else(|| i.get("id")))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let name = item_obj
                    .and_then(|i| i.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_string);

                match items.entry(out_idx) {
                    BTreeEntry::Occupied(_) => {
                        findings.push(ai_finding(
                            "AI-02",
                            "ai-openai-responses-duplicate-output-item",
                            format!("openai_responses#output[{out_idx}]"),
                            format!(
                                "Duplicate `response.output_item.added` for output_index {out_idx}"
                            ),
                            None,
                        ));
                    }
                    BTreeEntry::Vacant(slot) => {
                        slot.insert(ResponsesOutputItem {
                            item_type,
                            call_id,
                            name,
                            closed: false,
                            func_arg_deltas: String::new(),
                            text_deltas_by_content: BTreeMap::new(),
                        });
                        proved_count += 1;
                    }
                }
            }
            "response.output_item.done" => {
                let Some(out_idx) = obj.get("output_index").and_then(Value::as_u64) else {
                    findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-missing-output-index",
                        format!("openai_responses#frame[{frame_idx}]"),
                        "`response.output_item.done` is missing integer `output_index`",
                        None,
                    ));
                    continue;
                };
                match items.get_mut(&out_idx) {
                    Some(item) if !item.closed => {
                        item.closed = true;
                        proved_count += 1;
                    }
                    Some(_) => findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-double-close-item",
                        format!("openai_responses#output[{out_idx}]"),
                        format!("`response.output_item.done` emitted twice for output_index {out_idx}"),
                        None,
                    )),
                    None => findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-unopened-output-item",
                        format!("openai_responses#output[{out_idx}]"),
                        format!(
                            "`response.output_item.done` referenced unopened output_index {out_idx}"
                        ),
                        None,
                    )),
                }
            }
            "response.output_text.delta" => {
                let out_idx = obj.get("output_index").and_then(Value::as_u64).unwrap_or(0);
                let content_idx = obj.get("content_index").and_then(Value::as_u64).unwrap_or(0);
                let delta = obj.get("delta").and_then(Value::as_str).unwrap_or("");
                reassembled_text.push_str(delta);
                if let Some(item) = items.get_mut(&out_idx) {
                    if item.closed {
                        findings.push(ai_finding(
                            "AI-02",
                            "ai-openai-responses-delta-after-close",
                            format!("openai_responses#output[{out_idx}]"),
                            format!(
                                "`response.output_text.delta` received after `output_item.done` on index {out_idx}"
                            ),
                            None,
                        ));
                    }
                    item.text_deltas_by_content
                        .entry(content_idx)
                        .or_default()
                        .push_str(delta);
                } else {
                    findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-delta-without-item",
                        format!("openai_responses#output[{out_idx}]"),
                        format!(
                            "`response.output_text.delta` referenced unopened output_index {out_idx}"
                        ),
                        None,
                    ));
                }
            }
            "response.output_text.done" => {
                let out_idx = obj.get("output_index").and_then(Value::as_u64).unwrap_or(0);
                let content_idx = obj.get("content_index").and_then(Value::as_u64).unwrap_or(0);
                let done_text = obj.get("text").and_then(Value::as_str).unwrap_or("");
                if let Some(item) = items.get(&out_idx) {
                    let streamed = item
                        .text_deltas_by_content
                        .get(&content_idx)
                        .map_or("", String::as_str);
                    if streamed == done_text {
                        proved_count += 1;
                    } else {
                        findings.push(ai_finding(
                            "AI-02",
                            "ai-openai-responses-text-mismatch",
                            format!("openai_responses#output[{out_idx}].content[{content_idx}]"),
                            format!(
                                "`response.output_text.done.text` (`{done_text}`) != concatenation of `output_text.delta` (`{streamed}`)"
                            ),
                            Some(
                                "Ensure `response.output_text.done.text` equals the exact concatenation of streamed text deltas.",
                            ),
                        ));
                    }
                } else {
                    findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-done-without-item",
                        format!("openai_responses#output[{out_idx}]"),
                        format!(
                            "`response.output_text.done` referenced unopened output_index {out_idx}"
                        ),
                        None,
                    ));
                }
            }
            "response.function_call_arguments.delta" => {
                let out_idx = obj.get("output_index").and_then(Value::as_u64).unwrap_or(0);
                let delta = obj.get("delta").and_then(Value::as_str).unwrap_or("");
                if let Some(item) = items.get_mut(&out_idx) {
                    if item.closed {
                        findings.push(ai_finding(
                            "AI-02",
                            "ai-openai-responses-delta-after-close",
                            format!("openai_responses#output[{out_idx}]"),
                            format!(
                                "`response.function_call_arguments.delta` received after `output_item.done` on index {out_idx}"
                            ),
                            None,
                        ));
                    }
                    item.func_arg_deltas.push_str(delta);
                } else {
                    findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-delta-without-item",
                        format!("openai_responses#output[{out_idx}]"),
                        format!(
                            "`response.function_call_arguments.delta` referenced unopened output_index {out_idx}"
                        ),
                        None,
                    ));
                }
            }
            "response.function_call_arguments.done" => {
                let out_idx = obj.get("output_index").and_then(Value::as_u64).unwrap_or(0);
                let done_args = obj.get("arguments").and_then(Value::as_str).unwrap_or("");
                if let Some(item) = items.get(&out_idx) {
                    if item.func_arg_deltas == done_args {
                        proved_count += 1;
                    } else {
                        findings.push(ai_finding(
                            "AI-02",
                            "ai-openai-responses-args-mismatch",
                            format!("openai_responses#output[{out_idx}]"),
                            format!(
                                "`response.function_call_arguments.done.arguments` (`{done_args}`) != concatenation of deltas (`{}`)",
                                item.func_arg_deltas
                            ),
                            Some(
                                "Ensure `function_call_arguments.done.arguments` equals the exact concatenation of argument deltas.",
                            ),
                        ));
                    }
                    let mut tc = ReassembledToolCall {
                        id: item.call_id.clone(),
                        name: item
                            .name
                            .clone()
                            .unwrap_or_else(|| format!("function_call_{out_idx}")),
                        raw_arguments: done_args.to_string(),
                        parsed_arguments: None,
                    };
                    validate_tool_call_json(
                        "AI-02",
                        "ai-openai-responses-invalid-tool-json",
                        "ai-openai-responses-tool-schema-violation",
                        &mut tc,
                        expected_tool_schemas,
                        &mut findings,
                        &mut proved_count,
                    );
                    tool_calls.push(tc);
                } else {
                    findings.push(ai_finding(
                        "AI-02",
                        "ai-openai-responses-done-without-item",
                        format!("openai_responses#output[{out_idx}]"),
                        format!(
                            "`response.function_call_arguments.done` referenced unopened output_index {out_idx}"
                        ),
                        None,
                    ));
                }
            }
            _ => {}
        }
    }

    if terminal_count == 0 {
        findings.push(ai_finding(
            "AI-02",
            "ai-openai-responses-missing-terminal",
            "openai_responses",
            "OpenAI Responses SSE stream ended without a terminal event (`response.completed`, `response.failed`, or `response.incomplete`)",
            Some("Always emit exactly one terminal event at the end of the stream."),
        ));
    }

    if terminal_was_completed {
        for (idx, item) in &items {
            if !item.closed {
                findings.push(ai_finding(
                    "AI-02",
                    "ai-openai-responses-unclosed-output-item",
                    format!("openai_responses#output[{idx}]"),
                    format!(
                        "Output item {idx} (type `{}`) was added but never closed with `response.output_item.done`",
                        item.item_type
                    ),
                    Some("Pair every `response.output_item.added` with `response.output_item.done`."),
                ));
            }
        }
    }

    AiStreamCheckResult {
        findings,
        proved_count,
        reassembled_text,
        tool_calls,
    }
}

// ============================================================================
// 3. Anthropic Messages API DFA (`AI-03`)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnthropicPhase {
    Start,
    Open,
    AfterMessageDelta,
    Stopped,
    Error,
}

struct AnthropicBlock {
    block_type: String,
    tool_id: Option<String>,
    tool_name: Option<String>,
    partial_json: String,
    closed: bool,
}

fn check_anthropic(
    frames: &[SseMessage],
    expected_tool_schemas: &FxHashMap<String, Value>,
) -> AiStreamCheckResult {
    let mut findings = Vec::new();
    let mut proved_count = 0usize;
    let mut reassembled_text = String::new();
    let mut tool_calls = Vec::new();

    if frames.is_empty() {
        findings.push(ai_finding(
            "AI-03",
            "ai-anthropic-empty-stream",
            "anthropic",
            "Anthropic Messages SSE stream contained zero frames",
            Some("Emit `message_start` .. `message_stop` SSE frames."),
        ));
        return AiStreamCheckResult {
            findings,
            proved_count,
            reassembled_text,
            tool_calls,
        };
    }

    let mut phase = AnthropicPhase::Start;
    let mut next_block_index = 0u64;
    let mut blocks: BTreeMap<u64, AnthropicBlock> = BTreeMap::new();

    for (frame_idx, frame) in frames.iter().enumerate() {
        let data = frame.data.trim();
        if data.is_empty() {
            continue;
        }

        let payload = match serde_json::from_str::<Value>(data) {
            Ok(v) => v,
            Err(err) => {
                findings.push(ai_finding(
                    "AI-03",
                    "ai-anthropic-invalid-json",
                    format!("anthropic#frame[{frame_idx}]"),
                    format!("Frame {frame_idx} data is not valid JSON: {err}"),
                    None,
                ));
                continue;
            }
        };

        let Some(obj) = payload.as_object() else {
            findings.push(ai_finding(
                "AI-03",
                "ai-anthropic-non-object",
                format!("anthropic#frame[{frame_idx}]"),
                "Anthropic SSE frame payload must be a JSON object",
                None,
            ));
            continue;
        };

        let Some(event_type) = obj.get("type").and_then(Value::as_str) else {
            findings.push(ai_finding(
                "AI-03",
                "ai-anthropic-missing-type",
                format!("anthropic#frame[{frame_idx}]"),
                "Anthropic SSE frame is missing string field `type`",
                None,
            ));
            continue;
        };

        // SSE `event:` must match JSON `type`
        match frame.event.as_deref() {
            Some(sse_ev) if sse_ev == event_type => proved_count += 1,
            Some(sse_ev) => findings.push(ai_finding(
                "AI-03",
                "ai-anthropic-event-type-mismatch",
                format!("anthropic#frame[{frame_idx}]"),
                format!("SSE `event: {sse_ev}` does not match JSON `type: {event_type}`"),
                Some("Ensure every Anthropic SSE `event:` matches the JSON payload `type`."),
            )),
            None => findings.push(ai_finding(
                "AI-03",
                "ai-anthropic-missing-event-header",
                format!("anthropic#frame[{frame_idx}]"),
                format!("Missing SSE `event: {event_type}` header on frame {frame_idx}"),
                None,
            )),
        }

        if matches!(phase, AnthropicPhase::Stopped | AnthropicPhase::Error) {
            findings.push(ai_finding(
                "AI-03",
                "ai-anthropic-trailing-after-stop",
                format!("anthropic#frame[{frame_idx}]"),
                format!("Unexpected event `{event_type}` after terminal Anthropic event"),
                Some("Close the stream immediately after `message_stop` or `error`."),
            ));
            continue;
        }

        match event_type {
            "ping" => {
                proved_count += 1;
            }
            "error" => {
                phase = AnthropicPhase::Error;
                proved_count += 1;
            }
            "message_start" => {
                if phase == AnthropicPhase::Start {
                    phase = AnthropicPhase::Open;
                    proved_count += 1;
                } else {
                    findings.push(ai_finding(
                        "AI-03",
                        "ai-anthropic-invalid-start",
                        format!("anthropic#frame[{frame_idx}]"),
                        "`message_start` must only appear once at the beginning of the stream",
                        None,
                    ));
                }
            }
            "content_block_start" => {
                if phase != AnthropicPhase::Open {
                    findings.push(ai_finding(
                        "AI-03",
                        "ai-anthropic-out-of-order-block-start",
                        format!("anthropic#frame[{frame_idx}]"),
                        "`content_block_start` is only valid after `message_start` and before `message_delta`",
                        None,
                    ));
                }
                let Some(idx) = obj.get("index").and_then(Value::as_u64) else {
                    findings.push(ai_finding(
                        "AI-03",
                        "ai-anthropic-missing-block-index",
                        format!("anthropic#frame[{frame_idx}]"),
                        "`content_block_start` is missing integer `index`",
                        None,
                    ));
                    continue;
                };
                if idx != next_block_index {
                    findings.push(ai_finding(
                        "AI-03",
                        "ai-anthropic-noncontiguous-block-index",
                        format!("anthropic#block[{idx}]"),
                        format!(
                            "Expected contiguous content block index {next_block_index}, got {idx}"
                        ),
                        Some("Use contiguous 0-based `index` values for content blocks."),
                    ));
                }
                next_block_index = next_block_index.max(idx.saturating_add(1));

                let cb = obj.get("content_block").and_then(Value::as_object);
                let block_type = cb
                    .and_then(|c| c.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                let tool_id = cb
                    .and_then(|c| c.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let tool_name = cb
                    .and_then(|c| c.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_string);

                match blocks.entry(idx) {
                    BTreeEntry::Occupied(_) => {
                        findings.push(ai_finding(
                            "AI-03",
                            "ai-anthropic-duplicate-block-start",
                            format!("anthropic#block[{idx}]"),
                            format!("Duplicate `content_block_start` for index {idx}"),
                            None,
                        ));
                    }
                    BTreeEntry::Vacant(slot) => {
                        slot.insert(AnthropicBlock {
                            block_type,
                            tool_id,
                            tool_name,
                            partial_json: String::new(),
                            closed: false,
                        });
                        proved_count += 1;
                    }
                }
            }
            "content_block_delta" => {
                let Some(idx) = obj.get("index").and_then(Value::as_u64) else {
                    findings.push(ai_finding(
                        "AI-03",
                        "ai-anthropic-missing-block-index",
                        format!("anthropic#frame[{frame_idx}]"),
                        "`content_block_delta` is missing integer `index`",
                        None,
                    ));
                    continue;
                };
                let delta = obj.get("delta").and_then(Value::as_object);
                let delta_type = delta
                    .and_then(|d| d.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("");

                match blocks.get_mut(&idx) {
                    Some(block) if !block.closed => {
                        let compatible = match block.block_type.as_str() {
                            "text" => {
                                delta_type == "text_delta" || delta_type == "citations_delta"
                            }
                            "thinking" => {
                                delta_type == "thinking_delta" || delta_type == "signature_delta"
                            }
                            "tool_use" => delta_type == "input_json_delta",
                            _ => true,
                        };
                        if compatible {
                            proved_count += 1;
                        } else {
                            findings.push(ai_finding(
                                "AI-03",
                                "ai-anthropic-incompatible-delta",
                                format!("anthropic#block[{idx}]"),
                                format!(
                                    "Delta type `{delta_type}` is incompatible with content block `{}`",
                                    block.block_type
                                ),
                                Some(
                                    "Match delta types to block types (`text_delta` in `text`, `thinking_delta`/`signature_delta` in `thinking`, `input_json_delta` in `tool_use`).",
                                ),
                            ));
                        }

                        if delta_type == "text_delta"
                            && let Some(t) = delta.and_then(|d| d.get("text")).and_then(Value::as_str)
                        {
                            reassembled_text.push_str(t);
                        } else if delta_type == "input_json_delta"
                            && let Some(pj) = delta
                                .and_then(|d| d.get("partial_json"))
                                .and_then(Value::as_str)
                        {
                            block.partial_json.push_str(pj);
                        }
                    }
                    Some(_) => findings.push(ai_finding(
                        "AI-03",
                        "ai-anthropic-delta-after-stop",
                        format!("anthropic#block[{idx}]"),
                        format!("`content_block_delta` emitted after `content_block_stop` on index {idx}"),
                        None,
                    )),
                    None => findings.push(ai_finding(
                        "AI-03",
                        "ai-anthropic-delta-without-start",
                        format!("anthropic#block[{idx}]"),
                        format!("`content_block_delta` referenced unopened block index {idx}"),
                        None,
                    )),
                }
            }
            "content_block_stop" => {
                let Some(idx) = obj.get("index").and_then(Value::as_u64) else {
                    findings.push(ai_finding(
                        "AI-03",
                        "ai-anthropic-missing-block-index",
                        format!("anthropic#frame[{frame_idx}]"),
                        "`content_block_stop` is missing integer `index`",
                        None,
                    ));
                    continue;
                };
                match blocks.get_mut(&idx) {
                    Some(block) if !block.closed => {
                        block.closed = true;
                        proved_count += 1;
                        if block.block_type == "tool_use" {
                            let raw_args = if block.partial_json.trim().is_empty() {
                                "{}".to_string()
                            } else {
                                block.partial_json.clone()
                            };
                            let mut tc = ReassembledToolCall {
                                id: block.tool_id.clone(),
                                name: block
                                    .tool_name
                                    .clone()
                                    .unwrap_or_else(|| format!("tool_use_{idx}")),
                                raw_arguments: raw_args,
                                parsed_arguments: None,
                            };
                            validate_tool_call_json(
                                "AI-03",
                                "ai-anthropic-invalid-tool-json",
                                "ai-anthropic-tool-schema-violation",
                                &mut tc,
                                expected_tool_schemas,
                                &mut findings,
                                &mut proved_count,
                            );
                            tool_calls.push(tc);
                        }
                    }
                    Some(_) => findings.push(ai_finding(
                        "AI-03",
                        "ai-anthropic-double-block-stop",
                        format!("anthropic#block[{idx}]"),
                        format!("Duplicate `content_block_stop` for block index {idx}"),
                        None,
                    )),
                    None => findings.push(ai_finding(
                        "AI-03",
                        "ai-anthropic-stop-without-start",
                        format!("anthropic#block[{idx}]"),
                        format!("`content_block_stop` referenced unopened block index {idx}"),
                        None,
                    )),
                }
            }
            "message_delta" => {
                if phase != AnthropicPhase::Open {
                    findings.push(ai_finding(
                        "AI-03",
                        "ai-anthropic-out-of-order-message-delta",
                        format!("anthropic#frame[{frame_idx}]"),
                        "`message_delta` must occur after `message_start` and before `message_stop`",
                        None,
                    ));
                }
                for (idx, block) in &blocks {
                    if !block.closed {
                        findings.push(ai_finding(
                            "AI-03",
                            "ai-anthropic-unclosed-block",
                            format!("anthropic#block[{idx}]"),
                            format!(
                                "Content block {idx} (`{}`) was still open when `message_delta` arrived",
                                block.block_type
                            ),
                            Some("Emit `content_block_stop` for every open block before `message_delta`."),
                        ));
                    }
                }
                let stop_reason = obj
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str);
                if stop_reason.is_some_and(|s| !s.is_empty()) {
                    proved_count += 1;
                } else {
                    findings.push(ai_finding(
                        "AI-03",
                        "ai-anthropic-missing-stop-reason",
                        format!("anthropic#frame[{frame_idx}]"),
                        "`message_delta` is missing non-empty `delta.stop_reason`",
                        Some("Include `delta.stop_reason` (e.g. `end_turn`, `tool_use`) in `message_delta`."),
                    ));
                }
                phase = AnthropicPhase::AfterMessageDelta;
            }
            "message_stop" => {
                if phase != AnthropicPhase::AfterMessageDelta {
                    findings.push(ai_finding(
                        "AI-03",
                        "ai-anthropic-out-of-order-message-stop",
                        format!("anthropic#frame[{frame_idx}]"),
                        "`message_stop` must follow `message_delta`",
                        Some("Emit `message_delta` before `message_stop`."),
                    ));
                }
                phase = AnthropicPhase::Stopped;
                proved_count += 1;
            }
            other => {
                findings.push(ai_finding(
                    "AI-03",
                    "ai-anthropic-unknown-event",
                    format!("anthropic#frame[{frame_idx}]"),
                    format!("Unrecognized Anthropic SSE event type `{other}`"),
                    None,
                ));
            }
        }
    }

    if !matches!(phase, AnthropicPhase::Stopped | AnthropicPhase::Error) {
        findings.push(ai_finding(
            "AI-03",
            "ai-anthropic-missing-stop",
            "anthropic",
            "Anthropic SSE stream ended without `message_stop` (or terminal `error`)",
            Some("Always terminate the stream with `message_delta` followed by `message_stop`."),
        ));
    }

    if phase != AnthropicPhase::Error {
        for (idx, block) in &blocks {
            if !block.closed {
                let already_reported = findings.iter().any(|f| {
                    f.rule == "ai-anthropic-unclosed-block"
                        && f.subject == format!("anthropic#block[{idx}]")
                });
                if !already_reported {
                    findings.push(ai_finding(
                        "AI-03",
                        "ai-anthropic-unclosed-block",
                        format!("anthropic#block[{idx}]"),
                        format!(
                            "Content block {idx} (`{}`) was opened with `content_block_start` but never closed with `content_block_stop`",
                            block.block_type
                        ),
                        Some("Pair every `content_block_start` with a matching `content_block_stop`."),
                    ));
                }
            }
        }
    }

    AiStreamCheckResult {
        findings,
        proved_count,
        reassembled_text,
        tool_calls,
    }
}

// ============================================================================
// 4. Google Gemini DFA (`AI-04`)
// ============================================================================

fn check_gemini(
    frames: &[SseMessage],
    expected_tool_schemas: &FxHashMap<String, Value>,
) -> AiStreamCheckResult {
    let mut findings = Vec::new();
    let mut proved_count = 0usize;
    let mut reassembled_text = String::new();
    let mut tool_calls = Vec::new();

    if frames.is_empty() {
        findings.push(ai_finding(
            "AI-04",
            "ai-gemini-empty-stream",
            "gemini",
            "Gemini SSE stream contained zero frames",
            Some("Emit at least one candidate JSON frame with a terminal `finishReason`."),
        ));
        return AiStreamCheckResult {
            findings,
            proved_count,
            reassembled_text,
            tool_calls,
        };
    }

    let mut saw_finish_reason = false;
    let mut saw_prompt_block = false;
    let mut saw_error_frame = false;

    for (frame_idx, frame) in frames.iter().enumerate() {
        let data = frame.data.trim();
        if data.is_empty() {
            continue;
        }

        let payload = match serde_json::from_str::<Value>(data) {
            Ok(v) => v,
            Err(err) => {
                findings.push(ai_finding(
                    "AI-04",
                    "ai-gemini-invalid-json",
                    format!("gemini#frame[{frame_idx}]"),
                    format!("Frame {frame_idx} data is not valid JSON: {err}"),
                    None,
                ));
                continue;
            }
        };

        let Some(obj) = payload.as_object() else {
            findings.push(ai_finding(
                "AI-04",
                "ai-gemini-non-object",
                format!("gemini#frame[{frame_idx}]"),
                "Gemini SSE frame payload must be a JSON object",
                None,
            ));
            continue;
        };

        if obj.contains_key("error") {
            saw_error_frame = true;
            findings.push(ai_finding(
                "AI-04",
                "ai-gemini-stream-error",
                format!("gemini#frame[{frame_idx}]"),
                format!(
                    "Gemini SSE stream emitted a mid-stream error object: {}",
                    obj.get("error").unwrap_or(&Value::Null)
                ),
                None,
            ));
            continue;
        }

        let has_prompt_block = obj
            .get("promptFeedback")
            .and_then(|pf| pf.get("blockReason"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        if has_prompt_block {
            saw_prompt_block = true;
            proved_count += 1;
        }

        let has_usage = obj.get("usageMetadata").is_some_and(Value::is_object);

        match obj.get("candidates").and_then(Value::as_array) {
            Some(candidates) if !candidates.is_empty() => {
                proved_count += 1;
                for candidate in candidates {
                    if let Some(parts) = candidate
                        .get("content")
                        .and_then(|c| c.get("parts"))
                        .and_then(Value::as_array)
                    {
                        for part in parts {
                            let is_thought = part
                                .get("thought")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            if !is_thought
                                && let Some(text) = part.get("text").and_then(Value::as_str)
                            {
                                reassembled_text.push_str(text);
                            }

                            if let Some(fc) = part.get("functionCall").and_then(Value::as_object) {
                                let name = fc
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                if name.is_empty() {
                                    findings.push(ai_finding(
                                        "AI-04",
                                        "ai-gemini-function-call-missing-name",
                                        format!("gemini#frame[{frame_idx}]"),
                                        "Gemini `functionCall` is missing non-empty `name`",
                                        None,
                                    ));
                                    continue;
                                }
                                let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                                let mut tc = ReassembledToolCall {
                                    id: fc
                                        .get("id")
                                        .and_then(Value::as_str)
                                        .map(str::to_string),
                                    name: name.clone(),
                                    raw_arguments: args.to_string(),
                                    parsed_arguments: Some(args.clone()),
                                };
                                if let Some(schema) = expected_tool_schemas.get(&name) {
                                    let violations = validate_value_against_json_schema(
                                        schema,
                                        &args,
                                        ValidationDirection::Request,
                                    );
                                    if violations.is_empty() {
                                        proved_count += 1;
                                    } else {
                                        let summary = violations
                                            .iter()
                                            .map(|v| {
                                                format!(
                                                    "{} [{}]: {}",
                                                    v.pointer, v.keyword, v.message
                                                )
                                            })
                                            .collect::<Vec<_>>()
                                            .join("; ");
                                        findings.push(ai_finding(
                                            "AI-04",
                                            "ai-gemini-tool-schema-violation",
                                            format!("tool:{name}"),
                                            format!(
                                                "Gemini `functionCall.args` for `{name}` violated expected JSON Schema: {summary}"
                                            ),
                                            Some(
                                                "Ensure emitted `functionCall.args` satisfies the declared tool schema.",
                                            ),
                                        ));
                                    }
                                } else {
                                    proved_count += 1;
                                }
                                // Keep parsed args already attached.
                                tc.parsed_arguments = Some(args);
                                tool_calls.push(tc);
                            }
                        }
                    }

                    if let Some(fr) = candidate.get("finishReason").and_then(Value::as_str)
                        && !fr.is_empty()
                    {
                        saw_finish_reason = true;
                        proved_count += 1;
                    }
                }
            }
            _ if has_prompt_block || has_usage => {
                // Valid safety-blocked response (`promptFeedback.blockReason`) or trailing
                // usage-only chunk (`usageMetadata` without `candidates`).
            }
            _ => {
                findings.push(ai_finding(
                    "AI-04",
                    "ai-gemini-missing-candidates",
                    format!("gemini#frame[{frame_idx}]"),
                    "Gemini SSE chunk is missing non-empty `candidates` array",
                    Some("Every non-error Gemini SSE chunk must include a `candidates` array (or `promptFeedback.blockReason` / `usageMetadata`)."),
                ));
            }
        }

        if let Some(usage) = obj.get("usageMetadata").and_then(Value::as_object)
            && let (Some(prompt), Some(candidates_tok), Some(total)) = (
                usage.get("promptTokenCount").and_then(Value::as_u64),
                usage.get("candidatesTokenCount").and_then(Value::as_u64),
                usage.get("totalTokenCount").and_then(Value::as_u64),
            )
        {
            if total >= prompt.saturating_add(candidates_tok) {
                proved_count += 1;
            } else {
                findings.push(ai_finding(
                    "AI-04",
                    "ai-gemini-usage-mismatch",
                    format!("gemini#frame[{frame_idx}]"),
                    format!(
                        "`usageMetadata.totalTokenCount` ({total}) < `promptTokenCount` ({prompt}) + `candidatesTokenCount` ({candidates_tok})"
                    ),
                    Some(
                        "Ensure `totalTokenCount >= promptTokenCount + candidatesTokenCount`.",
                    ),
                ));
            }
        }
    }

    if !saw_error_frame && !saw_finish_reason && !saw_prompt_block {
        findings.push(ai_finding(
            "AI-04",
            "ai-gemini-missing-finish-reason",
            "gemini",
            "Gemini SSE stream ended without a terminal `finishReason`",
            Some("Include `finishReason` (e.g. `\"STOP\"`) on the terminal candidate chunk."),
        ));
    }

    AiStreamCheckResult {
        findings,
        proved_count,
        reassembled_text,
        tool_calls,
    }
}
