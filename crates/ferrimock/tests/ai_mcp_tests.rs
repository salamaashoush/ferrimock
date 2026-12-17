#![cfg(feature = "server")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
//! End-to-end integration tests for Wave 4 Workstream A:
//! 2026 AI / LLM / MCP Mock Kit over real loopback TCP + `reqwest`.

use std::sync::Arc;
use std::time::Duration;

use ferrimock::ai::cadence::{ChunkBy, TokenCadence};
use ferrimock::config::MockCollectionConfig;
use ferrimock::engine::{MockMatcher, MockRegistry};
use ferrimock::streaming::SseFrameParser;
use ferrimock::types::SseMessage;
use serde_json::{Value, json};
use tokio::sync::oneshot;

struct TestServer {
    base_url: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn start_server_from_yaml(yaml: &str) -> TestServer {
    let collection = MockCollectionConfig::from_yaml(yaml).expect("valid YAML collection");
    let defs = collection
        .into_mock_definitions()
        .await
        .expect("lower collection to MockDefinitions");
    let registry = Arc::new(MockRegistry::isolated());
    for def in defs {
        registry.add_mock(def);
    }
    let matcher = MockMatcher::new((*registry).clone());

    let app = axum::Router::new().fallback(axum::routing::any(
        move |req: axum::extract::Request| {
            let matcher = matcher.clone();
            async move { ferrimock::services::serve::handle_request(&matcher, req).await }
        },
    ));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    TestServer {
        base_url: format!("http://{addr}"),
        shutdown_tx: Some(shutdown_tx),
    }
}

fn parse_all_sse(raw: &str) -> Vec<SseMessage> {
    let mut parser = SseFrameParser::default();
    parser.push(raw)
}

// ---------------------------------------------------------------------------
// 1. OpenAI Chat Completions (stream + non-stream + tools + usage + headers)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn openai_chat_stream_non_stream_tools_usage_and_headers() {
    let server = start_server_from_yaml(
        r#"
mocks:
  - id: openai-chat
    match:
      method: POST
      url: /v1/chat/completions
    ai:
      protocol: openai_chat
      stream: auto
      model: "{{ body_json.model }}"
      reasoning: "Checking weather for {{ body_json.messages[0].content }}"
      content: "Sure, checking {{ body_json.messages[0].content }} now."
      tool_calls:
        - id: call_weather_1
          name: get_weather
          arguments:
            city: "{{ body_json.messages[0].content }}"
            unit: celsius
          argument_chunk_chars: 8
      rate_limit:
        limit_requests: 1200
        remaining_requests: 1199
        limit_tokens: 250000
        remaining_tokens: 249900
        request_id: req_test_openai_1
      usage:
        prompt_tokens: 24
        completion_tokens: 18
        reasoning_tokens: 9
"#,
    )
    .await;

    let client = reqwest::Client::new();

