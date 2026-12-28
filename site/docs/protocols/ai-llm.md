# AI & LLM Streaming

`ferrimock` natively speaks all four major LLM provider wire protocols — **OpenAI Chat Completions**, **OpenAI Responses API**, **Anthropic Messages API**, and **Google Gemini** — rendering wire-accurate buffered JSON and live SSE token streams from one concise, protocol-agnostic definition.

## Supported Wire Protocols

| Protocol (`protocol:`) | Default Endpoint Pattern | Streaming Format |
|---|---|---|
| `openai_chat` | `/v1/chat/completions` | `data: { ... }\n\n` chunks ending in `data: [DONE]\n\n` |
| `openai_responses` | `/v1/responses` | Named SSE events (`response.created`, `response.in_progress`, `response.output_text.delta`, `response.completed`, ...) + optional stateful `previous_response_id` |
| `anthropic` | `/v1/messages` | Named SSE events (`message_start`, `content_block_start`, `content_block_delta`, `content_block_stop`, `message_delta`, `message_stop`) + extended `thinking` / `signature_delta` |
| `gemini` | `*:generateContent` / `*:streamGenerateContent` | SSE (`alt=sse`) or JSON candidates with `functionCall` parts & `thought: true` reasoning |

When `protocol` is omitted from `response.ai`, `ferrimock` automatically infers the wire protocol from the incoming request path and JSON body shape (defaulting to `openai_chat`).

## Declarative `match.ai` & `response.ai`

```yaml live
mocks:
  - id: chat
    match:
      url: /v1/chat/completions
      ai: { protocol: openai_chat }
    response:
      ai:
        content: "This is what your client reads, a word at a time."
        cadence: { ttft: 300ms, tokens_per_sec: 12, seed: 7 }
```

```http
### Stream
POST /v1/chat/completions

{ "model": "gpt-4o", "stream": true, "messages": [{ "role": "user", "content": "Hi" }] }

### In one piece
POST /v1/chat/completions

{ "model": "gpt-4o", "messages": [{ "role": "user", "content": "Hi" }] }
```

`method` automatically defaults to `POST` when `match.ai` is set. Multi-turn agent loops can match cleanly on prompt text, system instructions, tool results, model name, and streaming mode:

### `match.ai` Fields

| Field | Pattern Syntax | Matches |
|---|---|---|
| `protocol` | `openai_chat` \| `openai_responses` \| `anthropic` \| `gemini` | Wire protocol filter |
| `model` | Exact, glob (`*`/`?`), or `~regex` | Requested model name |
| `prompt` | Case-insensitive substring, `=exact`, or `~regex` | Last user message text |
| `system` | Case-insensitive substring, `=exact`, or `~regex` | System / developer instruction text |
| `tool_result` | Exact, glob (`*`/`?`), or `~regex` | Tool/function result name or call ID |
| `has_tool_result` | `true` \| `false` | Whether the conversation includes any tool result |
| `stream` | `true` \| `false` | Whether the client requested streaming |

### Multi-Turn Tool-Call Example

```yaml
mocks:
  # Turn 1: User asks for weather -> model emits reasoning + tool call
  - id: llm-turn-1-tool-call
    priority: 120
    match:
      url: /v1/messages
      ai:
        protocol: anthropic
        model: "claude-*"
        prompt: "weather"
        has_tool_result: false
    response:
      ai:
        stream: auto                 # follows request.stream (or true / false)
        reasoning: "Need live weather data before answering."
        thinking_signature: "sig_test_123"
        tool_calls:
          - name: get_weather
            arguments:
              city: "Tokyo"
            argument_chunk_chars: 12
        cadence:
          ttft: "40ms"
          tokens_per_sec: 120
          jitter: "5ms"
          seed: 42
          chunk_by: word             # word | char | { fixed_chars: 4 } | { explicit: [...] }

  # Turn 2: Client sends tool_result -> model streams final text + usage + rate limits
  - id: llm-turn-2-answer
    priority: 130
    match:
      url: /v1/messages
      ai:
        protocol: anthropic
        tool_result: get_weather
    response:
      ai:
        content: "It is 22C and sunny in Tokyo."
        finish_reason: end_turn
        usage:
          input_tokens: 180          # alias: prompt_tokens
          output_tokens: 12          # alias: completion_tokens
          reasoning_tokens: 24       # alias: thoughts_tokens
        rate_limit:
          limit_requests: 100
          remaining_requests: 99
          reset_requests: "1s"
          limit_tokens: 100000
          remaining_tokens: 99808
          reset_tokens: "60s"
          request_id: "req_test_42"
```

