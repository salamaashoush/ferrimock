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

`method` automatically defaults to `POST` when `match.ai` is set. Multi-turn agent loops can match cleanly on `prompt`, `system`, `tool_result`, `has_tool_result`, `model`, and `stream`:

```yaml
mocks:
  # Turn 1: User asks for weather -> model emits a tool call
  - id: llm-turn-1-tool-call
    priority: 120
    match:
      method: POST
      url: /v1/messages
      ai:
        protocol: anthropic
        model: "claude-*"          # exact, glob (* / ?), or ~regex
        prompt: "weather"          # case-insensitive substring, =exact, or ~regex
        has_tool_result: false
    response:
      ai:
        stream: auto               # follows incoming request.stream (or true / false)
        reasoning: "Need live weather data before answering."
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
          chunk_by: word           # word | char | { fixed_chars: 4 } | { explicit: [...] }

  # Turn 2: Client sends tool_result -> model streams final text
  - id: llm-turn-2-answer
    priority: 130
    match:
      method: POST
      url: /v1/messages
      ai:
        protocol: anthropic
        tool_result: get_weather
    response:
      ai:
        content: "It is 22C and sunny in Tokyo."
        usage:
          input_tokens: 180
          output_tokens: 12
        rate_limit:
          limit_requests: 100
          remaining_requests: 99
          limit_tokens: 100000
          remaining_tokens: 99808
```

## Deterministic Streaming Cadence & Probabilistic Faults

### Cadence (`response.ai.cadence`)

Every timing jitter sample uses a deterministic `SplitMix64` PRNG seeded by `cadence.seed`, so streaming tests reproduce the exact same chunk timing and interleaving across machines:

- `ttft` — Time-to-first-token delay (e.g. `"50ms"`, or integer ms `50`)
- `inter_token` — Fixed inter-token delay (takes precedence over `tokens_per_sec`)
- `tokens_per_sec` — Target generation throughput
- `jitter` + `seed` — Bounded deterministic jitter per chunk
- `chunk_by` — `word` (default, preserves whitespace), `char`, `{ fixed_chars: N }`, or `{ explicit: ["tok1", "tok2"] }` (or top-level `tokens: [...]` shorthand)

### Provider-Native Faults (`response.ai.fault`)

Simulate upfront HTTP errors or mid-stream aborts with optional probability `rate: 0.0..=1.0` (deterministic via `SplitMix64`):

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

## Stateful OpenAI Responses API

Set `stateful: true` (and optionally `strict_state: true`) on `openai_responses` mocks to track `response.id` and `previous_response_id` chains across turns — returning `404` when an unknown `previous_response_id` is supplied under `strict_state: true`.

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

let mock = ai::anthropic_messages(|_ctx| async move {
    Ok(AiResponse::text("Hello from Rust!"))
});
```

## Formal SSE Wire-Grammar Verification (`ferrimock check ai`)

Verify any live LLM server or mock against exact provider SSE state-machine DFAs (`AI-01..04`) and tool-call JSON reassembly checks. See [MCP & AI Oracles](/verify/mcp-ai-oracles).
