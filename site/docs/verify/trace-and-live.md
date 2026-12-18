# HAR Trace RV, Live Differential & Linearizability

Beyond offline static proofs, `ferrimock check` verifies **recorded browser/API HAR traces** (`--trace`), runs **bidirectional differential refinement against live servers** (`--against`), and checks **concurrent linearizability** under real contention (`--mode sandbox --concurrency <N>`).

## 1. Offline HAR Trace Runtime Verification (`--trace`)

Replay any HAR 1.2/1.3 recording from a browser, `ferridriver`, `ferrimock proxy`, or Playwright against your OpenAPI 3.0/3.1 specs, `machines:`, `world:`, `invariants:`, and built-in security/protocol monitors (`trace_rv.rs`):

```bash
ferrimock check ./mocks --trace session.har --openapi api.openapi.yaml
```

### Trace RV Diagnostics (`V060..V066` & `U066`)

| Code | Rule(s) | What It Detects |
|---|---|---|
| `V060` | `trace-har-parse-error`, `trace-openapi-request-violation`, `trace-openapi-response-violation` | Malformed HAR or recorded HTTP request/response violating the attached OpenAPI 3.0/3.1 contract |
| `V061` | `trace-machine-illegal-transition`, `trace-machine-empty-field-violation` | **`2xx`-only** machine trajectory tracking with automatic REST envelope unwrapping (`data`, `item`, `items`, `result`, `results`, etc.) — detects illegal state transitions or populated fields forbidden by `State.empty` |
| `V062` | `trace-cross-origin-secret-leak` | Secret, JWT, bearer token, or session cookie harvested from one origin leaks to another origin — detected **verbatim, URL-encoded, standard Base64, and URL-safe Base64**, with exact elapsed delta in counterexample steps |
| `V063` | `trace-retry-backoff-violation` | Client retries before `429`/`503` `Retry-After` elapses — supports both numeric delay-seconds and **RFC 9110 HTTP-date** headers (`IMF-fixdate` / RFC 2822) |
| `V064` | `trace-mcp-rpc-id-mismatch`, `trace-mcp-session-use-after-free` | Embedded MCP JSON-RPC exchanges reuse a `DELETE`d session or return mismatched JSON-RPC IDs; embedded AI SSE streams are also extracted and checked via `check_sse_stream` |
| `V065` | `trace-world-enum-drift`, `trace-world-lifecycle-drift`, `trace-world-nullability-drift` | Recorded live payloads drift from your `World` enums, entity lifecycles, or nullability assumptions |
| `V066` | `<invariant-id>` | Declarative `invariants:` (`precedes` + `within`, `never`, `always`, `eventually`, `after` + `forbid_until`) evaluated over parametric trace slices partitioned by `scope` |
| `U066` | `<invariant-id>` | Invariant declares `terminal:` states during `--trace` (deadlock-freedom requires static TEFSM verification) |

**Recursive-Descent Expression Parser:** Trace predicates for `V066` invariants are parsed by a full recursive-descent parser supporting nested parentheses, boolean operator precedence (`not` / `and` / `or`), comparisons, and quoted string literals containing operators (such as `"a and b"` or `"status == ok"`).

## 2. Live Differential Refinement (`--against <URL>`)

Compare your mocks and OpenAPI specs directly against a live local or staging server (`differential.rs`) using Tretmans `ioco`-inspired lockstep dual execution (binding concrete mock resource IDs and live server resource IDs in separate environments, including nested REST resources like `/orgs/{orgId}/projects/{projectId}`):

```bash
# Default SAFE mode: strictly read-only GET/HEAD/OPTIONS probes (never mutates state)
ferrimock check ./mocks --against http://127.0.0.1:8080 --openapi api.openapi.yaml --safe

# Opt-in SANDBOX mode: stateful CRUD fuzzing + LIFO cleanup + BOLA checks
ferrimock check ./mocks \
  --against http://127.0.0.1:8080 \
  --openapi api.openapi.yaml \
  --mode sandbox \
  --auth-a "Bearer tenant-a-token" \
  --auth-b "Bearer tenant-b-token" \
  --max-sequences 16 \
  --timeout-ms 5000
```

