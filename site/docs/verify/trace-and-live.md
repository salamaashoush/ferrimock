# HAR Trace RV, Live Differential & Linearizability

Beyond offline static proofs, `ferrimock check` verifies **recorded browser/API HAR traces** (`--trace`), runs **bidirectional differential refinement against live servers** (`--against`), and checks **concurrent linearizability** under real contention (`--concurrency`).

## 1. Offline HAR Trace Runtime Verification (`--trace`)

Replay any HAR 1.2/1.3 recording from a browser, `ferridriver`, `ferrimock proxy`, or Playwright against your OpenAPI specs, `machines:`, `world:`, and security taint monitors:

```bash
ferrimock check ./mocks --trace session.har --openapi api.openapi.yaml
```

### Trace RV Diagnostics (`V060..V065`)

| Code | Rule(s) | What It Detects |
|---|---|---|
| `V060` | `trace-openapi-request-violation`, `trace-openapi-response-violation` | Recorded requests or responses violate the attached OpenAPI 3.0/3.1 contract |
| `V061` | `trace-machine-illegal-transition`, `trace-machine-empty-field-violation` | Observed API trajectory violates a declared `machines:` transition graph or carries a field listed in `State.empty` |
| `V062` | `trace-cross-origin-secret-leak` | Secret, JWT, bearer token, or session cookie from one origin leaks to another origin — detected verbatim, URL-encoded, **and Base64-encoded** |
| `V063` | `trace-retry-backoff-violation` | Client ignores HTTP `429`/`503` `Retry-After` headers or executes retry storms |
| `V064` | `trace-mcp-rpc-id-mismatch`, `trace-mcp-session-use-after-free` | Embedded MCP JSON-RPC exchanges reuse a `DELETE`d session or return mismatched JSON-RPC IDs |
| `V065` | `trace-world-enum-drift`, `trace-world-lifecycle-drift`, `trace-world-nullability-drift` | Live recorded data drifts from your `World` enums, lifecycles, or nullability assumptions |

Embedded SSE and MCP frames inside HAR recordings are parsed and verified automatically.

## 2. Live Differential Refinement (`--against <URL>`)

Compare your mocks and OpenAPI specs directly against a live staging or local server — catching both **provider regressions** (real API broke the contract) and **stale mocks** (your mocks drifted away from reality):

```bash
# Default SAFE mode: strictly read-only GET/HEAD/OPTIONS probes (never mutates state)
ferrimock check ./mocks --against http://127.0.0.1:8080 --openapi api.openapi.yaml --safe

# Opt-in SANDBOX mode: stateful CRUD fuzzing + LIFO resource cleanup + BOLA checks
ferrimock check ./mocks \
  --against http://127.0.0.1:8080 \
  --openapi api.openapi.yaml \
  --mode sandbox \
  --auth-a "Bearer tenant-a-token" \
  --auth-b "Bearer tenant-b-token" \
  --max-sequences 16
```

### Safety Modes
- **`--safe` (default):** Strictly read-only. Runs availability checks (`V070`), OpenAPI response contract checks (`V071`), provider breaking drift (`V072`), stale mock drift (`V073`, `V079`), `ETag` conditional checks (`V074`), and zero-LLM **Segura metamorphic relations** (`V078`: read idempotence, limit bounds, filter soundness, pagination partition).
- **`--mode sandbox`:** Opt-in stateful verification. Executes dependency-ordered CRUD sequences with automatic **LIFO cleanup** of created resources, RESTler/Schemathesis-inspired negative data & use-after-free checks (`V075`, `V076`), `Idempotency-Key` replay verification (`V074`), and cross-tenant BOLA checks when `--auth-a` and `--auth-b` are provided.

### Automatic `ddmin` Counterexample Shrinking

When a multi-step stateful sequence fails in `--mode sandbox`, `ferrimock-verify` automatically runs **delta debugging (`ddmin`)** (disable with `--no-shrink`) to minimize both the request sequence and JSON payloads down to the smallest reproducing counterexample — ready for `--export-repro curl|vitest|rust|har`.

### Differential Diagnostic Codes (`V070..V079`)

| Code | Rule(s) | Meaning |
|---|---|---|
| `V070` | `live-availability` | Target endpoint unreachable or returned `5xx` |
| `V071` | `live-openapi-contract` | Live response violates OpenAPI schema |
| `V072` | `provider-breaking-drift` | Live server broke a contract satisfied by the mock |
| `V073` / `V079` | `stale-mock-drift` / `stale-mock-value-drift` | Mock schema or representative values drifted behind the live server |
| `V074` | `protocol-etag-not-modified`, `protocol-stale-if-match`, `protocol-idempotency-mismatch` | Broken HTTP `ETag`/`If-Match`/`Idempotency-Key` semantics |
| `V075` | `resource-availability`, `use-after-free` | Created resource missing or deleted resource still accessible |
| `V076` | `negative-data-rejection` | Server accepted malformed/invalid negative fuzz payload with `2xx` |
| `V077` | `concurrency-requires-sandbox` | `--concurrency` requested without `--mode sandbox` |
| `V078` | `metamorphic-*` | Violated Segura metamorphic relation (filter soundness, limit, pagination partition, read idempotence) |

## 3. Pure-Rust Linearizability (`--concurrency N`)

Pass `--mode sandbox --concurrency <N>` to test whether your API's concurrent operations satisfy **strict linearizability** using a pure-Rust **Wing-Gong-Lowe (WGL)** search accelerated with **P-compositionality** (partitioning independent keys into per-object linearizability checks):

```bash
ferrimock check ./mocks \
  --against http://127.0.0.1:8080 \
  --openapi api.openapi.yaml \
  --mode sandbox \
  --concurrency 8
```

| Code | Rule | Concurrent Race Checked |
|---|---|---|
| `V080` | `cas-linearizability` | Concurrent `If-Match` / `ETag` optimistic compare-and-swap updates |
| `V081` | `idempotency-linearizability` | Concurrent `POST` requests sharing the same `Idempotency-Key` |
| `V082` | `crud-linearizability` | Concurrent CRUD read / write / delete histories |

The `ferrimock_verify::linearizability` library module provides 6 built-in `SequentialSpec` implementations — `OptimisticCasSpec`, `IdempotencySpec`, `CrudSpec`, `PaginationSpec`, `McpSessionSpec`, and `BoundedStalenessSpec` — and renders **ASCII execution timelines** (`counterexample.timeline_ascii`) showing exact overlapping invocation/response intervals whenever a history is non-linearizable.
