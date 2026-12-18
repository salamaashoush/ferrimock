# Unified YAML Grammar

Every `ferrimock` collection file (`.yaml`, `.yml`, or `.json`) shares a single, predictable schema built around **three verbs** inside each mock entry:

1. **`match`** — What incoming request triggers this mock (`GET /path`, headers, query, JSONPath body, `graphql`, `mcp`, `ai`).
2. **`response`** (or `sse:` / `ws:` / `patch:` / `network_error:`) — How the mock answers (static body, JSON, 3-tier template, file, `response.mcp`, `response.ai`).
3. **`serve`** — Mount an entire spec-derived backend (`rest`, `graphql`, or `mcp`) backed by the shared live `World`.

## Top-Level Collection Structure

A collection file can declare metadata, variables, a relational `world:`, reusable `machines:`, collection-wide `chaos:`, formal `invariants:`, and the `mocks:` array:

```yaml
name: orders-service
description: Relational order API + MCP ops server + chaos profile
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

`match` supports three syntactic styles for HTTP, plus protocol blocks for GraphQL, MCP, and AI:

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
    method: GET              # or methods: [GET, HEAD]
    host: "*.example.com"    # exact, *.wildcard, or ~regex
    url: "/api/orders/:id"   # or urls: [...] (exact, :param, {param}, glob, ~regex)
    headers:
      authorization: "~^Bearer .+"   # ~regex
      x-tenant: "?"                  # ? = must be present
      x-debug: "!"                   # ! = must be absent
      accept: "application/json"     # plain string = exact match
    query:
      status: "paid"
      page: "~^[0-9]+$"
      cursor: "?"
    body:
      "$.items[0].sku": "WIDGET-1"   # $ prefix = JSONPath
      "~priority": true              # ~ prefix = regex on body
      "@express": true               # @ prefix = substring contains
```

### Protocol Matchers (`graphql`, `mcp`, `ai`)

Notice that HTTP fields stay flat at the top level of `match:`, while protocol-specific predicates live under `match.graphql`, `match.mcp`, or `match.ai` (methods auto-default to `POST` when `match.mcp` or `match.ai` is present):

```yaml
# GraphQL AST matching
- id: gql-get-order
  match:
    POST: /graphql
    graphql:
      query: GetOrder
      variables:
        id: "ord_1"

# MCP JSON-RPC matching
- id: mcp-deploy
  match:
    method: POST
    url: /mcp
    mcp:
      tool: deploy_service
      arguments:
        env: production

# AI / LLM request matching
- id: llm-refund-tool
  match:
    method: POST
    url: /v1/messages
    ai:
      protocol: anthropic
      model: "claude-*"
      prompt: "refund"
      has_tool_result: false
```

## Verb 2: `response` (and Streaming / Patching)

A mock chooses **one** response mode:

- `response: "static body"` — Bare string shorthand (`200 OK`, static inline body).
- `response: { "200": "ok" }` — Status-code-as-key shorthand.
- `response:` structured object with `status`, `headers`, and **exactly one** body source:
  - `body` — Static inline string, object, or array (never passed to Tera).
  - `json` — Structured static JSON value (sets `content-type: application/json`).
  - `template` — Inline template compiled by the 3-tier engine (Tier 1 literal, Tier 2 fast template, Tier 3 Tera).
  - `file` — Static body loaded from a file path relative to the collection file.
  - `template_file` (alias `templateFile`) — Tera template loaded from a file.
  - `mcp` — Declarative MCP JSON-RPC 2.0 / SSE response (`text`, `content`, `structuredContent`, `isError`, `resourceText`, `resourceBlob`, `messages`, `progress`, `logs`, `elicitation`, `sampling`, `error`).
  - `ai` — Declarative LLM response (`protocol`, `model`, `stream`, `content`, `tokens`, `reasoning`, `tool_calls`, `usage`, `cadence`, `rate_limit`, `fault`).
- `patch:` — Upstream response patching (`operations` RFC 6902 JSON Patch, `jsonpath`, `regex`, `headers`), optionally paired with `request:` transforms.
- `sse:` — Scripted Server-Sent Events playback (`events`, `retry`, `keep_alive`, `repeat`, `close_after`) or `upstream:` relay.
- `ws:` — Scripted WebSocket server (`subprotocol`, `echo`, `upstream`, `on_connect`, `on_message`).
- `network_error: true` — Simulate a dropped TCP connection (combines with `delay:`).

## Verb 3: `serve`

Mount a whole schema-backed backend in one entry at default priority `50` (so any hand-written mock at default priority `100` overrides a single operation cleanly):

```yaml
# Shorthand
- id: graphql-api
  match:
    POST: https://api.example.com/graphql
  serve: graphql

# Explicit with schema, behaviour, or inline MCP options
- id: rest-api
  match:
    url: https://api.example.com/v1
  serve:
    protocol: rest
    schema: orders.openapi.yaml
    behaviour:
      conditional: true
      soft_delete: true
      problem_json: true
      idempotency: true
      replica_lag: 2
      validate: strict

- id: ops-mcp
  match:
    url: /mcp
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

Every mock entry also accepts:

| Field | Default | Description |
|---|---|---|
| `id` | Required | Unique identifier (used by `verify()`, coverage reports, and `ferrimock check`) |
| `priority` | `100` (`50` for `serve:`) | Higher wins; ties break by insertion order, then `id` |
| `enabled` | `true` | Disable a mock without deleting it |
| `scope` | None | Isolate mocks to a named test scope |
| `vars` | None | Mock-level template variables (shadow collection and global `vars`) |
| `delay` | None | Fixed response delay (`"100ms"`, `"2s"`, `"500us"`) |
| `once` | `false` | Retire after 1 match (`times: 1` shorthand) |
| `times` | None | Retire after `N` matches (wait-free CAS with fallthrough refund) |
| `chaos` | Inherited | Per-mock chaos override |
| `when` / `states` | None | Read a state machine instance and pick a response per state |
| `fire` / `on_conflict` | None | Advance a state machine instance before responding (default conflict: `409`) |

## Variable Precedence

Template variables (`{{ vars.key }}`) merge from broadest to narrowest:

```text
global vars  <  collection vars  <  mock vars
```