### Operational Safety Modes

- **`--safe` (default):** Strictly read-only. Runs availability (`V070`), OpenAPI response validation (`V071`), provider breaking drift (`V072`), stale mock drift (`V073`, `V079`), conditional `ETag`/`If-None-Match` checks (`V074`), and zero-LLM **Segura metamorphic relations** (`V078`). If `--concurrency > 1` is passed alongside `--safe`, mutating concurrency probes are **refused** and **`U080` (`concurrency-requires-sandbox`)** is emitted — live targets are never mutated in safe mode.
- **`--mode sandbox`:** Opt-in stateful verification. Executes dependency-ordered CRUD sequences with an unconditional **LIFO cleanup stack** deleting every created resource on exit, RESTler/Schemathesis-inspired `ResourceAvailability` / `UseAfterFree` (`V075`) and `NegativeDataRejection` / ST201 (`V076`) probes, `Idempotency-Key` replay checks (`V074`), and cross-tenant **BOLA** / unauthenticated **IgnoredAuth** probes (`V077`) when `--auth-a` and `--auth-b` are supplied.

### 6-Tier Differential Oracle (`V070..V079`, `U078`, `U080`)

| Tier | Code | Rule(s) | Meaning |
|---|---|---|---|
| 1 | `V070` | `live-availability` | Target unreachable, timed out, invalid UTF-8/JSON, or returned `5xx` |
| 2 | `V071` | `live-openapi-contract` | Live server response violated attached OpenAPI 3.0/3.1 contract |
| 3 | `V072` | `provider-breaking-drift` | Live server broke a contract satisfied by the mock (`error`) |
| 3 | `V073` / `V079` | `stale-mock-drift` / `stale-mock-value-drift` | Mock schema (`warning`) or representative semantic value types drifted behind the live server |
| 4 | `V074` | `protocol-etag-not-modified`, `protocol-stale-if-match`, `protocol-idempotency-mismatch` | Broken HTTP `ETag`/`If-None-Match` (`304`), stale `If-Match` (`412`), or `Idempotency-Key` replay semantics |
| 5 | `V075` | `resource-availability`, `use-after-free` | Created resource missing on immediate `GET` or deleted resource still accessible (`2xx`) |
| 5 | `V076` | `negative-data-rejection` | Server accepted invalid/malformed negative fuzz payload with `2xx` |
| 5 | `V077` | `cross-tenant-bola`, `ignored-auth` | Resource created by Tenant A (`--auth-a`) was readable by Tenant B (`--auth-b`) or unauthenticated (`2xx` instead of `401`/`403`/`404`) |
| 6 | `V078` | `metamorphic-read-idempotence`, `metamorphic-limit`, `metamorphic-filter-soundness`, `metamorphic-pagination-partition` | Violated zero-LLM Segura metamorphic relation |
| 6 | `U078` | `metamorphic-pagination-partition` | Unchecked when endpoint returned too few items or non-uniform pagination to verify partition cleanly |
| Guard | `U080` | `concurrency-requires-sandbox` | `--concurrency > 1` requested in `--safe` mode; mutating concurrent probes refused |

### Dependency-Preserving `ddmin` Counterexample Shrinking (`shrink.rs`)

When a multi-step stateful sequence fails in `--mode sandbox`, `ferrimock-verify` automatically minimizes the failing counterexample (disable with `--no-shrink`):

- **Dependency Closure:** Tracks `produces` and `consumes` variables on every `SymbolicStep` so delta debugging (`ddmin`) never drops a producer `POST` step while a surviving consumer `GET`/`PATCH`/`DELETE` still references its ID.
- **Structural Payload Shrinking:** Shrinks JSON bodies, query parameters, and headers down to a 1-minimal reproducing counterexample ready for `--export-repro curl|vitest|rust|har`.
- **Bounded Probe Budget:** Caps live replay probes at `DEFAULT_MAX_SHRINK_PROBES = 200` (configurable in Rust via `shrink_sequence_async_with_budget` / `shrink_json_value_with_budget` / `shrink_step_async_with_budget`) so shrinking never hammers a target server indefinitely.

