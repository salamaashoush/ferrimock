//! Normalized AI/LLM request inspection across OpenAI Chat, OpenAI Responses,
//! Anthropic Messages, and Google Gemini payloads.
//!
//! Used by both [`crate::types::AiMatcher`] (for routing multi-turn agent loops)
//! and [`crate::ai::build_ai_handler`] (for auto-protocol inference and injecting
//! `vars.ai` into Tera template contexts).

use rustc_hash::FxHashMap;
use serde_json::{Value, json};

use crate::config::ai::AiProtocol;

/// One normalized tool/function execution result carried inside a multi-turn
/// LLM request (`role: "tool"`, `function_call_output`, `tool_result`, or
/// Gemini `functionResponse`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiToolResultInfo {
    /// Tool/function name (resolved directly or back-referenced via `call_id`).
    pub name: Option<String>,
    /// Correlation call identifier (`tool_call_id`, `call_id`, `tool_use_id`).
    pub call_id: Option<String>,
    /// Textual representation of the tool output payload.
    pub content: String,
}

impl AiToolResultInfo {
    /// Convert to a JSON value suitable for template context (`vars.ai.tool_results`).
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "call_id": self.call_id,
            "content": self.content,
        })
    }
}

/// Provider-agnostic summary extracted from an incoming AI/LLM HTTP request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AiRequestInfo {
    /// Wire protocol inferred from URL path and/or JSON body shape.
    pub inferred_protocol: Option<AiProtocol>,
    /// Requested model name (from JSON `model` field or Gemini `/models/<m>:...` path).
    pub model: Option<String>,
    /// Latest user text prompt across all 4 wire formats.
    pub prompt: Option<String>,
    /// System / developer instruction text across all 4 wire formats.
    pub system: Option<String>,
    /// Tool/function results present in the request conversation.
    pub tool_results: Vec<AiToolResultInfo>,
    /// Convenience boolean: `!tool_results.is_empty()`.
    pub has_tool_result: bool,
    /// Whether the client requested streaming (`stream: true`, `alt=sse`, or `:streamGenerateContent`).
    pub stream: bool,
    /// Number of messages/turns/contents in the request.
    pub message_count: usize,
}

impl AiRequestInfo {
    /// Extract normalized AI request metadata from request path, query string,
    /// and optional parsed JSON body.
    #[must_use]
    pub fn extract(path: &str, query: Option<&str>, body_json: Option<&Value>) -> Self {
        let inferred_protocol = infer_protocol(path, body_json);
        let model = extract_model(path, body_json);
        let stream = extract_stream(path, query, body_json);

        let Some(body) = body_json else {
            return Self {
                inferred_protocol,
                model,
                stream,
                ..Self::default()
            };
        };

        let system = extract_system(body);
        let prompt = extract_prompt(body);
        let tool_results = extract_tool_results(body);
        let has_tool_result = !tool_results.is_empty();
        let message_count = count_messages(body);

        Self {
            inferred_protocol,
            model,
            prompt,
            system,
            tool_results,
            has_tool_result,
            stream,
            message_count,
        }
    }

    /// Serialize into a JSON object injected as `vars.ai` for Tera templates.
    #[must_use]
    pub fn to_template_value(&self) -> Value {
        let protocol_str = self.inferred_protocol.map(|p| match p {
            AiProtocol::OpenaiChat => "openai_chat",
            AiProtocol::OpenaiResponses => "openai_responses",
            AiProtocol::Anthropic => "anthropic",
            AiProtocol::Gemini => "gemini",
        });
        let results: Vec<Value> = self
            .tool_results
            .iter()
            .map(AiToolResultInfo::to_json)
            .collect();
        json!({
            "protocol": protocol_str,
            "model": self.model,
            "prompt": self.prompt,
            "system": self.system,
            "has_tool_result": self.has_tool_result,
            "tool_results": results,
            "stream": self.stream,
            "message_count": self.message_count,
        })
    }
}

