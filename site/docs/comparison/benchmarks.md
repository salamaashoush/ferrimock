# Comparison & Benchmarks

`ferrimock` combines a wait-free Rust matching engine, spec-driven backends and a verifier in one tool.

## Feature Matrix: Ferrimock vs Alternatives

| Capability | **Ferrimock** | MSW | WireMock | Prism | Schemathesis | RESTler | Specmatic |
|---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| **In-process Node/Bun `setupServer`** | Yes (NAPI) | Yes | No | No | No | No | No |
| **Browser Service Worker (`setupWorker`)** | Yes (WebAssembly) | Yes | No | No | No | No | No |
| **Standalone HTTP/WS/SSE server** | Yes (Rust) | No | Yes (JVM) | Yes (Node) | No | No | Yes (JVM) |
| **Declarative YAML/JSON + HAR** | Yes | No | JSON | OpenAPI | No | No | OpenAPI |
| **Spec-driven live relational `World`** | REST + GQL + MCP | No | No | Stateless | No | No | Limited |
| **First-class MCP `2026-07-28` (HTTP & stdio)** | Yes | No | No | No | No | No | No |
| **First-class AI/LLM streaming (4 providers)** | Yes | No | No | No | No | No | No |
| **Timed State Machines (`machines:`)** | Yes | No | Basic scenarios | No | No | No | No |
| **Seeded Chaos (`SplitMix64`, 7 fault kinds)** | Yes | No | Basic faults | No | No | No | No |
| **Proofs about mocks and workflows** | Yes (Pure Rust) | No | No | No | No | No | No |
| **Complete conformance tests and model learning** | Yes | No | No | No | No | No | No |
| **Offline HAR Trace RV (Secret Taint `V062`)** | Yes | No | No | No | No | No | No |
| **Live Differential + Segura Metamorphic** | Yes | No | No | No | Stateful fuzz | Stateful fuzz | Contract |
| **Concurrent Linearizability (WGL + *P*-Comp.)** | Yes | No | No | No | No | No | No |
| **MCP (`MCP-01..09`) & AI SSE (`AI-00..04`) Oracles** | Yes | No | No | No | No | No | No |

---

## Measured Benchmarks

All figures below come from the benchmark harnesses committed in `crates/ferrimock/benches/` and `benchmarks/`.

### 1. Rust Core Engine (`try_match_sync`, Criterion)

Wait-free `ArcSwap` 3-tier routing snapshot + 3-tier compiled template engine (zero mutexes, zero per-request allocations on Tier 1 and Tier 2):

| Benchmark Scenario | Latency | Throughput |
|---|---:|---:|
| Miss (non-matching path) | **27.6 ns** | **36.3M req/s** |
| Tier 1 literal template | **101.9 ns** | **9.8M req/s** |
| Exact inline static mock | **106.6 ns** | **9.4M req/s** |
| Host-scoped exact mock | **114.1 ns** | **8.8M req/s** |
| Tier 2 `matchit` radix `:id` route | **153.9 ns** | **6.5M req/s** |
| Conditional header + query match | **261.1 ns** | **3.8M req/s** |
| Tier 2 Fast Template (`captures` + `fake`) | **329.1 ns** | **3.0M req/s** |
| Tier 3 Full Tera template | **669.9 ns** | **1.5M req/s** |

### 2. Bun Head-to-Head vs MSW (In-Process `fetch()`, Isolated Processes)

Loading two `fetch()` interceptors into the same Node/Bun process introduces an **8× order-dependent penalty** on whichever library loads second (for example, MSW measures `28.9 µs` alone vs `232.5 µs` when stacked after another interceptor). To eliminate stacking bias completely, `benchmarks/fair.mjs` spawns each library in its **own isolated process** (`isolated.mjs`) and alternates execution order across passes:

| Scenario | Runtime | Ferrimock | MSW 2.15 | Speedup |
|---|---|---:|---:|---:|
| Static JSON | Bun | **3.0 µs** | 18.4 µs | **6.2x** |
| Handler with path parameters | Bun | **3.9 µs** | 17.0 µs | **4.4x** |
| Handler with fake data | Bun | **4.0 µs** | 26.2 µs | **6.5x** |
| Static JSON | Node | **9.4 µs** | 30.7 µs | **3.3x** |
| Handler with path parameters | Node | **7.6 µs** | 34.5 µs | **4.5x** |
| Handler with fake data | Node | **9.6 µs** | 46.5 µs | **4.9x** |

MSW 3 intercepts below Node's HTTP client instead of in front of it, so every request goes through Node's own networking code. That is closer to a real request and takes longer:

| Scenario | Runtime | Ferrimock | MSW 3.0.13 | Speedup |
|---|---|---:|---:|---:|
| Static JSON | Node | **10.2 µs** | 201.7 µs | **20x** |
| Handler with path parameters | Node | **12.0 µs** | 225.8 µs | **19x** |
| Handler with fake data | Node | **10.0 µs** | 216.7 µs | **22x** |

Median of three passes on an Apple M5 Max, December 2026. MSW uses Faker for the fake data. MSW 3.0.13 did not intercept `fetch` in Bun 1.5, so it has no Bun row. Run it yourself; the ratio depends on the machine and runtime.

### Browsers: `setupWorker` against MSW 2

`packages/core/bench/browser.ts` runs both libraries in Chromium, Firefox and WebKit, each in a browser context of its own, taking turns at going first. The page has 53 handlers.

| | Ferrimock compared to MSW 2.15 |
|---|---|
| One request at a time | 2 to 3 times faster |
| 20 requests at once | about 5 times faster |
| `worker.start()` | 20 to 60 ms slower, for loading the WebAssembly engine |

Most of a request is spent on messages between the page and the service worker. Ferrimock sends fewer of them: a finished body travels with the status and the headers, and the worker does not send a copy of every response back to the page.

### 3. Linear `O(N)` HAR Consolidator (`consolidator_scale`)

| HAR Recording Size | Total Consolidation Time | Throughput |
|---:|---:|---:|
| 500 entries | **1.59 ms** | ~314k entries/s |
| 2,000 entries | **4.08 ms** | ~490k entries/s |
| 5,000 entries | **10.76 ms** | **465k entries/s** |

### 4. Standalone Server Harness Methodology (`benchmarks/servers.mjs`)

For standalone server comparisons (`ferrimock`, Mockoon CLI, Prism, `json-server`, optional Docker WireMock, plus a bare Axum `benchmarks/baseline/` reference server), `servers.mjs` drives the exact same seven-endpoint API with `oha`:

- **Single-connection p50 latency** is measured alongside 50-connection throughput because native servers saturate the host loopback ceiling (~40–43k rps) where queueing hides per-request cost.
- **Fairness controls:** Server stdout is redirected to `ignore` (preventing pipe-drain throttling on logging servers), Mockoon runs with `--disable-admin-api --disable-log-to-file`, Prism runs with `-v silent`, and endpoints that a tool structurally cannot express are marked `not expressible` rather than counted as HTTP failures.
- **Config weight & probed capability matrix:** `benchmarks/ergonomics.mjs` measures non-empty, non-comment config line counts across tools and builds the capability matrix directly from live HTTP probe outcomes in `results/servers.json`.

### 5. Footprint & Safety

- **Lean Rust embedder (`ferrimock` with `--no-default-features --features engine`):** about 100 crates.
- **`ferrimock-verify`:** **100% pure Rust**, `#![deny(unsafe_code)]`, zero C++ / Z3 / SMT FFI dependencies.

---

## Reproducing Every Benchmark Locally

### Rust Criterion Microbenchmarks

```bash
# Wait-free routing & 3-tier template latency (try_match_sync)
cargo bench -p ferrimock --bench try_match_sync

# Linear O(N) HAR consolidator scaling (500 / 2,000 / 5,000 entries)
cargo bench -p ferrimock --bench consolidator_scale

# Concurrent matcher scaling & corpus scaling
cargo bench -p ferrimock --bench matcher_concurrency
cargo bench -p ferrimock --bench corpus_scale
```

### Bun / Node Head-to-Head vs MSW (Isolated Processes)

```bash
# 1. Build the release NAPI addon
cd crates/ferrimock-napi && bunx @napi-rs/cli build --platform --release && cd ../..

# 2. Install JS benchmark dependencies (MSW, Mockoon, Prism, json-server)
cd benchmarks && npm install

# 3. Run isolated alternating passes under Bun (or Node)
bun fair.mjs
BENCH_RUNTIME=node node fair.mjs
BENCH_RUNTIME=node BENCH_MSW=3 node fair.mjs   # MSW 3 instead of 2
```

### Browsers

```bash
scripts/build-wasm.sh
bun run --cwd packages/core build
bun packages/core/bench/browser.ts chromium firefox webkit
```

### Standalone Mock Server Comparison & Ergonomics Matrix

```bash
# Requires `oha` (`brew install oha`) and release builds of ferrimock-cli + baseline
cargo build --release -p ferrimock-cli
(cd benchmarks/baseline && CARGO_TARGET_DIR=../../target cargo build --release)

cd benchmarks
node servers.mjs                 # Add BENCH_WIREMOCK=1 if Docker is running
node ergonomics.mjs              # Config weight + probed capability matrix
```

### Count the Lean Embedder's Crates

```bash
cargo tree -p ferrimock --no-default-features --features engine -e normal --prefix none \
  | awk '{print $1 " " $2}' | sort -u | wc -l
```
