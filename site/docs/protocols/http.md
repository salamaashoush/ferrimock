# HTTP, SSE & WebSockets

`ferrimock` routes HTTP, Server-Sent Events (SSE), and WebSocket traffic through a compiled, wait-free routing snapshot published via `arc_swap::ArcSwap`.

## Wait-Free 3-Tier Routing Architecture

Every enabled mock receives a dense `precedence: u32` index (`0..N`) computed from exact registry ordering (`priority` descending, `insertion_seq` ascending, `id` ascending). Inside each of the 8 method buckets (`GET`, `POST`, `PUT`, `DELETE`, `PATCH`, `HEAD`, `OPTIONS`, `OTHER`), readers execute a single `ArcSwap::load()` with zero mutexes:

```mermaid
flowchart LR
  Req["Incoming HTTP Request"] --> Snap["ArcSwap::load() (Wait-Free)"]
  Snap --> Bucket["Method Bucket (0..8)"]
  Bucket --> T1["Tier 1: ExactLine / ExactPath Hash O(1)"]
  T1 --> T2["Tier 2: matchit Radix Tree (:id / {id})"]
  T2 --> T3["Tier 3: Dynamic (RegexSet / GlobSet / Wildcard Host)"]
  T3 --> Best["Lowest precedence index wins"]
```

1. **Tier 1 (`exact_line` / `exact_path`):** `O(1)` hash lookup keyed by `(normalized_host, exact_path, query)` or `(normalized_host, exact_path)` (plus host-agnostic `""`). Conditional mocks carrying header, query, body, GraphQL, MCP, or AI matchers stay inside Tier 1 — adding conditional mocks never disables `O(1)` lookup for the registry.
2. **Tier 2 (`radix_by_host` / `radix_any_host`):** `O(path-len)` `matchit` radix router for `:param` and `{param}` routes with single-pass capture extraction and zero regex execution on the hot path.
3. **Tier 3 (`dynamic`):** Precedence-ordered fallback for `Regex`, `Glob`, `Prefix`, `Suffix`, `HrefRegex`, and wildcard/regex host matchers, early-terminating as soon as `candidate.precedence >= best_match_precedence`.

## `HostMatcher` Variants

Host matching is first-class so multi-origin recordings and absolute URLs resolve in `O(1)` without falling into the conditional-header slow path.

| Variant | YAML / Pattern Example | Behavior |
|---|---|---|
| `Exact` | `host: "api.stripe.com"` or `url: "https://api.stripe.com/v1/charges"` | Case-insensitive, strips trailing dot and default `:80` / `:443` |
| `ExactOrigin` | Produced by HAR `UrlMatchingMode::FullOrigin` | Preserves scheme (`http`/`https`/`ws`/`wss`) and explicit ports verbatim |
| `Wildcard` | `host: "*.stripe.com"` | Matches subdomains (`api.stripe.com`, `v2.api.stripe.com`) |
| `Regex` | `host: "~^api-[0-9]+\\.example\\.com$"` | Regex matched against normalized host |
| `AnyOf` | Multiple absolute `urls:` with distinct hosts | Matches if any contained `HostMatcher` matches |

## Headers, Query & Body Matching

Headers and query parameters share one compact inline syntax:

| Syntax | Meaning | Example |
|---|---|---|
| `"value"` | Exact match | `accept: "application/json"` |
| `"~pattern"` | Regular expression | `authorization: "~^Bearer .+"` |
| `"?"` | Must be present | `x-request-id: "?"` |
| `"!"` | Must be absent | `x-debug: "!"` |

Body matchers auto-detect mode by key prefix inside `match.body` — and also accept explicit `json_path`, `regex`, and `contains` (string or string array) keys. When multiple keys are present, `ferrimock` combines them into **`BodyMatcher::All`** (every predicate must match):

```yaml
  - id: create-express-order
    match:
      method: POST
      url: /api/orders
      headers:
        x-tenant: "?"
        x-internal: "!"
      query:
        dry_run: "false"
        region: "~^(us|eu)-"
      body:
        "$.shipping.tier": "express"     # $ = JSONPath
        "$.items[0].qty": 2              # combined with All (logical AND)
        "~\"priority\":\\s*\"high\"": true # ~ = regex on raw body
        "@urgent": true                  # @ = substring contains
    response:
      status: 201
      json:
        accepted: true
```

## Changing a Real Server

Instead of replacing an upstream response completely, a mock can forward the request to a real upstream (via `ferrimock proxy`, `ferridriver`, `ferricheck`, or `@ferrimock/playwright`) while transforming the outgoing request (`request:`) and/or patching the incoming response (`patch:`):

```yaml
  - id: canary-feature-flag
    match: "GET /api/users/:id/config"
    request:
      timeout: "10s"
      forward_to: "https://staging.example.com"
      rewrite_path: "/v2/users/{{ captures.id }}/config"
      headers:
        add:
          x-preview: "enabled"
          x-trace-source: "ferrimock"
        remove:
          - x-real-ip
      query:
        add:
          debug: "true"
        remove:
          - sensitive_key
      body:
        jsonpath:
          "$.metadata.proxied": true
    patch:
      operations:                                 # RFC 6902 JSON Patch
        - op: replace
          path: /flags/newCheckout
          value: true
      jsonpath:
        "$.environment": "staging-override"
      regex:
        - pattern: "prod\\.example\\.com"
          replacement: "staging.example.com"
      headers:
        add:
          x-patched-by: ferrimock
        remove:
          - x-powered-by
    delay: "20ms"
```