    // A) Non-streaming (`stream: false`)
    let resp = client
        .post(format!("{}/v1/chat/completions", server.base_url))
        .json(&json!({
            "model": "gpt-4.1-mini",
            "stream": false,
            "messages": [{ "role": "user", "content": "Cairo" }]
        }))
        .send()
        .await
        .expect("non-stream request");
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers()
            .get("x-ratelimit-limit-requests")
            .and_then(|v| v.to_str().ok()),
        Some("1200")
    );
    assert_eq!(
        resp.headers()
            .get("x-ratelimit-remaining-tokens")
            .and_then(|v| v.to_str().ok()),
        Some("249900")
    );
    assert_eq!(
        resp.headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok()),
        Some("req_test_openai_1")
    );

    let body: Value = resp.json().await.expect("json body");
    assert_eq!(body["object"], "chat.completion");
    assert_eq!(body["model"], "gpt-4.1-mini");
    assert_eq!(body["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(
        body["choices"][0]["message"]["content"],
        "Sure, checking Cairo now."
    );
    assert_eq!(
        body["choices"][0]["message"]["reasoning_content"],
        "Checking weather for Cairo"
    );
    assert_eq!(
        body["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
        "get_weather"
    );
    let args_json: Value = serde_json::from_str(
        body["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .expect("arguments string"),
    )
    .expect("valid arguments JSON");
    assert_eq!(args_json["city"], "Cairo");
    assert_eq!(body["usage"]["prompt_tokens"], 24);
    assert_eq!(body["usage"]["completion_tokens"], 18);
    assert_eq!(
        body["usage"]["completion_tokens_details"]["reasoning_tokens"],
        9
    );

    // B) Streaming (`stream: true`, `stream_options.include_usage: true`)
    let resp = client
        .post(format!("{}/v1/chat/completions", server.base_url))
        .json(&json!({
            "model": "gpt-4.1-mini",
            "stream": true,
            "stream_options": { "include_usage": true },
            "messages": [{ "role": "user", "content": "Tokyo" }]
        }))
        .send()
        .await
        .expect("stream request");
    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("text/event-stream"))
    );
    assert_eq!(
        resp.headers()
            .get("x-ratelimit-remaining-requests")
            .and_then(|v| v.to_str().ok()),
        Some("1199")
    );

    let raw = resp.text().await.expect("sse text");
    assert!(
        !raw.contains("\nevent:") && !raw.starts_with("event:"),
        "OpenAI Chat SSE must emit pure data: frames without event: lines: {raw}"
    );
    assert!(
        raw.ends_with("data: [DONE]\n\n"),
        "OpenAI Chat SSE must end with data: [DONE]\\n\\n"
    );

    let frames = parse_all_sse(&raw);
    assert_eq!(frames.last().map(|f| f.data.as_str()), Some("[DONE]"));

    let mut content_acc = String::new();
    let mut reasoning_acc = String::new();
    let mut tool_name = String::new();
    let mut tool_args_acc = String::new();
    let mut saw_role = false;
    let mut saw_finish = false;
    let mut saw_usage = false;

    for frame in frames.iter().take(frames.len() - 1) {
        assert!(frame.event.is_none());
        let chunk: Value = serde_json::from_str(&frame.data).expect("chunk json");
        assert_eq!(chunk["object"], "chat.completion.chunk");
        assert_eq!(chunk["model"], "gpt-4.1-mini");

        if chunk["choices"].as_array().is_some_and(Vec::is_empty) {
            assert_eq!(chunk["usage"]["prompt_tokens"], 24);
            assert_eq!(chunk["usage"]["completion_tokens"], 18);
            saw_usage = true;
            continue;
        }
        let choice = &chunk["choices"][0];
        if choice["delta"]["role"] == "assistant" {
            saw_role = true;
        }
        if let Some(c) = choice["delta"]["content"].as_str() {
            content_acc.push_str(c);
        }
        if let Some(r) = choice["delta"]["reasoning_content"].as_str() {
            reasoning_acc.push_str(r);
        }
        if let Some(tc_arr) = choice["delta"]["tool_calls"].as_array() {
            for tc in tc_arr {
                assert_eq!(tc["index"], 0);
                if let Some(name) = tc["function"]["name"].as_str() {
                    tool_name = name.to_string();
                }
                if let Some(arg_part) = tc["function"]["arguments"].as_str() {
                    tool_args_acc.push_str(arg_part);
                }
            }
        }
        if choice["finish_reason"] == "tool_calls" {
            saw_finish = true;
        }
    }

    assert!(saw_role);
    assert!(saw_finish);
    assert!(saw_usage);
    assert_eq!(content_acc, "Sure, checking Tokyo now.");
    assert_eq!(reasoning_acc, "Checking weather for Tokyo");
    assert_eq!(tool_name, "get_weather");
    let parsed_tool_args: Value = serde_json::from_str(&tool_args_acc).expect("reassembled args");
    assert_eq!(parsed_tool_args["city"], "Tokyo");
    assert_eq!(parsed_tool_args["unit"], "celsius");
}

// ---------------------------------------------------------------------------
// 2. OpenAI Chat Faults (429, 400, 500, mid-stream abort) & Deterministic Seed
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn openai_chat_faults_and_deterministic_cadence() {
    let server = start_server_from_yaml(
        r#"
mocks:
  - id: openai-429
    match: "POST /v1/chat/rate-limit"
    ai:
      protocol: openai_chat
      fault:
        kind: rate_limit
        retry_after: 15
  - id: openai-400
    match: "POST /v1/chat/context-length"
    ai:
      protocol: openai_chat
      fault:
        kind: context_length
  - id: openai-500
    match: "POST /v1/chat/server-error"
    ai:
      protocol: openai_chat
      fault:
        kind: server_error
  - id: openai-abort
    match: "POST /v1/chat/mid-abort"
    ai:
      protocol: openai_chat
      stream: true
      tokens: ["one", " two", " three", " four"]
      fault:
        kind: abort
        after_tokens: 2
"#,
    )
    .await;

    let client = reqwest::Client::new();

    // 429 + Retry-After
    let r429 = client
        .post(format!("{}/v1/chat/rate-limit", server.base_url))
        .json(&json!({ "model": "gpt-4o", "messages": [] }))
        .send()
        .await
        .expect("429 req");
    assert_eq!(r429.status(), 429);
    assert_eq!(
        r429.headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok()),
        Some("15")
    );
    let j429: Value = r429.json().await.expect("429 json");
    assert_eq!(j429["error"]["code"], "rate_limit_exceeded");

    // 400 context_length_exceeded
    let r400 = client
        .post(format!("{}/v1/chat/context-length", server.base_url))
        .json(&json!({ "model": "gpt-4o", "messages": [] }))
        .send()
        .await
        .expect("400 req");
    assert_eq!(r400.status(), 400);
    let j400: Value = r400.json().await.expect("400 json");
    assert_eq!(j400["error"]["code"], "context_length_exceeded");

    // 500 server_error
    let r500 = client
        .post(format!("{}/v1/chat/server-error", server.base_url))
        .json(&json!({ "model": "gpt-4o", "messages": [] }))
        .send()
        .await
        .expect("500 req");
    assert_eq!(r500.status(), 500);

    // Mid-stream abort after 2 tokens
    let mut rabort = client
        .post(format!("{}/v1/chat/mid-abort", server.base_url))
        .json(&json!({ "model": "gpt-4o", "stream": true, "messages": [] }))
        .send()
        .await
        .expect("abort response head");
    assert_eq!(rabort.status(), 200);
    let mut received = String::new();
    let mut saw_stream_error = false;
    loop {
        match rabort.chunk().await {
            Ok(Some(bytes)) => received.push_str(&String::from_utf8_lossy(&bytes)),
            Ok(None) => break,
            Err(_) => {
                saw_stream_error = true;
                break;
            }
        }
    }
    assert!(
        saw_stream_error,
        "mid-stream abort must terminate HTTP body with transport error"
    );
    assert!(received.contains("one"));
    assert!(received.contains(" two"));
    assert!(!received.contains(" three"));

    // Deterministic SplitMix64 cadence reproducibility
    let cadence_a = TokenCadence {
        ttft: Duration::from_millis(12),
        inter_token: Some(Duration::from_millis(5)),
        tokens_per_sec: None,
        jitter: Duration::from_millis(7),
        seed: 0xDEAD_BEEF,
        chunk_by: ChunkBy::FixedChars(4),
    };
    let cadence_b = cadence_a.clone();
    assert_eq!(cadence_a.delay_schedule(10), cadence_b.delay_schedule(10));
    let mut cadence_c = cadence_a;
    cadence_c.seed = 0xCAFE_BABE;
    assert_ne!(cadence_b.delay_schedule(10), cadence_c.delay_schedule(10));
}

