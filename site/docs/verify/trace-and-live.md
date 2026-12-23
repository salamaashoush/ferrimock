# Recordings & Live Servers

`ferrimock check` can also look at traffic. These are tests: they find real problems and cannot show that there are none.

- `check trace <HAR>` checks a recording from a browser or proxy.
- `check live <URL>` compares a running API with your mocks and its spec.
- `check live <URL> --sandbox --concurrency <N>` looks for lost updates and duplicate creations under load.

To check that an API follows a workflow, use [`check conform`](/verify/conformance) instead.

## Recordings (`check trace`)

Replay any HAR 1.2/1.3 recording from a browser, `ferridriver`, `ferrimock proxy`, or Playwright against your OpenAPI 3.0/3.1 specs, `machines:`, `world:`, `invariants:`, and built-in security/protocol monitors:

```bash
ferrimock check trace session.har ./mocks --openapi api.openapi.yaml
```

A trace check is a test on one recording. A clean result means that no violation was observed; it counts under `sampled_ok`, never under `proved`, and says nothing about requests that were not recorded.

### Trace RV Diagnostics (`V060..V066` & `U060..U066`)

| Code | Rule(s) | What It Detects |
|---|---|---|
| `V060` | `trace-har-parse-error`, `trace-openapi-request-violation`, `trace-openapi-response-violation` | Malformed HAR, or a recorded request/response violating the attached OpenAPI 3.0/3.1 contract. Paths are matched under the document's `servers` base path and without it; base64 bodies are decoded |
| `V061` | `trace-machine-illegal-transition`, `trace-machine-undeclared-state`, `trace-machine-empty-field-violation` | An instance made a move its machine does not declare, was seen in a state the machine does not have, or carried a field that `State.empty` forbids. Moves come from `fire:` routes and from the state in `2xx` payloads (REST envelopes are unwrapped); `after:` timers are taken into account |
| `V062` | `trace-cross-origin-secret-leak` | Secret, JWT, bearer token, or session cookie of one origin sent to another, **verbatim, URL-encoded, standard Base64, or URL-safe Base64**. Fields such as `accessToken`, `refresh_token`, `apiKey` and `password` count in any spelling; one that is only called `token` counts when it comes from a login, has `expiresIn` or `tokenType` beside it, or is used as a credential. An issued token may be presented in `Authorization` to the first API it is used at, and credential headers may stay within one site |
| `V063` | `trace-retry-backoff-violation` | The same request (method, URL, body) was repeated before the `Retry-After` of a `429`, `503` or `529` had passed, measured from the end of that response. Delay-seconds and **RFC 9110 HTTP-date** are supported. Without the header, repeating a `429`/`529` within 500ms is a warning |
| `V064` | `trace-mcp-rpc-id-mismatch`, `trace-mcp-session-use-after-free`, `ai-*` | MCP exchanges that reuse a `DELETE`d session or answer with another JSON-RPC id; embedded AI SSE streams are checked like `ferrimock check ai`, with the tools of the recorded request |
| `V065` | `trace-world-enum-drift`, `trace-world-lifecycle-drift`, `trace-world-nullability-drift` | Recorded live payloads drift from your `World` enums, entity lifecycles, or nullability assumptions |
| `V066` | `<invariant-id>` | A declared invariant (`precedes`, `never`, `always`, `eventually`, `after` + `forbid_until`) was broken |
| `V066` | `invalid-invariant` | The invariant can never fail as written: unknown machine, state, event, tool, method or field, a predicate that does not parse, or a duration that is none |
| `U060`, `U061` | `trace-openapi-unmatched`, `trace-openapi-body-not-recorded`, `trace-har-timestamps`, `trace-har-opaque-body`, `trace-machine-undecided` | Recorded traffic that could not be checked, and why |
| `U066` | `<invariant-id>` | The recording does not decide the invariant: nothing triggers it, its deadline lies beyond the end, requests overlap, a scope key is missing, or it declares `terminal:` states, which need the static check |

### How Invariants Are Read

- **Time.** An exchange lasts from its request to the end of its response (HAR `time`). `B` follows `A` only if `B` was sent after the response of `A` had arrived. Overlapping exchanges are unordered, and a verdict that depends on their order is `unchecked`.
- **Finite traces.** `never`, `always`, `precedes` and `forbid_until` are violated by what was seen, or not violated in this recording. `eventually` is violated only if its `within` deadline passed inside the recording; until then it is undecided.
- **Machines.** A rule with `machine:` is evaluated per instance over the states and events of that machine, as the static checker does. Without `machine:`, a rule about states or events binds to the only declared machine. An instance that first appears in the initial state, or is created with `201`, is taken to have no earlier history; for any other the missing history is `unchecked`. The recording is taken to show every move, so a state that changed between two sightings took one declared move plus timers.
- **Scope.** A `scope:` key is looked up in the path parameters of the routes the rule names, in the segment after the collection (`order_id` in `/orders/42/pay`), in the JSON bodies, and in the query. Events without it are never lumped together.
- **`on:`** selects the constrained event: the forbidden one, the `target` of `precedes`, the `trigger` of `eventually`, the `event` of `forbid_until`. What it is measured against may happen on any route.

