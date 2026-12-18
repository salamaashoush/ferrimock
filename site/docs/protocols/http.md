# HTTP, SSE & WebSockets

`ferrimock` routes HTTP, Server-Sent Events (SSE), and WebSocket traffic through a single compiled, wait-free routing snapshot published via `arc_swap::ArcSwap`.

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

1. **Tier 1 (`exact_path` / `exact_line`):** `O(1)` hash lookup keyed by `(normalized_host, exact_path)` or `(normalized_host, exact_path, query)` (and host-agnostic `""`). Conditional mocks carrying header, query, body, GraphQL, MCP, or AI matchers remain inside Tier 1 — adding a conditional mock never disables `O(1)` lookup for the registry.
2. **Tier 2 (`radix_any_host` / `radix_by_host`):** `O(path-len)` `matchit` radix router for `:param` and `{param}` routes with single-pass capture extraction and zero regex execution on the hot path.
3. **Tier 3 (`dynamic`):** Precedence-ordered fallback for `Regex`, `Glob`, `Prefix`, `Suffix`, `HrefRegex`, and wildcard/regex host matchers, early-terminating as soon as `candidate.precedence >= best_match_precedence`.

## `HostMatcher` Variants

Host matching is first-class so multi-origin recordings and absolute URLs resolve in `O(1)` without falling into the conditional-header slow path.

| Variant | YAML / Pattern Example | Behavior |
|---|---|---|
| `Exact` | `host: "api.stripe.com"` or `url: "https://api.stripe.com/v1/charges"` | Case-insensitive, strips trailing dot and default `:80`/`:443` |
| `ExactOrigin` | Produced by HAR `UrlMatchingMode::FullOrigin` | Preserves scheme (`http`/`https`/`ws`/`wss`) and explicit ports verbatim |
| `Wildcard` | `host: "*.stripe.com"` | Matches subdomains (`api.stripe.com`, `v2.api.stripe.com`) |
| `Regex` | `host: "~^api-[0-9]+\\.example\\.com$"` | Regex matched against normalized host |
| `AnyOf` | Multiple absolute `urls:` with distinct hosts | Matches if any contained `HostMatcher` matches |

## Headers, Query & Body Matching

Headers and query parameters use compact inline syntax:

| Syntax | Meaning | Example |
|---|---|---|
| `"value"` | Exact match | `accept: "application/json"` |
| `"~pattern"` | Regular expression | `authorization: "~^Bearer .+"` |
| `"?"` | Must be present | `x-request-id: "?"` |
| `"!"` | Must be absent | `x-debug: "!"` |

Body matchers auto-detect mode by key prefix inside `match.body`:

```yaml
- id: create-express-order
  match:
    POST: /api/orders
    headers:
      x-tenant: "?"
      x-internal: "!"
    query:
      dry_run: "false"
      region: "~^(us|eu)-"
    body:
      "$.shipping.tier": "express"    # $ = JSONPath
      "$.items[0].qty": 2
      "~\"priority\":\\s*\"high\"": true  # ~ = regex on raw body
      "@urgent": true                 # @ = substring contains
  response:
    status: 201
    json:
      accepted: true
```

## PatchUpstream Mode (`request:` & `patch:`)

Instead of replacing an upstream response completely, a mock can forward the request to a real upstream (via `ferrimock proxy`, `ferridriver`, `ferricheck`, or `@ferrimock/playwright`) while transforming the outgoing request and/or patching the incoming response:

```yaml
- id: inject-feature-flag
  match: "GET /api/config"
  request:
    headers:
      set:
        x-preview: "enabled"
  patch:
    operations:
      - op: replace
        path: /flags/newCheckout
        value: true
    jsonpath:
      "$.environment": "staging-override"
    regex:
      - pattern: "prod\\.example\\.com"
        replacement: "staging.example.com"
    headers:
      set:
        x-patched-by: ferrimock
      remove:
        - x-powered-by
```

`patch:` supports RFC 6902 JSON Patch `operations`, simpler `jsonpath` overrides, `regex` replacements, and `headers` (`set` / `remove`). You can combine `delay:` with `patch:` or use `delay:` alone for pure passthrough latency injection.

## Server-Sent Events (`sse:`)

Declare scripted SSE streams with per-event delays, `id:`, `event:`, `retry:`, keep-alive comment pings, repetition, and Tera `data_template` rendering — or relay a real SSE endpoint via `upstream:`:

```yaml
- id: job-progress-stream
  match: "GET /api/jobs/:id/events"
  sse:
    retry: 3000
    keep_alive: "15s"
    repeat: 1           # integer, "forever", or true
    close_after: true
    events:
      - event: started
        id: "1"
        data:
          jobId: "pending"
      - event: progress
        id: "2"
        delay: "200ms"
        data_template: '{"jobId":"{{ captures.id }}","pct":50}'
      - event: done
        id: "3"
        delay: "200ms"
        data_template: '{"jobId":"{{ captures.id }}","pct":100}'
```

To relay a live upstream stream verbatim:

```yaml
- id: relay-live-sse
  match: "GET /api/live-feed"
  sse:
    upstream: "https://events.example.com/feed"
```

## WebSockets (`ws:`)

Define connect-time actions and first-match-wins message rules declaratively with `ws:`:

```yaml
- id: notifications-ws
  match: "GET /ws/notifications"
  ws:
    subprotocol: "v1.notifications"
    echo: false
    on_connect:
      - send:
          type: welcome
          version: 1
    on_message:
      - match:
          jsonpath:
            "$.type": "ping"
        actions:
          - delay: "20ms"
          - send:
              type: pong
      - match:
          contains: "subscribe"
        actions:
          - send_template: '{"type":"subscribed","ts":"{{ now() }}"}'
```

In Node/Bun and Playwright, `ferrimock` also supports MSW's programmatic `ws.link(url)` and `sse(url, resolver)` APIs (see [Node.js & Bun SDK](/sdk/node) and [Playwright Adapter](/sdk/playwright)).