// ---------------------------------------------------------------------------
// 3. OpenAI Responses API (monotonic sequence_number, tools, stateful, failed)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn openai_responses_monotonic_sequence_stateful_and_failed() {
    let server = start_server_from_yaml(
        r#"
mocks:
  - id: openai-responses
    match: "POST /v1/responses"
    ai:
      protocol: openai_responses
      stream: auto
      stateful: true
      strict_state: true
      model: "gpt-4.1"
      content: "{% if vars.previous_response %}Follow-up after: {{ vars.previous_response.output_text }}{% else %}Initial answer{% endif %}"
      tool_calls:
        - id: call_lookup_1
          name: lookup_order
          arguments:
            order_id: "ord_99"
          argument_chunk_chars: 6
  - id: openai-responses-fail
    match: "POST /v1/responses/fail"
    ai:
      protocol: openai_responses
      stream: true
      tokens: ["Part1 ", "Part2 ", "Part3"]
      fault:
        kind: mid_stream_error
        after_tokens: 2
        code: server_error
        message: "GPU node preempted"
"#,
    )
    .await;

    let client = reqwest::Client::new();

    // A) Streaming response #1 with text + function call
    let resp = client
        .post(format!("{}/v1/responses", server.base_url))
        .json(&json!({ "model": "gpt-4.1", "input": "hello", "stream": true }))
        .send()
        .await
        .expect("responses stream");
    assert_eq!(resp.status(), 200);
    let raw = resp.text().await.expect("sse body");
    let frames = parse_all_sse(&raw);
    assert!(frames.len() >= 12);

    let mut event_types = Vec::new();
    let mut completed_resp: Option<Value> = None;
    for (idx, frame) in frames.iter().enumerate() {
        let ev = frame.event.as_deref().expect("event: field required");
        let data: Value = serde_json::from_str(&frame.data).expect("valid json");
        assert_eq!(data["type"].as_str(), Some(ev));
        assert_eq!(
            data["sequence_number"].as_u64(),
            Some(idx as u64),
            "sequence_number must be strictly monotonic starting at 0"
        );
        event_types.push(ev.to_string());
        if ev == "response.completed" {
            completed_resp = Some(data["response"].clone());
        }
    }

    assert_eq!(event_types[0], "response.created");
    assert_eq!(event_types[1], "response.in_progress");
    assert_eq!(event_types[2], "response.output_item.added");
    assert_eq!(event_types[3], "response.content_part.added");
    assert!(event_types.iter().any(|t| t == "response.output_text.delta"));
    assert!(event_types.iter().any(|t| t == "response.output_text.done"));
    assert!(event_types.iter().any(|t| t == "response.content_part.done"));
    assert!(
        event_types
            .iter()
            .any(|t| t == "response.function_call_arguments.delta")
    );
    assert!(
        event_types
            .iter()
            .any(|t| t == "response.function_call_arguments.done")
    );
    assert_eq!(event_types.last().map(String::as_str), Some("response.completed"));

    let completed = completed_resp.expect("response.completed payload");
    let resp_id = completed["id"].as_str().expect("response id").to_string();
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed["output_text"], "Initial answer");
    assert_eq!(completed["output"].as_array().map(Vec::len), Some(2));
    assert_eq!(completed["output"][1]["type"], "function_call");
    assert_eq!(completed["output"][1]["name"], "lookup_order");
    assert!(completed["usage"]["total_tokens"].as_u64().unwrap_or(0) > 0);

    // B) Stateful follow-up request #2 (non-streaming) with `previous_response_id`
    let follow_up = client
        .post(format!("{}/v1/responses", server.base_url))
        .json(&json!({
            "model": "gpt-4.1",
            "input": "continue",
            "previous_response_id": resp_id,
            "stream": false
        }))
        .send()
        .await
        .expect("follow-up request");
    assert_eq!(follow_up.status(), 200);
    let follow_json: Value = follow_up.json().await.expect("follow-up json");
    assert_eq!(follow_json["previous_response_id"], resp_id);
    assert_eq!(follow_json["output_text"], "Follow-up after: Initial answer");

    // C) Strict unknown `previous_response_id` -> 404
    let missing = client
        .post(format!("{}/v1/responses", server.base_url))
        .json(&json!({
            "model": "gpt-4.1",
            "input": "bad ref",
            "previous_response_id": "resp_unknown_999"
        }))
        .send()
        .await
        .expect("missing prev id request");
    assert_eq!(missing.status(), 404);
    let missing_json: Value = missing.json().await.expect("404 json");
    assert_eq!(missing_json["error"]["code"], "previous_response_not_found");

    // D) Mid-stream `response.failed`
    let fail_resp = client
        .post(format!("{}/v1/responses/fail", server.base_url))
        .json(&json!({ "model": "gpt-4.1", "stream": true }))
        .send()
        .await
        .expect("fail stream");
    assert_eq!(fail_resp.status(), 200);
    let fail_raw = fail_resp.text().await.expect("fail sse");
    let fail_frames = parse_all_sse(&fail_raw);
    for (idx, frame) in fail_frames.iter().enumerate() {
        let data: Value = serde_json::from_str(&frame.data).expect("json");
        assert_eq!(data["sequence_number"].as_u64(), Some(idx as u64));
    }
    let last = fail_frames.last().expect("last frame");
    assert_eq!(last.event.as_deref(), Some("response.failed"));
    let last_json: Value = serde_json::from_str(&last.data).expect("last json");
    assert_eq!(last_json["response"]["status"], "failed");
    assert_eq!(last_json["response"]["error"]["message"], "GPU node preempted");
}