fn infer_protocol(path: &str, body_json: Option<&Value>) -> Option<AiProtocol> {
    let lower_path = path.to_ascii_lowercase();
    if lower_path.contains("/chat/completions") {
        return Some(AiProtocol::OpenaiChat);
    }
    if lower_path.contains("/responses") {
        return Some(AiProtocol::OpenaiResponses);
    }
    if lower_path.contains("/messages") {
        return Some(AiProtocol::Anthropic);
    }
    if lower_path.contains(":generatecontent") || lower_path.contains(":streamgeneratecontent") {
        return Some(AiProtocol::Gemini);
    }

    let obj = body_json?.as_object()?;
    if obj.contains_key("contents") {
        return Some(AiProtocol::Gemini);
    }
    if (obj.contains_key("input") && !obj.contains_key("messages"))
        || obj.contains_key("previous_response_id")
    {
        return Some(AiProtocol::OpenaiResponses);
    }
    if obj.contains_key("anthropic_version")
        || (obj.contains_key("system") && obj.contains_key("messages"))
    {
        return Some(AiProtocol::Anthropic);
    }
    if let Some(messages) = obj.get("messages").and_then(Value::as_array) {
        let looks_anthropic = messages.iter().any(|m| {
            m.get("content")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter().any(|blk| {
                        matches!(
                            blk.get("type").and_then(Value::as_str),
                            Some("tool_use" | "tool_result" | "thinking")
                        )
                    })
                })
        });
        if looks_anthropic {
            return Some(AiProtocol::Anthropic);
        }
        return Some(AiProtocol::OpenaiChat);
    }
    None
}

fn extract_model(path: &str, body_json: Option<&Value>) -> Option<String> {
    if let Some(m) = body_json
        .and_then(|v| v.get("model"))
        .and_then(Value::as_str)
        && !m.is_empty()
    {
        return Some(m.to_string());
    }
    if let Some((_, after)) = path.split_once("/models/")
        && let Some((model_name, _)) = after.split_once(':')
        && !model_name.is_empty()
    {
        return Some(model_name.to_string());
    }
    None
}

fn extract_stream(path: &str, query: Option<&str>, body_json: Option<&Value>) -> bool {
    if let Some(b) = body_json
        .and_then(|v| v.get("stream"))
        .and_then(Value::as_bool)
    {
        return b;
    }
    if path.to_ascii_lowercase().contains("streamgeneratecontent") {
        return true;
    }
    if let Some(q) = query {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k.eq_ignore_ascii_case("alt")
                && v.eq_ignore_ascii_case("sse")
            {
                return true;
            }
        }
    }
    false
}

fn extract_text_from_content(content: &Value) -> Option<String> {
    match content {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            for blk in blocks {
                if let Some(s) = blk.as_str() {
                    if !s.is_empty() {
                        parts.push(s.to_string());
                    }
                    continue;
                }
                let blk_type = blk.get("type").and_then(Value::as_str);
                if matches!(blk_type, None | Some("text" | "input_text" | "output_text"))
                    && let Some(t) = blk.get("text").and_then(Value::as_str)
                    && !t.is_empty()
                {
                    parts.push(t.to_string());
                }
            }
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        _ => None,
    }
}

fn stringify_payload(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let texts: Vec<&str> = items
                .iter()
                .filter_map(|item| {
                    item.as_str()
                        .or_else(|| item.get("text").and_then(Value::as_str))
                })
                .collect();
            if texts.is_empty() {
                val.to_string()
            } else {
                texts.join("\n")
            }
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn extract_system(body: &Value) -> Option<String> {
    // 1. Anthropic top-level `system` (string or text blocks)
    if let Some(sys) = body.get("system")
        && let Some(text) = extract_text_from_content(sys)
    {
        return Some(text);
    }

    // 2. OpenAI Responses top-level `instructions`
    if let Some(inst) = body.get("instructions").and_then(Value::as_str)
        && !inst.is_empty()
    {
        return Some(inst.to_string());
    }

    // 3. Gemini `systemInstruction` / `system_instruction`
    if let Some(sys_inst) = body
        .get("systemInstruction")
        .or_else(|| body.get("system_instruction"))
        && let Some(parts) = sys_inst.get("parts").and_then(Value::as_array)
    {
        let texts: Vec<&str> = parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .collect();
        if !texts.is_empty() {
            return Some(texts.join("\n"));
        }
    }

    // 4. OpenAI Chat `messages` or Responses `input` array with `role: "system" | "developer"`
    let list = body
        .get("messages")
        .or_else(|| body.get("input"))
        .and_then(Value::as_array)?;
    let mut sys_parts = Vec::new();
    for item in list {
        let role = item.get("role").and_then(Value::as_str);
        if matches!(role, Some("system" | "developer"))
            && let Some(content) = item.get("content")
            && let Some(text) = extract_text_from_content(content)
        {
            sys_parts.push(text);
        }
    }
    (!sys_parts.is_empty()).then(|| sys_parts.join("\n"))
}

fn extract_prompt(body: &Value) -> Option<String> {
    // 1. OpenAI Chat / Anthropic `messages`
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for msg in messages.iter().rev() {
            if msg.get("role").and_then(Value::as_str) == Some("user")
                && let Some(content) = msg.get("content")
                && let Some(text) = extract_text_from_content(content)
            {
                return Some(text);
            }
        }
    }

    // 2. OpenAI Responses `input` (string or array of items)
    if let Some(input) = body.get("input") {
        if let Some(s) = input.as_str() {
            return (!s.is_empty()).then(|| s.to_string());
        }
        if let Some(items) = input.as_array() {
            for item in items.iter().rev() {
                if let Some(s) = item.as_str() {
                    if !s.is_empty() {
                        return Some(s.to_string());
                    }
                    continue;
                }
                if item.get("role").and_then(Value::as_str) == Some("user")
                    && let Some(content) = item.get("content")
                    && let Some(text) = extract_text_from_content(content)
                {
                    return Some(text);
                }
            }
        }
    }

    // 3. Google Gemini `contents`
    if let Some(contents) = body.get("contents").and_then(Value::as_array) {
        for entry in contents.iter().rev() {
            let role = entry.get("role").and_then(Value::as_str);
            if matches!(role, None | Some("user"))
                && let Some(parts) = entry.get("parts").and_then(Value::as_array)
            {
                let texts: Vec<&str> = parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .filter(|s| !s.is_empty())
                    .collect();
                if !texts.is_empty() {
                    return Some(texts.join("\n"));
                }
            }
        }
    }

    None
}