## 3. Pure-Rust Concurrent Linearizability (`--mode sandbox --concurrency <N>`)

Pass `--mode sandbox --concurrency <N>` (with `N > 1`) to test whether concurrent API mutations satisfy **strict linearizability** (`linearizability.rs`):

```bash
ferrimock check ./mocks \
  --against http://127.0.0.1:8080 \
  --openapi api.openapi.yaml \
  --mode sandbox \
  --auth-a "Bearer tenant-a-token" \
  --concurrency 8
```

### Algorithm: WGL + *P*-Compositionality

- **Horn & Kroening (2015) *P*-Compositionality:** Partitions concurrent histories by `SequentialSpec::partition_key` (e.g., `(entity, id)` or `(endpoint, idempotency_key)`) so independent objects are checked separately.
- **Lowe (2017) Memoized Wing-Gong (WGL) / Porcupine:** Pure-Rust iterative DFS over an arena doubly-linked list (`O(1)` lift/unlift, zero per-step heap allocations) with a compact `u128` bitset memoization fast path (`m <= 128`) and `Vec<u64>` fallback.
- **OpenAPI- & Auth-Aware HTTP Driver:** `run_concurrent_protocol_checks_with_context` discovers real target endpoints from attached OpenAPI tables, synthesizes valid JSON bodies via `schema_witness::generate_witness`, and attaches `--auth-a`.
- **Built-In `ddmin` Conflict Minimizer + ASCII Timeline:** Shrinks a failing concurrent partition to the minimal conflicting subset of operations and renders `counterexample.timeline_ascii`, printed directly by `CheckReport::render_text()`.

### Linearizability Diagnostic Codes (`V080..V082` & `U080..U082`)

| Violated | Unchecked | Rule | Concurrent Race Checked |
|---|---|---|---|
| `V080` | `U080` | `cas-linearizability` | Concurrent `If-Match` / `ETag` optimistic compare-and-swap updates (also emits `U080` `concurrency-requires-sandbox` if attempted in `--safe` mode) |
| `V081` | `U081` | `idempotency-linearizability` | Concurrent `POST` requests sharing the same `Idempotency-Key` |
| `V082` | `U082` | `crud-linearizability` | Concurrent CRUD read / write / delete histories |

### All 6 Built-In `SequentialSpec` Implementations (Rust Library)

The `ferrimock_verify::linearizability` module exports 6 ready-to-use `SequentialSpec` implementations for custom concurrent tests:

1. **`CrudSpec`** — Create / Read / Update / Delete single-key linearizability.
2. **`IdempotencySpec`** — `Idempotency-Key` exactly-once creation & identical replay semantics.
3. **`OptimisticCasSpec`** — `ETag` / `If-Match` optimistic compare-and-swap mutual exclusion.
4. **`BoundedStalenessSpec<S>`** — Wraps any `SequentialSpec` to verify bounded-staleness / eventual-consistency windows.
5. **`PaginationSpec`** — Snapshot consistency across concurrent cursor/page reads.
6. **`McpSessionSpec`** — Concurrent MCP session lifecycle (`initialize`, tool calls, `DELETE` invalidation).

### Example ASCII Conflict Timeline (`render_text()`)

```text
    timeline:
      partition: /orders/ord_1 (minimal conflicting ops: [1, 2])
      client 0 |--- op#1 PATCH If-Match:"v1" -> 200 (v2) ---|
      client 1   |--- op#2 PATCH If-Match:"v1" -> 200 (v2) ---|
```

## Node/Bun Programmatic API

```ts
import { services } from "ferrimock";

// 1. Offline HAR trace verification
const traceReport = await services.check({
  dir: "./mocks",
  trace: "./session.har",
  openapi: ["./api.openapi.yaml"],
});

// 2. Live differential + concurrent linearizability (sandbox mode)
const liveReport = await services.checkAgainst({
  targetUrl: "http://127.0.0.1:8080",
  dir: "./mocks",
  openapi: ["./api.openapi.yaml"],
  mode: "sandbox",
  authA: "Bearer tenant-a-token",
  authB: "Bearer tenant-b-token",
  concurrency: 8,
  shrink: true,
  includeText: true,
});
```
