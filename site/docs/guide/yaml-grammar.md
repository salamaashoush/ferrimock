# Unified YAML Grammar

This page lists every key. For an introduction, read [Writing Mocks](/guide/writing-mocks) first.

Every `ferrimock` collection file (`.yaml`, `.yml`, or `.json`) shares one predictable schema built around **three verbs** inside each mock entry:

1. **`match`** — What incoming request triggers this mock (`GET /path`, `host`, `headers`, `query`, `body`, `graphql`, `mcp`, `ai`).
2. **`response`** (or `sse:` / `ws:` / `request:` + `patch:` / `network_error:`) — How the mock answers (static body, JSON, 3-tier template, file, `response.mcp`, `response.ai`).
3. **`serve`** — Mount a complete spec-derived backend (`rest`, `graphql`, or `mcp`) backed by the shared live `World`.

## Top-Level Collection Structure

| Key | Type | Description |
|---|---|---|
| `name` | `string` | Optional collection name (used for filtering & diagnostics) |
| `description` | `string` | Optional human-readable description |
| `enabled` | `bool` | Enable/disable the entire collection (default: `true`) |
| `vars` | `object` | Collection-level template variables (`{{ vars.key }}`) |
| `world` | `object` | Schema-backed relational Entity World (`schemas`, `seed`, `count`, `scale`, `counts`, `persistence`, `lenient`, `cascade_delete`, `fields`, `scalars`, `viewer`, `states`) |
| `machines` | `map<name, Machine>` | Named Extended Finite State Machines shared by routes, `world.states`, templates, scripts, and `ferrimock check` |
| `chaos` | `object` | Collection-wide deterministic seeded latency & fault-injection profile (inherited by every mock unless overridden) |
| `invariants` | `array<Invariant>` | Declarative formal properties (`never`, `always`, `precedes`, `eventually`, `terminal`, `after`/`forbid_until`) proved or refuted by `ferrimock check` |
| `conformance` | `map<machine, Binding>` | How a machine appears on a real API, for [`check conform` and `check learn`](/verify/conformance) |
| `mocks` | `array<Mock>` | List of mock entries |

Complete example combining all top-level blocks:

```yaml
name: orders-service
description: Relational order API + MCP ops server + chaos profile + formal invariants
enabled: true

vars:
  api_version: "2026-01"
  currency: "USD"

world:
  schemas:
    - orders.openapi.yaml
    - orders.graphql
  seed: 42
  counts:
    Order: 50
    Customer: 20
  cascade_delete: true
  states:
    Order.status: order_lifecycle

machines:
  order_lifecycle:
    states:
      - name: draft
        empty: [paid_at, shipped_at]
        on:
          pay: { target: paid, guard: positive_amount }
      - name: paid
        empty: [shipped_at]
        on:
          ship: shipped
        after:
          "30s": expired
      - name: shipped
      - name: expired
    guards:
      positive_amount: "body_json.amount > 0"

chaos:
  seed: 1337
  latency:
    type: uniform
    min: "5ms"
    max: "25ms"
  faults:
    - type: status
      rate: 0.05
      codes: [503]

invariants:
  - id: no-ship-before-pay
    machine: order_lifecycle
    precedes:
      before: pay
      target: ship
  - id: terminal-states
    machine: order_lifecycle
    terminal: [shipped, expired]

mocks:
  - id: orders-rest
    match:
      url: https://api.example.com/v1
    serve:
      protocol: rest
      behaviour:
        conditional: true
        idempotency: true
        validate: strict
```

## Verb 1: `match`

`match` supports three syntactic styles for HTTP, plus protocol blocks for GraphQL, MCP, and AI.

### HTTP Shorthands & Structured Matching

```yaml
# 1. Ultra-flat string syntax: "METHOD /url"
- id: health
  match: "GET /health"
  response: "ok"

# 2. Method-as-key shortcut
- id: create-item
  match:
    POST: "/api/items"
  response:
    status: 201
    json: { created: true }

# 3. Full structured matcher
- id: search-orders
  match:
    method: GET                # or methods: [GET, HEAD]
    host: "*.example.com"      # exact, *.wildcard, or ~regex
    url: "/api/orders/:id"     # or urls: [...] (exact, :param, {param}, glob, ~regex)
    headers:
      authorization: "~^Bearer .+"   # ~regex
      x-tenant: "?"                  # ? = must be present
      x-debug: "!"                   # ! = must be absent
      accept: "application/json"     # plain string = exact match
    query:
      status: "paid"
      page: "~^[0-9]+$"
      cursor: "?"
      legacy: "!"
    body:
      "$.items[0].sku": "WIDGET-1"   # $ prefix = JSONPath
      "~priority": true              # ~ prefix = regex on raw body
      "@express": true               # @ prefix = substring contains
      # All of them have to hold. `json_path`, `regex` and `contains` work as keys too
  response:
    json: { orders: [] }
```

### Protocol Matchers (`graphql`, `mcp`, `ai`)

HTTP fields stay flat at the top level of `match:`, while protocol-specific predicates live under `match.graphql`, `match.mcp`, or `match.ai`. When `match.mcp` or `match.ai` is set without an explicit HTTP method, `method` defaults to `POST`:

