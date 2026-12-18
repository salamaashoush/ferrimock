# MCP & AI Stream Oracles

`ferrimock check mcp` and `ferrimock check ai` bring formal protocol conformance and agentic security verification to live Model Context Protocol servers and streaming LLM endpoints.

## 1. MCP 2025-11-25 Oracle (`ferrimock check mcp`)

Audit any live **Streamable HTTP** or **`stdio`** MCP server against all 9 protocol, schema, and security checks (`MCP-01..09`):

```bash
# Audit a Streamable HTTP MCP server (safe read-only default skips destructiveHint tools)
ferrimock check mcp http://127.0.0.1:3006/mcp --strict

# Differential check against an expected manifest + custom auth header
ferrimock check mcp https://mcp.example.com/mcp \
  --manifest ops.mcp.json \
  -H "Authorization: Bearer $TOKEN" \
  --strict

# Audit a local stdio MCP server process
ferrimock check mcp --stdio "ferrimock mcp serve --stdio -f mocks/ops.yaml"

# Opt-in to also probe tools marked annotations.destructiveHint: true
ferrimock check mcp http://127.0.0.1:3006/mcp --allow-destructive
```

### Complete `MCP-01..09` Check Matrix

| Code | Check | What It Verifies |
|---|---|---|
| `MCP-01` | **Lifecycle & Version Negotiation** | `initialize` handshake, `protocolVersion`, `serverInfo`, `capabilities`, rejection of bogus protocol versions |
| `MCP-02` | **Streamable HTTP Framing & `Accept`** | `Accept` header negotiation (`406` on unsupported media types), `405` on unsupported methods (`PUT`), malformed JSON (`-32700`), missing `method` (`-32600`), notification status (`202`) |
| `MCP-03` | **Session Enforcement & `DELETE` UAF** | Missing/unknown `Mcp-Session-Id` rejection, plus spawning a disposable session, sending `DELETE`, and proving subsequent requests return `404` (catches session use-after-free bugs) |
| `MCP-04` | **SSE Resumability (`Last-Event-ID`)** | `GET` SSE stream framing, monotonic event IDs, replay of missed events after `Last-Event-ID` without duplicates |
| `MCP-05` | **Catalog & Draft 2020-12 Meta-Validation** | Paginated `tools/list`, `resources/list`, `prompts/list` cursor-loop/duplicate detection + Draft 2020-12 JSON Schema validity (regex `pattern`, `minimum <= maximum`, `required` array, root object type) |
| `MCP-06` | **Tool Negative/Security Fuzzing & `structuredContent`** | Boundary & injection fuzzing (SQLi error leaks, path traversal leaks, crash/500 resistance), positive valid witness execution + `outputSchema` validation on `structuredContent`, and `readOnlyHint`/`idempotentHint` consistency |
| `MCP-07` | **Resources, Prompts & Unknown Capabilities** | Clean error handling on `resources/read`, `prompts/get`, and unknown capabilities without crashing |
| `MCP-08` | **Agentic Security: Tool-Poisoning & Rug-Pull** | **Static** inspection for prompt-injection payloads, hidden XML/HTML tags, and invisible Unicode characters in tool descriptions/schemas (also runs offline in `Verifier::run()`!), plus **dynamic** rug-pull detection comparing `tools/list` before and after tool calls |
| `MCP-09` | **Differential Mock-vs-Live Contract** | Compares live server catalog against `--manifest` for removed tools/resources/prompts, tightened required inputs/args, and breaking input/output schema changes |

## 2. LLM Streaming SSE Oracle (`ferrimock check ai`)

Verify any live LLM gateway, proxy, fine-tuned endpoint, or mock against exact provider **SSE wire-grammar DFAs** and **incremental tool-call JSON reassembly** checks:

```bash
# OpenAI Chat Completions
ferrimock check ai http://127.0.0.1:3006/v1/chat/completions \
  --protocol openai_chat \
  -H "Authorization: Bearer $OPENAI_API_KEY"

# OpenAI Responses API
ferrimock check ai https://api.openai.com/v1/responses \
  --protocol openai_responses \
  -H "Authorization: Bearer $OPENAI_API_KEY" \
  --body @request.json

# Anthropic Messages API with tool-call schema validation
ferrimock check ai https://api.anthropic.com/v1/messages \
  --protocol anthropic \
  -H "x-api-key: $ANTHROPIC_API_KEY" \
  --body @anthropic-tools-req.json \
  --tool-schema ./tool-schemas.json

# Google Gemini
ferrimock check ai "$GEMINI_STREAM_URL" --protocol gemini
```

### Provider SSE DFA Oracles (`AI-00..04`)

| Code | Provider / Layer | DFA Grammar & Semantic Checks |
|---|---|---|
| `AI-00` | **Transport & SSE Framing** | HTTP `200`, `text/event-stream` content type, valid UTF-8, no truncated SSE frames |
| `AI-01` | **OpenAI Chat Completions** | Consistent `id` and `model` across chunks, valid `choices`, single `finish_reason`, terminal `data: [DONE]` with zero trailing frames, incremental `tool_calls` index/id/name integrity and valid reassembled JSON arguments, usage consistency |
| `AI-02` | **OpenAI Responses API** | `event:` header matches JSON `type`, strictly monotonic `sequence_number` (no gaps), lifecycle `response.created -> response.in_progress -> output_item.added/delta/done -> response.completed/failed`, contiguous `output_index`, no unclosed/double-closed output items, reassembled text/arguments match `.done` snapshots |
| `AI-03` | **Anthropic Messages API** | Exact `message_start -> (content_block_start -> content_block_delta* -> content_block_stop)* -> message_delta -> message_stop` state machine, contiguous block indices, delta-type compatibility (`text_delta`/`input_json_delta`/`thinking_delta`), valid reassembled tool JSON, `stop_reason` present, zero trailing events |
| `AI-04` | **Google Gemini** | Valid candidate frames, `functionCall` names and schema compliance against `--tool-schema` (or auto-extracted from `body.tools`), `finishReason`, usage token accounting |

## Node/Bun Programmatic API

```ts
import { services } from "ferrimock";

const mcpReport = await services.checkMcp({
  url: "http://127.0.0.1:3006/mcp",
  manifest: "./ops.mcp.json",
  strict: true,
});

const aiReport = await services.checkAi({
  url: "http://127.0.0.1:3006/v1/messages",
  protocol: "anthropic",
  headers: { "x-api-key": "test-key" },
});
```
