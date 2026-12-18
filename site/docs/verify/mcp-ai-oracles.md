# MCP & AI Stream Oracles

`ferrimock check mcp` and `ferrimock check ai` bring formal protocol conformance, wire-grammar DFA validation, and agentic security auditing to live Model Context Protocol (`2025-11-25`) servers and streaming LLM endpoints.

## 1. MCP `2025-11-25` Oracle (`ferrimock check mcp`)

Audit any live **Streamable HTTP** (`POST` / `GET` SSE / `DELETE`) or **`--stdio`** newline-delimited JSON-RPC MCP server against all 9 protocol, schema, and security checks (`MCP-01..09` in `mcp_oracle.rs`):

```bash
# Audit a Streamable HTTP MCP server (default --safe skips destructiveHint: true tools)
ferrimock check mcp http://127.0.0.1:3006/mcp --strict

# Differential contract check against an expected manifest + custom auth header + timeout
ferrimock check mcp https://mcp.example.com/mcp \
  --manifest ops.mcp.json \
  -H "Authorization: Bearer $TOKEN" \
  --timeout-ms 5000 \
  --strict

# Audit a local stdio MCP server subprocess
ferrimock check mcp --stdio "ferrimock mcp serve --stdio -f mocks/ops.yaml"

# Opt in to probing tools annotated with annotations.destructiveHint: true
ferrimock check mcp http://127.0.0.1:3006/mcp --allow-destructive
```

### Transport & Safety Highlights

- **Safe Read-Only Default (`--safe`):** By default, `ferrimock check mcp` respects `annotations.destructiveHint: true` and skips invoking destructive tools. Pass `--allow-destructive` explicitly to probe them in a sandbox.
- **Incremental Chunked SSE POST Reading:** When an MCP server responds to a `POST` with `text/event-stream`, the oracle reads frames incrementally via `resp.chunk().await` with a bounded per-chunk timeout (`<= 500ms` capped by `--timeout-ms`) so long-lived streaming connections never hang waiting for EOF.
- **Offline + Online Agentic Security (`MCP-08`):** Static tool-poisoning detection (`lint_mcp_manifest_security`) also runs **offline** inside `Verifier::run()` whenever an MCP manifest is loaded via `--mcp-manifest` or `serve:`.

### Complete `MCP-01..09` Check Matrix

| Code | Check | What It Verifies |
|---|---|---|
| `MCP-01` | **Lifecycle & Version Negotiation** | `initialize` handshake, `protocolVersion`, `serverInfo`, `capabilities`, and clean rejection of unsupported/bogus protocol versions |
| `MCP-02` | **Streamable HTTP Framing & `Accept`** | `POST` and `GET` `Accept` header negotiation (`406` on unsupported media types), `405` on unsupported HTTP methods (`PUT`), malformed JSON (`-32700`), missing `method` (`-32600`), notification status (`202`) |
| `MCP-03` | **Session Enforcement & `DELETE` UAF** | Rejection of missing or unknown `Mcp-Session-Id` headers, plus spawning a disposable session, sending `DELETE`, and proving subsequent requests return `404` (catches session use-after-free bugs) |
| `MCP-04` | **SSE Resumability (`Last-Event-ID`)** | `GET` SSE stream framing, monotonic event IDs (no duplicates or regressions), and `Last-Event-ID` replay verification (no re-delivery of the already-acknowledged event ID and no dropped subsequent events) |
| `MCP-05` | **Catalog & Draft 2020-12 Meta-Validation** | Paginated `tools/list`, `resources/list`, and `prompts/list` traversal (cursor-loop detection, duplicate item detection, 256-page cap) + Draft 2020-12 JSON Schema validity (regex `pattern`, `minimum <= maximum`, `required` array, root `type: "object"`) |
| `MCP-06` | **Tool Negative/Security Fuzzing & `structuredContent`** | Boundary & injection fuzzing (SQLi error leaks, path traversal leaks, 500/crash resistance), positive valid witness execution synthesized via `generate_witness`, `outputSchema` validation on `structuredContent`, and `idempotentHint` consistency (skips `destructiveHint: true` unless `--allow-destructive`) |
| `MCP-07` | **Resources, Prompts & Unknown Capabilities** | Clean error handling on `resources/read`, `prompts/get`, and unknown capabilities without crashing |
| `MCP-08` | **Agentic Security: Tool-Poisoning & Rug-Pull** | **Static** inspection of `server.instructions`, tool titles/descriptions, nested input/output JSON Schema descriptions, and resource/prompt descriptions for prompt-injection payloads, hidden XML/HTML instruction tags (e.g. `<IMPORTANT>`), and invisible Unicode characters; plus **dynamic** rug-pull detection comparing `tools/list` snapshots before and after tool invocations |
| `MCP-09` | **Differential `--manifest` Subtyping** | Compares the live server catalog against `--manifest` using exact schema subtyping (`check_subtype`) to catch removed tools/resources/prompts, tightened required input/prompt arguments, removed `outputSchema`, and breaking input/output schema changes |