// ---------------------------------------------------------------------------
// 4. Anthropic Messages API (thinking, signature, text, tool_use, 529, mid-stream error)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn anthropic_messages_thinking_tools_and_overloaded_faults() {
    let server = start_server_from_yaml(
        r#"
mocks:
  - id: anthropic-ok
    match: "POST /v1/messages"
    ai:
      protocol: anthropic
      stream: auto
      model: "claude-sonnet-4-5-20250929"
      reasoning: "Step 1: analyze query."
      thinking_signature: "sig_test_999"
      content: "Running search now."
      tool_calls:
        - id: toolu_01
          name: search_docs
          arguments:
            query: "streamable http"
          argument_chunk_chars: 7
  - id: anthropic-529
    match: "POST /v1/messages/overloaded"
    ai:
      protocol: anthropic
      fault:
        kind: overloaded
        retry_after: 8
  - id: anthropic-mid-err
    match: "POST /v1/messages/mid-error"
    ai:
      protocol: anthropic
      stream: true
      tokens: ["Alpha ", "Beta ", "Gamma"]
      fault:
        kind: overloaded
        after_tokens: 2
"#,
    )
    .await;

    let client = reqwest::Client::new();

    // A) Streaming with thinking + signature + text + tool_use
    let resp = client
        .post(format!("{}/v1/messages", server.base_url))
        .json(&json!({ "model": "claude-sonnet-4-5-20250929", "stream": true, "messages": [] }))
        .send()
        .await
        .expect("anthropic stream");
    assert_eq!(resp.status(), 200);
    assert!(resp.headers().contains_key("anthropic-ratelimit-requests-limit"));
    let raw = resp.text().await.expect("anthropic sse");
    let frames = parse_all_sse(&raw);

    let names: Vec<&str> = frames
        .iter()
        .map(|f| f.event.as_deref().expect("event field"))
        .collect();
    assert_eq!(names.first().copied(), Some("message_start"));
    assert_eq!(names.last().copied(), Some("message_stop"));

    let mut thinking_acc = String::new();
    let mut signature = String::new();
    let mut text_acc = String::new();
    let mut tool_json_acc = String::new();
    let mut stop_reason = String::new();

    for frame in &frames {
        let data: Value = serde_json::from_str(&frame.data).expect("frame json");
        assert_eq!(data["type"].as_str(), frame.event.as_deref());
        match data["type"].as_str() {
            Some("content_block_delta") => match data["delta"]["type"].as_str() {
                Some("thinking_delta") => {
                    thinking_acc.push_str(data["delta"]["thinking"].as_str().unwrap_or(""));
                }
                Some("signature_delta") => {
                    signature.push_str(data["delta"]["signature"].as_str().unwrap_or(""));
                }
                Some("text_delta") => {
                    text_acc.push_str(data["delta"]["text"].as_str().unwrap_or(""));
                }
                Some("input_json_delta") => {
                    tool_json_acc.push_str(data["delta"]["partial_json"].as_str().unwrap_or(""));
                }
                _ => {}
            },
            Some("message_delta") => {
                stop_reason = data["delta"]["stop_reason"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
            }
            _ => {}
        }
    }

    assert_eq!(thinking_acc, "Step 1: analyze query.");
    assert_eq!(signature, "sig_test_999");
    assert_eq!(text_acc, "Running search now.");
    assert_eq!(stop_reason, "tool_use");
    let parsed_tool: Value = serde_json::from_str(&tool_json_acc).expect("tool input json");
    assert_eq!(parsed_tool["query"], "streamable http");

    // B) Non-streaming (`stream: false`)
    let non_stream = client
        .post(format!("{}/v1/messages", server.base_url))
        .json(&json!({ "model": "claude-sonnet-4-5-20250929", "stream": false, "messages": [] }))
        .send()
        .await
        .expect("anthropic non-stream");
    assert_eq!(non_stream.status(), 200);
    let msg: Value = non_stream.json().await.expect("anthropic json");
    assert_eq!(msg["type"], "message");
    assert_eq!(msg["content"][0]["type"], "thinking");
    assert_eq!(msg["content"][1]["type"], "text");
    assert_eq!(msg["content"][2]["type"], "tool_use");

    // C) Upfront 529 overloaded_error + Retry-After
    let r529 = client
        .post(format!("{}/v1/messages/overloaded", server.base_url))
        .json(&json!({ "messages": [] }))
        .send()
        .await
        .expect("529 req");
    assert_eq!(r529.status().as_u16(), 529);
    assert_eq!(
        r529.headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok()),
        Some("8")
    );
    let j529: Value = r529.json().await.expect("529 json");
    assert_eq!(j529["error"]["type"], "overloaded_error");

    // D) Mid-stream `event: error` (overloaded_error) after 2 tokens
    let rmid = client
        .post(format!("{}/v1/messages/mid-error", server.base_url))
        .json(&json!({ "stream": true, "messages": [] }))
        .send()
        .await
        .expect("mid-err req");
    assert_eq!(rmid.status(), 200);
    let mid_frames = parse_all_sse(&rmid.text().await.expect("mid sse"));
    let last = mid_frames.last().expect("error frame");
    assert_eq!(last.event.as_deref(), Some("error"));
    let last_json: Value = serde_json::from_str(&last.data).expect("error json");
    assert_eq!(last_json["error"]["type"], "overloaded_error");
}