**Predicates** for rules that are not bound to a machine support parentheses, `not` / `and` / `or` (or `!`, `&&`, `||`), comparisons, `in [...]`, `is defined`, `METHOD /path`, status codes, MCP methods and tool names, and quoted strings containing operators. A comparison on a field an event does not have is undefined: it neither satisfies nor breaks a rule. An unprefixed field that no message has is reported as a typo; write `resp.<field>` or `req.<field>` for one that is merely absent. Durations are whole numbers with `us`, `ms`, `s`, `m`, `h` or `d`.

## Live Servers (`check live`)

Compare your mocks and OpenAPI specs with a live local or staging server. Each request goes to the mock and to the server, with separate resource IDs on each side:

```bash
# Sends nothing but GET
ferrimock check live http://127.0.0.1:8080 ./mocks --openapi api.openapi.yaml

# Also creates, updates and deletes resources of its own
ferrimock check live http://127.0.0.1:8080 ./mocks \
  --openapi api.openapi.yaml \
  --sandbox \
  --auth "Bearer tenant-a-token" \
  --other-auth "Bearer tenant-b-token"
```

Live checks sample behaviour. A check that saw no violation is counted in `sampled_ok`, never in `proved`: it says something about the requests that were sent, not about the ones that were not. A run that could check nothing fails with `E001`.

### Operational Safety Modes

- **By default** it sends only `GET`. IDs found in collections are used to read single items and nested collections, whatever the path parameter is called. Runs availability (`V070`), OpenAPI response validation (`V071`), provider breaking drift (`V072`), stale mock drift (`V073`, `V079`), `If-None-Match` checks (`V074`), and metamorphic relations (`V078`). `--concurrency` needs `--sandbox`.
- **`--sandbox`** adds one stateful sequence per collection (list, create, read, update, read, delete, read), then the checks below. Request bodies are generated from the schema and validated against it before they are sent.

Sandbox mode only updates or deletes a resource it created itself. A `POST` counts as a creation when the item was not listed before and the server answered `201` or echoed values unique to this run. Everything created is deleted again, newest first. A failed `DELETE` is reported as `V083` with the paths left behind, and `U083` lists resources the API offers no way to delete or that could not be identified. A run that is killed part-way does not clean up.

`--max-sequences` limits the number of sequences. Every collection gets one before any gets another with new values (at most three), and collections that get none are named in `U070`.

### Differential Oracle (`V070..V079`, `V083`)

| Tier | Code | Rule(s) | Meaning |
|---|---|---|---|
| 1 | `V070` | `live-availability` | Target unreachable, timed out, returned `5xx`, or declared JSON and sent something else |
| 2 | `V071` | `live-openapi-contract` | Live response violated the attached OpenAPI 3.0/3.1 contract |
| 3 | `V072` | `provider-breaking-drift` | Live server broke a contract satisfied by the mock (`error`). A missing optional field or a `null` the schema allows is not drift |
| 3 | `V073` / `V079` | `stale-mock-drift` / `stale-mock-value-drift` | Mock schema (`warning`) or representative values (`info`) drifted behind the live server |
| 4 | `V074` | `protocol-etag-not-modified`, `protocol-stale-if-match` | `If-None-Match` with the current tag not answered `304`, or a stale `If-Match` accepted |
| 4 | `V074` | `protocol-idempotency-replay`, `protocol-idempotency-mismatch` | A replayed key created a second resource, or a reused key accepted another payload. Checked only for operations that declare an idempotency header |
| 5 | `V075` | `resource-availability`, `lost-update`, `use-after-free` | A created resource is not readable, an acknowledged update is not visible, or a deleted resource still is |
| 5 | `V076` | `negative-data-rejection` | A body the schema rules out was accepted, or crashed the server |
| 5 | `V077` | `cross-tenant-bola`, `ignored-auth` | Tenant B or an anonymous caller could read, update or delete what tenant A created. Tenant A reads it first as a control, and a write only counts if tenant A sees its effect |
| 6 | `V078` | `metamorphic-read-idempotence`, `metamorphic-limit`, `metamorphic-filter-soundness`, `metamorphic-pagination-partition` | A relation between responses was violated twice in a row |
| - | `V083` | `sandbox-cleanup-incomplete` | Resources created by the run could not be deleted (`warning`) |