```yaml
# GraphQL AST matching
- id: gql-get-order
  match:
    POST: /graphql
    graphql:
      query: GetOrder
      variables:
        id: "ord_1"
  response:
    json: { data: { order: { id: "ord_1" } } }

# MCP JSON-RPC matching
- id: mcp-deploy
  match:
    url: /mcp
    mcp:
      tool: deploy_service
      arguments:
        env: production
  response:
    mcp: { text: "Deployed" }

# AI / LLM request matching
- id: llm-refund-tool
  match:
    url: /v1/messages
    ai:
      protocol: anthropic
      model: "claude-*"
      prompt: "refund"
      has_tool_result: false
  response:
    ai: { content: "Refund started." }
```

## Verb 2: `response` (and Streaming, Patching & Faults)

Each mock chooses **one** response mode (`return` is accepted as an alias for `response`):

- `response: "static body"` — Bare string shorthand (`200 OK`, static inline body; never processed by Tera).
- `response: { "200": "ok" }` — Status-code-as-key shorthand (cannot be mixed with structured fields).
- `response:` structured object with optional `status` (default `200`), `headers`, and **at most one** body source:
  - `body` — Static inline string, object, array, number, or boolean (non-strings serialize to compact JSON; never templated).
  - `json` — Structured static JSON value (sets `content-type: application/json`).
  - `template` — Inline template compiled by the 3-tier engine (Tier 1 literal, Tier 2 fast template, Tier 3 Tera).
  - `file` — Static body loaded from a path relative to the collection file.
  - `template_file` (alias `templateFile`) — Tera template loaded from a file.
  - `mcp` — Declarative MCP JSON-RPC 2.0 / SSE response (`text`/`result`, `content`, `structuredContent`, `isError`, `resourceText`, `resourceBlob`, `mimeType`, `uri`, `messages`, `progress`, `logs`, `elicitation`, `sampling`, `error`, `rawResult`).
  - `ai` — Declarative LLM response (`protocol`, `model`, `stream`, `content`, `tokens`, `reasoning`, `thinking_signature`, `tool_calls`, `finish_reason`, `usage`, `cadence`, `rate_limit`, `stateful`, `strict_state`, `fault`).
- `request:` & `patch:` — `PatchUpstream` mode: transform outgoing requests (`delay`, `timeout`, `forward_to`, `rewrite_path`, `headers`, `query`, `body`) and/or patch upstream responses (`operations` RFC 6902 JSON Patch, `jsonpath`, `regex`, `headers`).
- `sse:` — Scripted Server-Sent Events (`events`, `retry`, `keep_alive`, `repeat`, `close_after`) or `upstream:` relay (may pair with `response.headers` only).
- `ws:` — Scripted WebSocket server (`subprotocol`, `echo`, `upstream`, `on_connect`, `on_message`; may pair with `response.headers` only).
- `network_error: true` — Simulate a dropped TCP connection before writing headers (combines with `delay:`).
- `delay:` alone (no `response`/`patch`/`request`) — Passthrough to upstream with injected latency.

## Verb 3: `serve`

Mount an entire schema-backed backend in one entry at default priority `50` (so any hand-written mock at default priority `100` overrides a single operation cleanly without touching priorities):

```yaml
world:
  schemas: [orders.openapi.yaml, orders.graphql]

mocks:
  # Shorthand (when the world holds a single schema of that protocol)
  - id: graphql-api
    match:
      POST: https://api.example.com/graphql
    serve: graphql

  # Explicit object form with schema selector, behaviour flags, or inline MCP config
  - id: rest-api
    match:
      url: https://api.example.com/v1    # Do not pin method — serve: rest mounts all methods
    serve:
      protocol: rest                     # rest (alias: openapi) | graphql | mcp
      schema: orders.openapi.yaml        # required when multiple schemas of the same protocol exist
      behaviour:
        conditional: true
        soft_delete: true
        problem_json: true
        idempotency: true
        replica_lag: 2
        validate: strict

  - id: ops-mcp
    match:
      url: /mcp                          # Do not pin method — serve: mcp mounts POST, GET, DELETE
    serve:
      protocol: mcp
      mcp:
        server_name: ops-mcp
        tools:
          - name: check_health
            description: Check cluster health
            result: "Cluster healthy"
```

## Per-Mock Modifiers

Every mock entry accepts the following control fields:

| Field | Default | Description |
|---|---|---|
| `id` | Required | Unique identifier (used by `verify()`, coverage reports, and `ferrimock check`) |
| `description` | None | Human-readable note for `ferrimock show` and UIs |
| `priority` | `100` (`50` for `serve:`) | Higher wins; ties break by insertion order, then `id` |
| `enabled` | `true` | Disable a mock without deleting it |
| `scope` | None | Isolate mocks to a named test scope for bulk cleanup |
| `vars` | None | Mock-level template variables (shadow collection and global `vars`) |
| `delay` | None | Fixed response delay (`"100ms"`, `"2s"`, `"500us"`) |
| `once` | `false` | Retire after 1 match (shorthand for `times: 1`) |
| `times` | None | Retire after `N` matches (`N >= 1`, wait-free CAS with fallthrough refund) |
| `chaos` | Inherited | Per-mock deterministic chaos override (replaces collection `chaos:`) |
| `when` / `states` | None | Read a state machine instance (`{ machine, key? }`) and select a per-state response |
| `fire` / `on_conflict` | None | Advance a state machine (`{ machine, event, key? }`) before answering; refused transitions emit `409 Conflict` (or custom `on_conflict:`) |

## Variable Precedence

Template variables (`{{ vars.key }}`) merge from broadest to narrowest:

```text
global vars  <  collection vars  <  mock vars
```