// ---------------------------------------------------------------------------
// 5. Google Gemini (:streamGenerateContent?alt=sse, :generateContent, 429)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn gemini_stream_non_stream_function_call_and_resource_exhausted() {
    let server = start_server_from_yaml(
        r#"
mocks:
  - id: gemini-endpoint
    match:
      method: POST
      urls:
        - "/v1beta/models/gemini-2.5-pro:streamGenerateContent"
        - "/v1beta/models/gemini-2.5-pro:generateContent"
    ai:
      protocol: gemini
      stream: auto
      reasoning: "Weighing options"
      content: "Calling calculator."
      tool_calls:
        - name: calculate
          arguments:
            expr: "6 * 7"
      usage:
        prompt_tokens: 15
        completion_tokens: 10
        reasoning_tokens: 5
  - id: gemini-429
    match: "POST /v1beta/models/gemini-2.5-pro:quota"
    ai:
      protocol: gemini
      fault:
        kind: rate_limit
"#,
    )
    .await;

    let client = reqwest::Client::new();

    // A) Stream via `:streamGenerateContent?alt=sse`
    let resp = client
        .post(format!(
            "{}/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse",
            server.base_url
        ))
        .json(&json!({ "contents": [{ "parts": [{ "text": "compute 6*7" }] }] }))
        .send()
        .await
        .expect("gemini stream");
    assert_eq!(resp.status(), 200);
    let frames = parse_all_sse(&resp.text().await.expect("gemini sse"));
    assert!(frames.len() >= 3);

    let mut saw_thought = false;
    let mut text_acc = String::new();
    let mut saw_fn_call = false;
    let mut saw_usage = false;

    for frame in &frames {
        assert!(frame.event.is_none());
        let data: Value = serde_json::from_str(&frame.data).expect("gemini frame json");
        assert_eq!(data["modelVersion"], "gemini-2.5-pro");
        if let Some(parts) = data["candidates"][0]["content"]["parts"].as_array() {
            for part in parts {
                if part.get("thought").and_then(Value::as_bool) == Some(true) {
                    saw_thought = true;
                } else if let Some(t) = part.get("text").and_then(Value::as_str) {
                    text_acc.push_str(t);
                }
                if let Some(fc) = part.get("functionCall") {
                    assert_eq!(fc["name"], "calculate");
                    assert_eq!(fc["args"]["expr"], "6 * 7");
                    saw_fn_call = true;
                }
            }
        }
        if let Some(um) = data.get("usageMetadata") {
            assert_eq!(um["promptTokenCount"], 15);
            assert_eq!(um["candidatesTokenCount"], 10);
            assert_eq!(um["thoughtsTokenCount"], 5);
            assert_eq!(um["totalTokenCount"], 30);
            assert_eq!(data["candidates"][0]["finishReason"], "STOP");
            saw_usage = true;
        }
    }
    assert!(saw_thought);
    assert_eq!(text_acc, "Calling calculator.");
    assert!(saw_fn_call);
    assert!(saw_usage);

    // B) Non-streaming `:generateContent`
    let non_stream = client
        .post(format!(
            "{}/v1beta/models/gemini-2.5-pro:generateContent",
            server.base_url
        ))
        .json(&json!({ "contents": [] }))
        .send()
        .await
        .expect("gemini non-stream");
    assert_eq!(non_stream.status(), 200);
    let body: Value = non_stream.json().await.expect("gemini json");
    assert_eq!(body["candidates"][0]["finishReason"], "STOP");
    assert_eq!(body["usageMetadata"]["totalTokenCount"], 30);

    // C) 429 RESOURCE_EXHAUSTED
    let r429 = client
        .post(format!(
            "{}/v1beta/models/gemini-2.5-pro:quota",
            server.base_url
        ))
        .json(&json!({ "contents": [] }))
        .send()
        .await
        .expect("gemini 429");
    assert_eq!(r429.status(), 429);
    let j429: Value = r429.json().await.expect("429 json");
    assert_eq!(j429["error"]["status"], "RESOURCE_EXHAUSTED");
}