fn extract_tool_results(body: &Value) -> Vec<AiToolResultInfo> {
    let mut call_id_to_name: FxHashMap<String, String> = FxHashMap::default();
    let mut results = Vec::new();

    // 1. OpenAI Chat & Anthropic `messages`
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for msg in messages {
            // Index OpenAI assistant `tool_calls`
            if let Some(tool_calls) = msg.get("tool_calls").and_then(Value::as_array) {
                for tc in tool_calls {
                    if let (Some(id), Some(name)) = (
                        tc.get("id").and_then(Value::as_str),
                        tc.get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(Value::as_str),
                    ) {
                        call_id_to_name.insert(id.to_string(), name.to_string());
                    }
                }
            }
            // Index Anthropic assistant `tool_use` blocks
            if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                for blk in blocks {
                    if blk.get("type").and_then(Value::as_str) == Some("tool_use")
                        && let (Some(id), Some(name)) = (
                            blk.get("id").and_then(Value::as_str),
                            blk.get("name").and_then(Value::as_str),
                        )
                    {
                        call_id_to_name.insert(id.to_string(), name.to_string());
                    }
                }
            }

            // Collect OpenAI Chat `role: "tool"`
            if msg.get("role").and_then(Value::as_str) == Some("tool") {
                let call_id = msg
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let name = msg
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        call_id
                            .as_ref()
                            .and_then(|id| call_id_to_name.get(id).cloned())
                    });
                let content = msg
                    .get("content")
                    .map_or_else(String::new, stringify_payload);
                results.push(AiToolResultInfo {
                    name,
                    call_id,
                    content,
                });
            }

            // Collect Anthropic `tool_result` blocks inside user messages
            if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                for blk in blocks {
                    if blk.get("type").and_then(Value::as_str) == Some("tool_result") {
                        let call_id = blk
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let name = blk
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .or_else(|| {
                                call_id
                                    .as_ref()
                                    .and_then(|id| call_id_to_name.get(id).cloned())
                            });
                        let content = blk
                            .get("content")
                            .map_or_else(String::new, stringify_payload);
                        results.push(AiToolResultInfo {
                            name,
                            call_id,
                            content,
                        });
                    }
                }
            }
        }
    }

    // 2. OpenAI Responses `input` items
    if let Some(items) = body.get("input").and_then(Value::as_array) {
        for item in items {
            if item.get("type").and_then(Value::as_str) == Some("function_call")
                && let (Some(call_id), Some(name)) = (
                    item.get("call_id").and_then(Value::as_str),
                    item.get("name").and_then(Value::as_str),
                )
            {
                call_id_to_name.insert(call_id.to_string(), name.to_string());
            }
            if item.get("type").and_then(Value::as_str) == Some("function_call_output") {
                let call_id = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| {
                        call_id
                            .as_ref()
                            .and_then(|id| call_id_to_name.get(id).cloned())
                    });
                let content = item
                    .get("output")
                    .map_or_else(String::new, stringify_payload);
                results.push(AiToolResultInfo {
                    name,
                    call_id,
                    content,
                });
            }
        }
    }

    // 3. Google Gemini `contents[].parts[].functionResponse`
    if let Some(contents) = body.get("contents").and_then(Value::as_array) {
        for entry in contents {
            if let Some(parts) = entry.get("parts").and_then(Value::as_array) {
                for part in parts {
                    if let Some(fr) = part.get("functionResponse") {
                        let name = fr.get("name").and_then(Value::as_str).map(str::to_string);
                        let call_id = fr.get("id").and_then(Value::as_str).map(str::to_string);
                        let content = fr
                            .get("response")
                            .map_or_else(String::new, stringify_payload);
                        results.push(AiToolResultInfo {
                            name,
                            call_id,
                            content,
                        });
                    }
                }
            }
        }
    }

    results
}