## 2. LLM Streaming SSE Oracle (`ferrimock check ai`)

Verify any live LLM gateway, proxy, fine-tuned endpoint, or mock against deterministic provider **SSE wire-grammar DFAs** and **incremental tool-call JSON reassembly** (`ai_oracle.rs`):

```bash
# OpenAI Chat Completions
ferrimock check ai http://127.0.0.1:3006/v1/chat/completions \
  --protocol openai_chat \
  -H "Authorization: Bearer $OPENAI_API_KEY" \
  --timeout-ms 30000

# OpenAI Responses API with request payload loaded from a file
ferrimock check ai https://api.openai.com/v1/responses \
  --protocol openai_responses \
  -H "Authorization: Bearer $OPENAI_API_KEY" \
  --body @request.json

# Anthropic Messages API with explicit tool-call JSON Schema map
ferrimock check ai https://api.anthropic.com/v1/messages \
  --protocol anthropic \
  -H "x-api-key: $ANTHROPIC_API_KEY" \
  --body @anthropic-tools-req.json \
  --tool-schema ./tool-schemas.json \
  --timeout-ms 45000

# Google Gemini
ferrimock check ai "$GEMINI_STREAM_URL" --protocol gemini --body @gemini-req.json
```

### Automatic Tool-Schema Extraction & `--tool-schema`

When `--tool-schema <FILE>` is omitted, `check_ai_endpoint_with_timeout` automatically calls `extract_tool_schemas_from_request(protocol, &body)` to extract tool parameter schemas directly from `body.tools` (supporting OpenAI Chat `function.parameters`, OpenAI Responses `parameters`, Anthropic `input_schema`, and Gemini `functionDeclarations[].parameters`). Passing `--tool-schema ./tool-schemas.json` provides or overrides schemas using a JSON map of `{ "<toolName>": <JsonSchema> }`.

### Provider SSE Wire-Grammar DFAs (`AI-00..04`)

| Code | Provider / Layer | Wire-Grammar DFA & Semantic Checks |
|---|---|---|
| `AI-00` | **Transport & SSE Framing** | HTTP `200`, `text/event-stream` content type, valid UTF-8, and **truncated SSE frame detection** (`ai-sse-truncated-frame` when a stream ends with an unterminated trailing frame missing `\n\n`) |
| `AI-01` | **OpenAI Chat Completions** (`openai_chat`) | Consistent `id` and `model` across chunks, valid `choices`, single `finish_reason`, terminal `data: [DONE]` with zero trailing frames, incremental `tool_calls` index/id/name stability, valid reassembled JSON arguments validated against tool schemas, and usage accounting |
| `AI-02` | **OpenAI Responses API** (`openai_responses`) | `event:` header matches JSON `type`, strictly monotonic `sequence_number` (no gaps), full lifecycle `response.created -> [response.queued] -> response.in_progress -> output_item.added/delta/done -> response.completed/failed/incomplete`, contiguous `output_index`, balanced open/close items, and reassembled text/arguments matching `.done` snapshots |
| `AI-03` | **Anthropic Messages API** (`anthropic`) | Exact `message_start -> (content_block_start -> content_block_delta* -> content_block_stop)* -> message_delta -> message_stop` DFA, contiguous block indices, delta-type compatibility (`text_delta`, **`citations_delta`**, `input_json_delta`, `thinking_delta`), **zero-arg `input_json_delta`** handling (empty arguments normalize cleanly to `{}`), valid reassembled tool JSON against tool schemas, `stop_reason` required, and zero trailing events |
| `AI-04` | **Google Gemini** (`gemini`) | Valid `candidates` frames — or valid safety-blocked responses with **`promptFeedback.blockReason`** / trailing `usageMetadata` — plus `functionCall` name presence, tool-schema compliance, `finishReason`, and usage token consistency |

## Node/Bun Programmatic API

```ts
import { services } from "ferrimock";

const mcpReport = await services.checkMcp({
  url: "http://127.0.0.1:3006/mcp",
  manifest: "./ops.mcp.json",
  safe: true,
  strict: true,
  timeoutMs: 5000,
  includeSarif: true,
});

const aiReport = await services.checkAi({
  url: "http://127.0.0.1:3006/v1/messages",
  protocol: "anthropic",
  headers: { "x-api-key": "test-key" },
  timeoutMs: 30_000,
  toolSchemas: {
    get_weather: {
      type: "object",
      required: ["city"],
      properties: { city: { type: "string" } },
    },
  },
});
```