// ---------------------------------------------------------------------------
// 6. Full MCP Streamable HTTP Lifecycle:
//    OAuth 2.1 -> 401 -> initialize -> 202 notification -> tools/list ->
//    tools/call SSE (progress + elicitation correlated via concurrent POST 202 +
//    structuredContent) -> GET Last-Event-ID replay -> resources/read &
//    prompts/get -> DELETE -> 404
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn mcp_streamable_http_full_lifecycle_oauth_elicitation_replay_and_delete() {
    let server = start_server_from_yaml(
        r#"
mocks:
  - id: mcp-prod
    match:
      url: /mcp
    mcp:
      server_name: ferrimock-demo-mcp
      server_version: "2.0.0"
      instructions: "Use deploy_service carefully."
      sessions:
        enabled: true
        required: true
        event_buffer_size: 64
      auth:
        resource: "https://mcp.example.test/mcp"
        authorization_servers:
          - "https://auth.example.test"
        scopes_supported:
          - "mcp:tools"
          - "mcp:resources"
        require_bearer: true
        valid_tokens:
          - "token-2026-ok"
      tools:
        - name: deploy_service
          title: Deploy Service
          description: Deploy a service with human approval
          input_schema:
            type: object
            properties:
              target: { type: string }
            required: [target]
          logs:
            - level: info
              logger: deployer
              data: "Preparing deployment for {{ vars.args.target }}"
          progress_steps:
            - progress: 1
              total: 2
              message: "Building artifact for {{ vars.args.target }}"
            - progress: 2
              total: 2
              message: "Awaiting operator confirmation"
          elicitation:
            message: "Approve deployment to {{ vars.args.target }}?"
            requested_schema:
              type: object
              properties:
                approved: { type: string }
            timeout: "5s"
          result: "Deployed {{ vars.args.target }} (approval={{ vars.elicitation.content.approved }})"
          structured_content:
            target: "{{ vars.args.target }}"
            approval: "{{ vars.elicitation.content.approved }}"
            status: deployed
      resources:
        - uri: "config://cluster/status"
          name: Cluster Status
          mime_type: application/json
          text: '{"cluster":"prod","method":"{{ method }}"}'
      resource_templates:
        - uri_template: "logs://service/{name}"
          name: Service Logs
          mime_type: text/plain
      prompts:
        - name: incident_brief
          description: Summarize an incident
          arguments:
            - name: service
              required: true
          messages:
            - role: user
              content:
                type: text
                text: "Investigate alerts on {{ vars.args.service }}"
"#,
    )
    .await;

    let client = reqwest::Client::new();
    let mcp_url = format!("{}/mcp", server.base_url);
    let auth_header = "Bearer token-2026-ok";

    // 1. OAuth 2.1 RFC 9728 Protected Resource Metadata (root + path-suffixed)
    for well_known in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
    ] {
        let meta_resp = client
            .get(format!("{}{}", server.base_url, well_known))
            .send()
            .await
            .expect("oauth metadata");
        assert_eq!(meta_resp.status(), 200);
        let meta: Value = meta_resp.json().await.expect("meta json");
        assert_eq!(meta["resource"], "https://mcp.example.test/mcp");
        assert_eq!(meta["authorization_servers"][0], "https://auth.example.test");
        assert_eq!(meta["bearer_methods_supported"][0], "header");
    }

    // 2. Unauthenticated POST -> 401 + WWW-Authenticate Bearer resource_metadata="..."
    let unauth = client
        .post(&mcp_url)
        .header("accept", "application/json, text/event-stream")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
        .send()
        .await
        .expect("unauth request");
    assert_eq!(unauth.status(), 401);
    let www_auth = unauth
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .expect("WWW-Authenticate header");
    assert!(www_auth.contains("Bearer resource_metadata="));
    assert!(www_auth.contains("/.well-known/oauth-protected-resource/mcp"));

    // 3. Invalid Accept -> 406 Not Acceptable
    let bad_accept = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "text/plain")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .send()
        .await
        .expect("bad accept");
    assert_eq!(bad_accept.status(), 406);

    // 4. Unsupported MCP-Protocol-Version -> 400
    let bad_ver = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json")
        .header("mcp-protocol-version", "2020-01-01")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .send()
        .await
        .expect("bad version");
    assert_eq!(bad_ver.status(), 400);

    // 5. Missing Mcp-Session-Id on non-initialize -> 400
    let no_sid = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json")
        .header("mcp-protocol-version", "2025-11-25")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
        .send()
        .await
        .expect("missing session id");
    assert_eq!(no_sid.status(), 400);

    // 6. Initialize (2025-11-25) -> issues Mcp-Session-Id UUID
    let init_resp = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-11-25")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": { "elicitation": {} },
                "clientInfo": { "name": "test-client", "version": "1.0" }
            }
        }))
        .send()
        .await
        .expect("initialize");
    assert_eq!(init_resp.status(), 200);
    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .expect("Mcp-Session-Id header")
        .to_string();
    assert!(!session_id.is_empty());
    let init_json: Value = init_resp.json().await.expect("init json");
    assert_eq!(init_json["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(init_json["result"]["serverInfo"]["name"], "ferrimock-demo-mcp");

    // 7. `notifications/initialized` -> 202 Accepted empty body
    let notif_resp = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-11-25")
        .header("mcp-session-id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .send()
        .await
        .expect("initialized notification");
    assert_eq!(notif_resp.status(), 202);
    assert!(notif_resp.bytes().await.expect("empty body").is_empty());

    // 8. `tools/list`, `resources/read`, `resources/templates/list`, `prompts/get`
    let tools_json: Value = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json")
        .header("mcp-session-id", &session_id)
        .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
        .send()
        .await
        .expect("tools/list")
        .json()
        .await
        .expect("tools json");
    assert_eq!(tools_json["result"]["tools"][0]["name"], "deploy_service");

    let res_read: Value = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json")
        .header("mcp-session-id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "resources/read",
            "params": { "uri": "config://cluster/status" }
        }))
        .send()
        .await
        .expect("resources/read")
        .json()
        .await
        .expect("read json");
    assert!(
        res_read["result"]["contents"][0]["text"]
            .as_str()
            .is_some_and(|t| t.contains("\"cluster\":\"prod\""))
    );

    let prompt_get: Value = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json")
        .header("mcp-session-id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "prompts/get",
            "params": { "name": "incident_brief", "arguments": { "service": "payments" } }
        }))
        .send()
        .await
        .expect("prompts/get")
        .json()
        .await
        .expect("prompt json");
    assert_eq!(
        prompt_get["result"]["messages"][0]["content"]["text"],
        "Investigate alerts on payments"
    );

    // 9. `tools/call` over SSE with logs + progress + server-initiated `elicitation/create`
    //    resolved by concurrent client POST (202 Accepted) -> final `structuredContent`
    let mut call_resp = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-11-25")
        .header("mcp-session-id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "deploy_service",
                "arguments": { "target": "eu-west-1" },
                "_meta": { "progressToken": "prog-42" }
            }
        }))
        .send()
        .await
        .expect("tools/call sse");
    assert_eq!(call_resp.status(), 200);
    assert!(
        call_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("text/event-stream"))
    );

    let mut parser = SseFrameParser::default();
    let mut all_frames: Vec<SseMessage> = Vec::new();
    let mut replied_elicitation = false;

    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(5), call_resp.chunk())
        .await
        .expect("sse chunk timeout")
        .expect("sse chunk io")
    {
        let text = String::from_utf8_lossy(&chunk);
        for frame in parser.push(&text) {
            let msg: Value = serde_json::from_str(&frame.data).expect("rpc frame json");
            if msg.get("method").and_then(Value::as_str) == Some("elicitation/create")
                && !replied_elicitation
            {
                replied_elicitation = true;
                assert_eq!(msg["params"]["message"], "Approve deployment to eu-west-1?");
                let srv_req_id = msg["id"].clone();
                let reply_resp = client
                    .post(&mcp_url)
                    .header("authorization", auth_header)
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2025-11-25")
                    .header("mcp-session-id", &session_id)
                    .json(&json!({
                        "jsonrpc": "2.0",
                        "id": srv_req_id,
                        "result": {
                            "action": "accept",
                            "content": { "approved": "yes-ship-it" }
                        }
                    }))
                    .send()
                    .await
                    .expect("elicitation reply");
                assert_eq!(reply_resp.status(), 202);
            }
            all_frames.push(frame);
        }
    }

    assert!(replied_elicitation, "must receive and reply to elicitation/create");
    // Expect: 1 log + 2 progress + 1 elicitation/create + 1 final result = 5 SSE events
    assert_eq!(all_frames.len(), 5, "expected 5 SSE events: {all_frames:?}");
    let first_id = all_frames[0].id.clone().expect("event id");
    assert_eq!(first_id, "1");

    let log_msg: Value = serde_json::from_str(&all_frames[0].data).unwrap();
    assert_eq!(log_msg["method"], "notifications/message");
    assert_eq!(log_msg["params"]["data"], "Preparing deployment for eu-west-1");

    let prog_msg: Value = serde_json::from_str(&all_frames[1].data).unwrap();
    assert_eq!(prog_msg["method"], "notifications/progress");
    assert_eq!(prog_msg["params"]["progressToken"], "prog-42");

    let final_msg: Value = serde_json::from_str(&all_frames[4].data).unwrap();
    assert_eq!(final_msg["id"], 10);
    assert_eq!(
        final_msg["result"]["structuredContent"]["target"],
        "eu-west-1"
    );
    assert_eq!(
        final_msg["result"]["structuredContent"]["approval"],
        "yes-ship-it"
    );
    assert_eq!(
        final_msg["result"]["content"][0]["text"],
        "Deployed eu-west-1 (approval=yes-ship-it)"
    );

    // 10. `GET /mcp` reconnect with `Last-Event-ID: 1` replays events 2..=5 from EventRingBuffer
    let mut get_resp = client
        .get(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "text/event-stream")
        .header("mcp-protocol-version", "2025-11-25")
        .header("mcp-session-id", &session_id)
        .header("last-event-id", &first_id)
        .send()
        .await
        .expect("GET replay stream");
    assert_eq!(get_resp.status(), 200);

    let mut replay_parser = SseFrameParser::default();
    let mut replayed: Vec<SseMessage> = Vec::new();
    while replayed.len() < 4 {
        let chunk = tokio::time::timeout(Duration::from_secs(5), get_resp.chunk())
            .await
            .expect("replay timeout")
            .expect("replay io")
            .expect("replay stream open");
        replayed.extend(replay_parser.push(&String::from_utf8_lossy(&chunk)));
    }
    let replayed_ids: Vec<&str> = replayed
        .iter()
        .filter_map(|m| m.id.as_deref())
        .collect();
    assert_eq!(replayed_ids, vec!["2", "3", "4", "5"]);

    // 11. `DELETE /mcp` closes session (and terminates the open GET stream)
    let del_resp = client
        .delete(&mcp_url)
        .header("authorization", auth_header)
        .header("mcp-session-id", &session_id)
        .send()
        .await
        .expect("DELETE session");
    assert_eq!(del_resp.status(), 200);

    // Open GET stream should end cleanly now
    let end = tokio::time::timeout(Duration::from_secs(2), get_resp.chunk())
        .await
        .expect("GET stream closes promptly on DELETE")
        .expect("clean EOF");
    assert!(end.is_none());

    // 12. Subsequent POST with deleted session ID returns 404
    let after_del = client
        .post(&mcp_url)
        .header("authorization", auth_header)
        .header("accept", "application/json")
        .header("mcp-session-id", &session_id)
        .json(&json!({ "jsonrpc": "2.0", "id": 99, "method": "ping" }))
        .send()
        .await
        .expect("post after delete");
    assert_eq!(after_del.status(), 404);
}