What was not checked is reported as well: `U070` (operations not exercised, with the reason), `U075` (sandbox checks that could not run on a collection), `U077` (authorization not checked, for example without a `GET` for single items), `U078` (relation not applicable, or violated once without reproducing), `U080` (concurrency refused in safe mode) and `U083`. Add `--strict` to fail on them.

### Shortening Counterexamples

When a sequence or an invalid body triggers a violation, it is minimized by re-running candidates against the server (disable with `--no-shrink`):

- **Dependency Closure:** `ddmin` never drops a producer `POST` step while a surviving consumer still references its ID.
- **Structural Payload Shrinking:** Shrinks JSON bodies, query parameters, and headers.
- **Bounded Probe Budget:** At most `DEFAULT_MAX_SHRINK_PROBES = 200` replays, so the result is minimal only as far as the budget allows.

A counterexample is marked `self-verified` only when the violation happened again on re-execution. Otherwise the original recording is shown.

## Concurrency (`--sandbox --concurrency <N>`)

Pass `--sandbox --concurrency <N>` (with `N > 1`) to look for races in concurrent API mutations:

```bash
ferrimock check live http://127.0.0.1:8080 ./mocks \
  --openapi api.openapi.yaml \
  --sandbox \
  --concurrency 8
```

This samples schedules. The checker decides exactly whether a recorded history is linearizable, but the driver only records the interleavings that happened to occur. A violation is real; a clean run does not show that the server has no race. The narrower the race window, the more likely it is missed.

### What the driver does

- Tests each law on every collection in which it can create an item, up to `--max-sequences` collections. The rest are named in `U080..U082` with the reason.
- Runs four rounds per law and collection with different start offsets. Reads between and after the rounds catch dropped writes and stale reads. At most eight CRUD writes overlap.
- Compares every field that can be written and read back.
- Treats a timeout, a broken connection or a `5xx` other than `503` as an unknown outcome: the operation may have taken effect at any later time, or never. `408`, `409`, `423`, `425`, `428`, `429` and `503` count as refused without effect.
- Needs strong `ETag`s for the CAS law and a declared idempotency header for the idempotency law.

### Algorithm: WGL + *P*-Compositionality

- **Horn & Kroening (2015) *P*-Compositionality:** Partitions histories by `SequentialSpec::partition_key`. Every partition has its own step budget, so one that cannot be decided does not hide a violation in another.
- **Lowe (2017) Memoized Wing-Gong (WGL):** Iterative DFS over an arena doubly-linked list with memoized `(linearized set, state)` pairs. A search that exceeds its budget is reported as undecided.
- **Conflict Minimizer + ASCII Timeline:** Cuts the history at the earliest moment it fails, then shrinks it while keeping its cause, such as the write whose stale value was read.

### Linearizability Diagnostic Codes (`V080..V082` & `U080..U082`)

| Violated | Unchecked | Rule | Concurrent Race Checked |
|---|---|---|---|
| `V080` | `U080` | `cas-linearizability` | Concurrent `If-Match` / `ETag` optimistic compare-and-swap updates |
| `V081` | `U081` | `idempotency-linearizability` | Concurrent `POST` requests sharing the same idempotency key. `409` while the first is running is allowed |
| `V082` | `U082` | `crud-linearizability` | Concurrent CRUD read / write / delete histories |

### All 6 Built-In `SequentialSpec` Implementations (Rust Library)

The `ferrimock_verify::linearizability` module exports 6 `SequentialSpec` implementations for custom concurrent tests. The live driver uses the first three:

1. **`CrudSpec`** - Create / Read / Update / Delete single-key linearizability.
2. **`IdempotencySpec`** - `Idempotency-Key` at-most-once creation & identical replay semantics.
3. **`OptimisticCasSpec`** - `ETag` / `If-Match` optimistic compare-and-swap mutual exclusion.
4. **`BoundedStalenessSpec<S>`** - Wraps any `SequentialSpec` to verify bounded-staleness windows.
5. **`PaginationSpec`** - Snapshot consistency across cursor/page reads.
6. **`McpSessionSpec`** - MCP session lifecycle (`initialize`, tool calls, `DELETE` invalidation).

`check_linearizability_with_pending` takes operations without a known outcome next to the completed ones.

### Example ASCII Conflict Timeline (`render_text()`)

```text
    timeline:
      Timeline (partition: resource//orders/7, 2 minimal conflicting ops):
        C1  #4   | [===================================]    | PUT resource//orders/7 [If-Match: "v1"] -> 200 (etag="v2")
        C2  #5   | [======================================] | PUT resource//orders/7 [If-Match: "v1"] -> 200 (etag="v3")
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