String fields (`content`, `model`, `tool_calls[].name`, `tool_calls[].arguments`, `fault.message`) support Tera templates.

## Deterministic Streaming Cadence & Probabilistic Faults

### Cadence (`response.ai.cadence`)

Every timing jitter sample uses a deterministic `SplitMix64` PRNG seeded by `cadence.seed`, so streaming tests reproduce the exact same chunk timing and interleaving across machines:

- `ttft` — Time-to-first-token delay (duration string `"50ms"`, or integer milliseconds `50`).
- `inter_token` — Fixed inter-token delay (takes precedence over `tokens_per_sec`).
- `tokens_per_sec` — Target generation throughput.
- `jitter` + `seed` — Bounded deterministic jitter per chunk.
- `chunk_by` — `word` (default, preserves whitespace), `char`, `{ fixed_chars: N }`, or `{ explicit: ["tok1", "tok2"] }` (or top-level `tokens: [...]` shorthand).

### Provider-Native Faults (`response.ai.fault`)

Simulate upfront HTTP errors or mid-stream aborts with optional deterministic probability `rate: 0.0..=1.0` (via `SplitMix64`):

```yaml
- id: flaky-openai-stream
  match:
    url: /v1/chat/completions
    ai:
      model: "gpt-4o*"
  response:
    ai:
      content: "Partial answer that drops halfway through streaming."
      fault:
        kind: mid_stream_error   # rate_limit | context_length | overloaded | server_error | abort | mid_stream_error
        rate: 0.25               # fires deterministically on 25% of requests
        after_tokens: 4          # emits 4 tokens normally before firing
        message: "Upstream model overloaded"
        retry_after: 5
```

| `fault.kind` | Default Provider Status / Behavior |
|---|---|
| `rate_limit` | `429` + `Retry-After` header & provider error JSON |
| `context_length` | `400` provider context-window exceeded error |
| `overloaded` | Anthropic `529` / Gemini `429` / OpenAI `503` |
| `server_error` | `500` provider internal error JSON |
| `abort` | Drops the HTTP stream mid-flight after `after_tokens` |
| `mid_stream_error` | Emits protocol-native SSE error frame (e.g. `response.failed`, Anthropic `event: error`) |

Optional overrides on `fault:`: `status`, `message`, `code`, `error_type`, `retry_after`, and `after_tokens`.

## Stateful OpenAI Responses API

Set `stateful: true` (and optionally `strict_state: true`, alias `strict: true`) on `openai_responses` mocks to track `response.id` and `previous_response_id` chains across turns — returning `404` when an unknown `previous_response_id` is supplied under `strict_state: true`.

## Programmatic DSLs (JS/TS & Rust)

**TypeScript / Node / Bun (`ai.*` & `AiResponse`):**

```ts
import { setupServer } from "ferrimock/node";
import { ai, AiResponse } from "ferrimock";

const server = setupServer(
  ai.openai.chat({ prompt: "deploy", hasToolResult: false }, () =>
    AiResponse.toolCall("deploy_service", { env: "staging" })
  ),
  ai.openai.responses({ model: "gpt-4o*" }, () =>
    AiResponse.thinking("Checking cluster health...", "All pods green.", {
      cadence: { ttftMs: 20, tokensPerSec: 200, seed: 42 },
    })
  ),
  ai.anthropic.messages({ prompt: "overload" }, () =>
    AiResponse.error({ kind: "overloaded", rate: 1.0, retryAfter: 3 })
  ),
  ai.gemini.generate(() =>
    AiResponse.stream(["Hello", " from", " Gemini!"])
  )
);
```

**Rust (`ferrimock::handler::{ai, AiResponse}`):**

```rust
use ferrimock::handler::{ai, AiResponse};

let chat = ai::openai_chat(|_ctx| async move {
    Ok(AiResponse::tool_call(
        "get_weather",
        serde_json::json!({ "city": "Tokyo" }),
    ))
});

let claude = ai::anthropic_messages(|_ctx| async move {
    Ok(AiResponse::thinking(
        "Evaluating metrics...",
        "All services nominal.",
    ))
});
```

Rust builders: `ai::openai_chat`, `ai::openai_responses`, `ai::anthropic_messages`, `ai::gemini_generate`, `ai::matching(...)`, and `AiResponse::{text, tool_call, tool_calls, thinking, error, stream, from_config}`.

## Formal SSE Wire-Grammar Verification (`ferrimock check ai`)

Verify any live LLM server or mock against exact provider SSE state-machine DFAs (`AI-01..04`) and tool-call JSON reassembly checks. See [MCP & AI Oracles](/verify/mcp-ai-oracles).
