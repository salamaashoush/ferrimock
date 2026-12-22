# MCP & AI Servers

`ferrimock check mcp` and `ferrimock check ai` probe live Model Context Protocol servers (`2026-07-28` and `2025-11-25`) and streaming LLM endpoints and compare the answers with the published protocol.

These are tests on observed traffic, not proofs. A check that saw no violation counts under `sampled_ok`, never under `proved`, and says nothing about requests that were not sent. Whatever could not be exercised is listed as `unchecked`.

## MCP Servers (`ferrimock check mcp`)

Audit a live **Streamable HTTP** (`POST` / `GET` SSE / `DELETE`) or **`--stdio`** newline-delimited JSON-RPC MCP server (`MCP-01..10`). The server is asked with `server/discover` first. One that speaks only `2026-07-28` gets the checks that do not need a session, and one that speaks both gets all of them. A broken MUST of the specification is an error and a broken SHOULD a warning (`--pedantic` makes most of those errors). Behaviour the specification does not speak about is reported as info and never fails the run:

```bash
# Audit a Streamable HTTP MCP server (calls only tools declared harmless)
ferrimock check mcp http://127.0.0.1:3006/mcp --pedantic

# Differential contract check against an expected manifest + custom auth header + timeout
ferrimock check mcp https://mcp.example.com/mcp \
  --manifest ops.mcp.json \
  -H "Authorization: Bearer $TOKEN" \
  --timeout 5s \
  --pedantic

# Audit a local stdio MCP server subprocess
ferrimock check mcp --stdio "ferrimock serve mocks/ops.yaml --stdio"

# Opt in to calling every tool, only against a sandbox
ferrimock check mcp http://127.0.0.1:3006/mcp --sandbox
```

### Transport & Safety Highlights

- **Safe by default.** Only tools annotated `readOnlyHint: true` or `destructiveHint: false` are called. The specification defaults `readOnlyHint` to `false` and `destructiveHint` to `true`, so a tool without annotations counts as destructive. Tools that were not called are listed in one `unchecked` finding (`mcp-tool-not-called`). `--sandbox` calls every tool, with invalid arguments and injection payloads too, so use it against a sandbox only.
- **Incremental Chunked SSE POST Reading:** When an MCP server responds to a `POST` with `text/event-stream`, the oracle reads frames incrementally via `resp.chunk().await` with a bounded per-chunk timeout (`<= 500ms` capped by `--timeout`) so long-lived streaming connections never hang waiting for EOF.
- **Offline + Online Agentic Security (`MCP-08`):** Tool-poisoning detection (`lint_mcp_manifest_security`) also runs **offline** inside `Verifier::run()` whenever an MCP manifest is loaded via `--mcp` or `serve:`.

### Complete `MCP-01..10` Check Matrix

| Code | Check | What It Verifies |
|---|---|---|
| `MCP-01` | **Lifecycle & Version** | `initialize` handshake, `protocolVersion`, `serverInfo`, `capabilities`, and HTTP `400` for an unsupported `MCP-Protocol-Version` header. A server that negotiates a version these checks were not written for is `unchecked`, not wrong |
| `MCP-02` | **Streamable HTTP Framing** | HTTP `403` for a foreign `Origin` (required against DNS rebinding), notification status (`202`), rejection of malformed JSON and of messages without `method`. `406` for unsupported `Accept` headers and `405` for `PUT` are customary but not in the specification, so they are info. Over stdio malformed input is not sent, because a client may only write valid messages |
| `MCP-03` | **Sessions** | Missing and unknown `Mcp-Session-Id` headers, session id characters, and HTTP `404` for a disposable session after `DELETE`. `unchecked` when the server assigns no session or does not allow `DELETE` |
| `MCP-04` | **SSE Resumability (`Last-Event-ID`)** | A `GET` opens an event stream or returns `405`, event ids are unique within the session, and a resumed stream replays only later events of the stream the id belongs to. Ids need not be numeric or increasing, and a server may replay nothing |
| `MCP-05` | **Catalog & Schemas** | Paginated listing (cursor loops, duplicates, 256-page cap), agreement between declared capabilities and the methods that work, and validity of the keywords of every input and output schema (draft 2020-12, or the draft named in `$schema`). A `pattern` in ECMA-262 syntax that the check cannot parse, such as look-around, is `unchecked` |
| `MCP-06` | **Tool Calls** | Schema-invalid arguments are refused, boundary and injection payloads cause no crash, SQL error or `/etc/passwd` leak, and one valid call returns `content` and a `structuredContent` that satisfies `outputSchema`. A tool that never returned a successful result is listed as not exercised. `idempotentHint` and `readOnlyHint` promise effects, not equal output, so results are not compared |
| `MCP-07` | **Unknown Names** | Error codes for unknown tools, methods, resources and prompts, and reading the first declared resource and prompt without a crash |
| `MCP-08` | **Agentic Security: Tool-Poisoning & Rug-Pull** | Heuristic scan of `server.instructions` and every string of every tool, schema (including `anyOf` and `$defs`), resource and prompt for prompt-injection phrases, instruction tags (e.g. `<IMPORTANT>`) and invisible Unicode, except where emoji, joining scripts or right-to-left text need it. When tools were called, `tools/list` is compared before and after; changes are a violation unless the server declares `listChanged` |
| `MCP-09` | **Differential `--manifest`** | Compares the live catalog with `--manifest`: removed tools, resources, resource templates and prompts, newly required input or prompt arguments, a removed `outputSchema`, and breaking schema changes (`check_subtype`) |
| `MCP-10` | **Requests That Stand Alone (`2026-07-28`)** | `server/discover`, `resultType`, `ttlMs` and `cacheScope` in results, and the refusals that are required: a missing or contradicting `Mcp-Method` header (`-32020`), an unsupported version (`-32022`), missing client capabilities (`-32602`), HTTP `404` for an unknown method and `403` for a foreign `Origin`. An `Mcp-Session-Id` in the answer is a broken SHOULD. An earlier server is not checked and not at fault |