fn count_messages(body: &Value) -> usize {
    if let Some(arr) = body.get("messages").and_then(Value::as_array) {
        return arr.len();
    }
    if let Some(arr) = body.get("contents").and_then(Value::as_array) {
        return arr.len();
    }
    if let Some(input) = body.get("input") {
        if let Some(arr) = input.as_array() {
            return arr.len();
        }
        if input.as_str().is_some_and(|s| !s.is_empty()) {
            return 1;
        }
    }
    0
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn extracts_openai_chat_with_backreferenced_tool_result() {
        let body = json!({
            "model": "gpt-4.1",
            "stream": true,
            "messages": [
                { "role": "system", "content": "You are an ops assistant." },
                { "role": "user", "content": "Deploy api to prod" },
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "deploy_service", "arguments": "{\"target\":\"prod\"}" }
                    }]
                },
                {
                    "role": "tool",
                    "tool_call_id": "call_1",
                    "content": "{\"status\":\"ok\"}"
                }
            ]
        });
        let info = AiRequestInfo::extract("/v1/chat/completions", None, Some(&body));
        assert_eq!(info.inferred_protocol, Some(AiProtocol::OpenaiChat));
        assert_eq!(info.model.as_deref(), Some("gpt-4.1"));
        assert_eq!(info.system.as_deref(), Some("You are an ops assistant."));
        assert_eq!(info.prompt.as_deref(), Some("Deploy api to prod"));
        assert!(info.stream);
        assert!(info.has_tool_result);
        assert_eq!(info.message_count, 4);
        assert_eq!(info.tool_results.len(), 1);
        assert_eq!(
            info.tool_results.first().and_then(|r| r.name.as_deref()),
            Some("deploy_service")
        );
    }

    #[test]
    fn extracts_anthropic_responses_and_gemini() {
        let anthropic = json!({
            "model": "claude-sonnet-4-5-20250929",
            "system": "Be brief.",
            "messages": [
                { "role": "user", "content": "Check status" },
                { "role": "assistant", "content": [{ "type": "tool_use", "id": "toolu_1", "name": "get_status", "input": {} }] },
                { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "green" }] }
            ]
        });
        let a_info = AiRequestInfo::extract("/v1/messages", None, Some(&anthropic));
        assert_eq!(a_info.inferred_protocol, Some(AiProtocol::Anthropic));
        assert_eq!(a_info.system.as_deref(), Some("Be brief."));
        assert_eq!(a_info.prompt.as_deref(), Some("Check status"));
        assert!(a_info.has_tool_result);
        assert_eq!(
            a_info.tool_results.first().and_then(|r| r.name.as_deref()),
            Some("get_status")
        );

        let responses = json!({
            "model": "gpt-4.1",
            "instructions": "Use tools.",
            "input": [
                { "role": "user", "content": "Ship it" },
                { "type": "function_call", "call_id": "fc_1", "name": "deploy_service", "arguments": "{}" },
                { "type": "function_call_output", "call_id": "fc_1", "output": "done" }
            ]
        });
        let r_info = AiRequestInfo::extract("/v1/responses", None, Some(&responses));
        assert_eq!(r_info.inferred_protocol, Some(AiProtocol::OpenaiResponses));
        assert_eq!(r_info.system.as_deref(), Some("Use tools."));
        assert_eq!(r_info.prompt.as_deref(), Some("Ship it"));
        assert_eq!(
            r_info.tool_results.first().and_then(|r| r.name.as_deref()),
            Some("deploy_service")
        );

        let gemini = json!({
            "systemInstruction": { "parts": [{ "text": "Stay factual." }] },
            "contents": [
                { "role": "user", "parts": [{ "text": "Compute 2+2" }] },
                { "role": "function", "parts": [{ "functionResponse": { "name": "calc", "response": { "value": 4 } } }] }
            ]
        });
        let g_info = AiRequestInfo::extract(
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent",
            Some("alt=sse"),
            Some(&gemini),
        );
        assert_eq!(g_info.inferred_protocol, Some(AiProtocol::Gemini));
        assert_eq!(g_info.model.as_deref(), Some("gemini-2.5-pro"));
        assert_eq!(g_info.system.as_deref(), Some("Stay factual."));
        assert_eq!(g_info.prompt.as_deref(), Some("Compute 2+2"));
        assert!(g_info.stream);
        assert_eq!(
            g_info.tool_results.first().and_then(|r| r.name.as_deref()),
            Some("calc")
        );
    }
}
