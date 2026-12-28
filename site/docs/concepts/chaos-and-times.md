# Chaos Injection & `times:` Sequencing

Test retries, timeouts, partial stream disconnects, corrupted payloads, and backoff logic deterministically — with zero flaky wall-clock randomness.

## Wait-Free `once:` & `times:` Budgets

Retire a mock automatically after `N` matches using `times: N` (or `once: true`, equivalent to `times: 1`). Chaining mocks with descending or equal priorities models sequential retry scenarios without writing a stateful handler:

```yaml live
mocks:
  # First 2 calls return 503
  - id: checkout-flaky-503
    priority: 120
    times: 2
    match: "POST /api/checkout"
    response:
      status: 503
      json: { error: "temporarily_unavailable" }

  # Third and all subsequent calls succeed
  - id: checkout-ok
    priority: 100
    match: "POST /api/checkout"
    response:
      status: 200
      json: { status: "confirmed" }
```

```http
POST /api/checkout

{ "items": [1, 2] }
```

### Wait-Free CAS with Fallthrough Refund

Under the hood, each budgeted mock tracks remaining uses with an atomic compare-and-swap (CAS) counter inside the compiled `RoutingSnapshot`:
- Concurrent requests never contend on a mutex.
- If a JS or Rust handler returns `undefined` / fallthrough (`None`) after claiming a slot, `ferrimock` **refunds the CAS budget automatically** so unconsumed fallthroughs never burn a `once:` or `times:` quota.
- Call `server.restoreHandlers()` (JS/TS) or `registry.restore_handlers()` (Rust) to refill all `once:` / `times:` budgets back to their initial counts without reloading files.

## Deterministic Seeded Chaos (`chaos:`)

Attach `chaos:` at the **collection level** (inherited by every mock in the file), on an **individual mock** (overrides collection chaos), or [at runtime](#runtime-chaos-control-__ferrimockchaos).

Every hit draws a fresh **`SplitMix64`** PRNG stream seeded from `(seed, mock_id, hit_seq)` via FNV-1a mixing — where `hit_seq` comes from a wait-free per-mock `AtomicU64` counter. No mutex or shared RNG state is required, and resetting counters replays the exact same sequence of latencies, status codes, truncations, and byte corruptions bit-for-bit across machines and toolchains. Injected responses are tagged with the `X-Ferrimock-Chaos` header.

```yaml
chaos:
  seed: 42
  latency:
    type: log_normal     # fixed | uniform | normal | log_normal
    mean: "45ms"
    stddev: "15ms"
    max: "500ms"
  faults:
    - type: status
      rate: 0.15
      codes: [500, 502, 503]
      headers:
        retry-after: "2"
      body: '{"error":"chaos_injected"}'
    - type: truncate_body
      rate: 0.05
      ratio: 0.5
      reset_after: true
    - type: corrupt_body
      rate: 0.05
      mode:
        flip_bytes: 4    # or: mode: invalid_json
```

### Latency Models (`chaos.latency`)

Durations accept either a human-readable string (`"50ms"`, `"1.5s"`, `"500us"`) or an integer number of milliseconds (`50`).

| `type` | Fields | Behavior |
|---|---|---|
| `fixed` | `duration` | Constant delay |
| `uniform` | `min`, `max` | Uniform sample in `[min, max]` (`max >= min`) |
| `normal` | `mean`, `stddev`, `max?` | Gaussian `N(mean, stddev^2)` via Box-Muller, clamped to `[0, max]` |
| `log_normal` | `mean`, `stddev`, `max?` | Heavy-tailed log-normal latency distribution (realistic P99 tail latency), clamped to `[0, max]` (`mean > 0`) |

### All 7 Fault Kinds (`chaos.faults`)

Each fault rule has `rate: 0.0..=1.0` (defaults to `1.0`). Rules are evaluated in declaration order:

| `type` | Fields | Effect |
|---|---|---|
| `tcp_reset` | `rate` | Drops the TCP connection before writing response headers |
| `status` | `rate`, `codes`, `headers?`, `body?` | Short-circuits with a deterministic HTTP status picked from `codes` |
| `truncate_body` | `rate`, `after_bytes?`, `ratio?`, `reset_after?` | Emits only a prefix of the response body, optionally resetting the stream afterward |
| `corrupt_body` | `rate`, `mode` (`invalid_json` or `{ flip_bytes: N }`) | Deterministically corrupts the payload into invalid JSON or XOR-flips `N` bytes |
| `throttle` | `rate`, `bytes_per_sec` | Streams response chunks paced asynchronously at `bytes_per_sec` (`> 0`) |
| `stall` | `rate`, `duration` | Stalls `duration` before writing response headers |
| `sse_abort` | `rate`, `after_events`, `error_payload?` | Aborts an SSE stream cleanly after `after_events`, optionally emitting an error frame |

## Runtime Chaos Control (`/__ferrimock/chaos`)

These endpoints exist in a Rust server that mounts the management router (`api` feature), not in `ferrimock serve`. The examples assume it listens on port 8080:

```bash
# Install or replace global runtime chaos profile
curl -X PUT http://127.0.0.1:8080/__ferrimock/chaos \
  -H 'content-type: application/json' \
  -d '{"seed":99,"faults":[{"type":"status","rate":0.5,"codes":[503]}]}'

# Reset PRNG hit counters back to initial seeds (e.g. in beforeEach)
curl -X POST http://127.0.0.1:8080/__ferrimock/chaos/reset

# Remove runtime chaos profile
curl -X DELETE http://127.0.0.1:8080/__ferrimock/chaos
```

In Node/Bun tests, call `server.resetChaos()` (or `registry.reset_chaos()` in Rust) between test cases to replay the exact same seeded chaos sequence from request 1.