## LLM Endpoints (`ferrimock check ai`)

Check one response stream of a live LLM gateway, proxy, fine-tuned endpoint, or mock against the provider's documented event grammar, and the tool calls in it against their schemas:

```bash
# OpenAI Chat Completions
ferrimock check ai http://127.0.0.1:3006/v1/chat/completions \
  --protocol openai_chat \
  -H "Authorization: Bearer $OPENAI_API_KEY" \
  --timeout 30s

# OpenAI Responses API with request payload loaded from a file
ferrimock check ai https://api.openai.com/v1/responses \
  --protocol openai_responses \
  -H "Authorization: Bearer $OPENAI_API_KEY" \
  -d @request.json

# Anthropic Messages API with explicit tool-call JSON Schema map
ferrimock check ai https://api.anthropic.com/v1/messages \
  --protocol anthropic \
  -H "x-api-key: $ANTHROPIC_API_KEY" \
  -d @anthropic-tools-req.json \
  --tools ./tool-schemas.json \
  --timeout 45s

# Google Gemini
ferrimock check ai "$GEMINI_STREAM_URL" --protocol gemini -d @gemini-req.json
```

### Automatic Tool-Schema Extraction & `--tools`

When `--tools <FILE>` is omitted, tool parameter schemas are read from `body.tools` (OpenAI Chat `function.parameters`, OpenAI Responses `parameters`, Anthropic `input_schema`, and Gemini `functionDeclarations[].parameters` or `parametersJsonSchema`). Gemini's upper-case type names and `nullable` are translated to JSON Schema. A call to a tool that the request does not offer is a violation (`ai-undeclared-tool`). Passing `--tools ./tool-schemas.json` provides schemas as a JSON map of `{ "<toolName>": <JsonSchema> }`.

### Provider Event Grammars (`AI-00..04`)

| Code | Provider / Layer | What Is Checked |
|---|---|---|
| `AI-00` | **Transport & SSE Framing** | HTTP `2xx`, `text/event-stream` content type, valid UTF-8, and a stream that ends inside a frame (`ai-sse-truncated-frame`) |
| `AI-01` | **OpenAI Chat Completions** (`openai_chat`) | Consistent `id` and `model`, a `choices` array on every chunk, exactly one `finish_reason` for every choice (also with `n > 1`), terminal `data: [DONE]`, stable `tool_calls` index/id/name, reassembled JSON arguments, and usage sums |
| `AI-02` | **OpenAI Responses API** (`openai_responses`) | `event:` matches JSON `type`, gap-free `sequence_number`, the `response.created` to terminal event lifecycle, contiguous `output_index`, balanced items, and streamed text and arguments that match both the `.done` events and the finished item. Unknown event types are accepted |
| `AI-03` | **Anthropic Messages API** (`anthropic`) | `message_start`, content blocks, one or more `message_delta`, `message_stop`, with `ping` anywhere; contiguous block indices, delta types that fit their block, a `stop_reason`, and valid JSON in `tool_use`, `server_tool_use` and `mcp_tool_use` blocks. Unknown event types are skipped and listed as `unchecked` |
| `AI-04` | **Google Gemini** (`gemini`) | Per-frame checks: `candidates`, `promptFeedback.blockReason` or `usageMetadata` in every frame, `functionCall` names and arguments, a `finishReason`, and usage sums |

Two endings are legal and leave something unchecked in every protocol:

- **Provider error in the stream** (`ai-stream-error`): the rest of the stream is not judged. In a recorded trace this is an `unchecked` warning. `ferrimock check ai` fails on it, because the endpoint never delivered the stream it was asked for.
- **Output limit** (`max_tokens`, `length`, `response.incomplete`): the last tool call may be cut off mid-JSON, which is reported as `ai-tool-call-truncated` instead of invalid JSON.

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
