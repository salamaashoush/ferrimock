# Comparison & Benchmarks

`ferrimock` combines a wait-free Rust matching engine, multi-protocol spec serving, and pure-Rust formal verification into one fast tool — replacing fragmented stacks of mock servers, HAR recorders, schema linters, and stateful API fuzzers.

## Feature Matrix: Ferrimock vs Alternatives

| Capability | **Ferrimock** | MSW | WireMock | Prism | Schemathesis | RESTler | Specmatic |
|---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| **In-process Node/Bun `setupServer`** | Yes (NAPI) | Yes | No | No | No | No | No |
| **Browser Service Worker (`setupWorker`)** | No (Node/Bun/CLI) | Yes | No | No | No | No | No |
| **Standalone HTTP/WS/SSE server** | Yes (Rust) | No | Yes (JVM) | Yes (Node) | No | No | Yes (JVM) |
| **Declarative YAML/JSON + HAR** | Yes | No | JSON | OpenAPI | No | No | OpenAPI |
| **Spec-driven live relational `World`** | REST + GQL + MCP | No | No | Stateless | No | No | Limited |
| **First-class MCP `2025-11-25` (HTTP & stdio)** | Yes | No | No | No | No | No | No |
| **First-class AI/LLM streaming (4 providers)** | Yes | No | No | No | No | No | No |
| **Timed State Machines (`machines:`)** | Yes | No | Basic scenarios | No | No | No | No |
| **Seeded Chaos (`SplitMix64`, 7 fault kinds)** | Yes | No | Basic faults | No | No | No | No |
| **Static SFA/DFA Routing Proofs (`V001..V004`)** | Yes (Pure Rust) | No | No | No | No | No | No |
| **Timed EFSM Model Checking & Quint Export** | Yes | No | No | No | No | No | No |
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

| Scenario | Ferrimock | MSW | Speedup |
|---|---:|---:|---:|
| Declarative inline mock | **2.5–6.2 µs** | 30–50 µs | **8×–12× faster** |
| Template + Rust `fake.*` | **3.8–4.9 µs** | 36–60 µs | **9.5×–12× faster** |
| JS callback handler | — | — | **4.5×–5× faster** |
| JS handler + `fake.*` vs Faker.js | — | — | **4.7×–6.5× faster** |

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

- **Lean Rust embedder (`ferrimock` with `--no-default-features --features engine`):** **176 crates** total in the dependency graph (including the zero-dep `config/invariants.rs` AST).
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

### Verify the 176-Crate Lean Embedder Footprint

```bash
cargo tree -p ferrimock --no-default-features --features engine --prefix none \
  | awk '{print $1 " " $2}' | sort -u | wc -l
```