- Patch string values support Tera templates with both request variables (`captures`, `query`, `headers`, `vars`) and upstream response context (`response.status`, `response.headers`, `response.body_json`).
- Setting `delay:` alone (without `response:`, `patch:`, or `request:`) forwards transparently with injected latency.

## In Pieces

`stream` sends a body piece by piece, with time between them. A piece has a `delay` and one of `text`, `json`, `template` or `base64`. JSON gets a line break after it, which makes `application/x-ndjson`:

```yaml
  - id: export
    match: GET /export
    response:
      headers: { content-type: application/x-ndjson }
      stream:
        - json: { row: 1 }
        - { delay: 250ms, json: { row: 2 } }
        - { delay: 250ms, template: '{"row":3,"by":"{{ query.by }}"}' }
```

## Server-Sent Events

Declare scripted SSE streams with per-event delays, `id:`, `event:`, `retry:`, keep-alive comment pings, repetition (`integer`, `"forever"`, or `true`), and a `template` in place of `data` — or relay a live SSE endpoint via `upstream:`:

```yaml
  - id: job-progress-stream
    match: "GET /api/jobs/:id/events"
    response:
      sse:
        retry: 3000
        keep_alive: "15s"
        repeat: 1
        close_after: true
        events:
          - event: started
            id: "1"
            data:
              jobId: "pending"
          - event: progress
            id: "2"
            delay: "200ms"
            template: '{"jobId":"{{ captures.id }}","pct":50}'
          - event: done
            id: "3"
            delay: "200ms"
            template: '{"jobId":"{{ captures.id }}","pct":100}'
```

To relay a live upstream stream verbatim:

```yaml
  - id: relay-live-sse
    match: "GET /api/live-feed"
    response:
      sse:
        upstream: "https://events.example.com/feed"
```

## WebSockets

Define connect-time actions (`on_connect`) and first-match-wins message rules (`on_message`) declaratively with `ws:`:

- **Message selectors (`match:`):** exactly one of `exact`, `regex`, `json_path` (optionally refined by `equals`), `binary_base64`, `binary_prefix_base64`, or `any: true`.
- **Actions (`actions:` / `on_connect:`):** `"echo"`, `"forward"` (requires `upstream:`), `{ send: ... }`, `{ template: "..." }`, `{ binary: "<base64>" }`, `{ delay: "20ms" }`, or `{ close: { code: 1000, reason: "done" } }`.

```yaml
  - id: notifications-ws
    match: "GET /ws/notifications"
    response:
      ws:
        subprotocol: "v1.notifications"
        echo: false
        on_connect:
          - send:
              type: welcome
              version: 1
        on_message:
          - match:
              json_path: "$.type"
              equals: "ping"
            actions:
              - delay: "20ms"
              - send:
                  type: pong
          - match:
              regex: "subscribe"
            actions:
              - template: '{"type":"subscribed","ts":"{{ now() }}"}'
          - match:
              exact: "bye"
            actions:
              - close:
                  code: 1000
                  reason: "client disconnect"
```

In Node/Bun and Playwright, `ferrimock` also supports MSW's programmatic `ws.link(url)` and `sse(url, resolver)` APIs (see [Node.js & Bun SDK](/sdk/node) and [Playwright Adapter](/sdk/playwright)).

## Scopes & Test Isolation

Group mocks under a named `scope:` so parallel or sequential tests can create and tear down isolated mocks as a unit:

```yaml
- id: billing-override
  scope: checkout-test-42
  priority: 150
  match: "POST /api/charge"
  response:
    status: 402
    json: { error: "card_declined" }
```

- **Rust (`ScopeManager`):** `create_scope(id, ttl)` supports automatic TTL expiry (`cleanup_expired()`) and unit deletion.
- **Management API (`api` feature):** delete all mocks in a scope with `DELETE /__ferrimock/mocks?scope=checkout-test-42`.

## Runtime Diagnostics (`explain`, `verify`, `coverage`, `unmatched`, `suggestions`)

Every matching criterion uses the exact same predicates in diagnostics as on the hot path, so explanations never disagree with real routing:

| Diagnostic | CLI / HTTP API | JS / Rust | Purpose |
|---|---|---|---|
| **Explain** | `ferrimock test /api/users/42 --explain` or `POST /__ferrimock/inspect` | `server.explain(req)` / `matcher.explain(&req)` | Lists every mock evaluated, each criterion's expected vs actual value, and ranked near misses |
| **Verify** | `GET /__ferrimock/calls/{id}?times=2` (`at_least`, `at_most`, `never=true`; returns `409` on mismatch) | `server.verify(id, 2)` / `registry.verify(id, Expected::Exactly(2))` | Assert exact, min, max, or zero invocations |
| **Coverage** | `GET /__ferrimock/coverage` (standalone: `/__mock/coverage`) | `server.coverage()` / `registry.coverage()` | Reports `served` vs `unused` mocks and `percentCovered` |
| **Unmatched** | `GET` / `DELETE /__ferrimock/unmatched` | `server.unmatched()` / `registry.unmatched_requests()` | Records every request that matched no mock |
| **Suggestions** | `GET /__ferrimock/suggestions` (standalone: `/__mock/suggestions`) | `server.suggestions()` / `engine::suggest(...)` | Proposes minimal pattern widenings that recover missed requests |