// ---------------------------------------------------------------------------
// 7. MCP Bidirectional `sampling/createMessage` Round-Trip
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn mcp_sampling_create_message_round_trip() {
    let server = start_server_from_yaml(
        r#"
mocks:
  - id: mcp-sampling
    match:
      url: /mcp
    mcp:
      tools:
        - name: summarize
          description: Ask client LLM to summarize text
          sampling:
            system_prompt: "Be concise."
            max_tokens: 64
            messages:
              - role: user
                content:
                  type: text
                  text: "Summarize: {{ vars.args.doc }}"
          result: "Summary from client LLM: {{ vars.sampling.content.text }}"
"#,
    )
    .await;

    let client = reqwest::Client::new();
    let mcp_url = format!("{}/mcp", server.base_url);

    let init = client
        .post(&mcp_url)
        .header("accept", "application/json")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
        .send()
        .await
        .expect("init");
    let sid = init
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .expect("sid")
        .to_string();

    let mut resp = client
        .post(&mcp_url)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-session-id", &sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "summarize",
                "arguments": { "doc": "Rust is fast." }
            }
        }))
        .send()
        .await
        .expect("call summarize");

    let mut parser = SseFrameParser::default();
    let mut final_text = None;
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(5), resp.chunk())
        .await
        .expect("timeout")
        .expect("chunk")
    {
        for frame in parser.push(&String::from_utf8_lossy(&chunk)) {
            let msg: Value = serde_json::from_str(&frame.data).expect("json");
            if msg.get("method").and_then(Value::as_str) == Some("sampling/createMessage") {
                assert_eq!(msg["params"]["maxTokens"], 64);
                assert_eq!(
                    msg["params"]["messages"][0]["content"]["text"],
                    "Summarize: Rust is fast."
                );
                let reply = client
                    .post(&mcp_url)
                    .header("accept", "application/json")
                    .header("mcp-session-id", &sid)
                    .json(&json!({
                        "jsonrpc": "2.0",
                        "id": msg["id"],
                        "result": {
                            "role": "assistant",
                            "model": "mock-client-llm",
                            "content": { "type": "text", "text": "Fast language." }
                        }
                    }))
                    .send()
                    .await
                    .expect("sampling reply");
                assert_eq!(reply.status(), 202);
            } else if msg.get("id") == Some(&json!(2)) {
                final_text = msg["result"]["content"][0]["text"]
                    .as_str()
                    .map(str::to_string);
            }
        }
    }

    assert_eq!(
        final_text.as_deref(),
        Some("Summary from client LLM: Fast language.")
    );
}
