# Comparison & Benchmarks

`ferrimock` combines a wait-free Rust matching engine, multi-protocol spec serving, and pure-Rust formal verification into one fast tool — replacing fragmented stacks of separate mock servers, HAR recorders, and API fuzzers.

## Feature Matrix: Ferrimock vs Alternatives

| Capability | **Ferrimock** | MSW | WireMock | Prism | Schemathesis | RESTler | Specmatic |
|---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| **In-process Node/Bun `setupServer`** | Yes (NAPI) | Yes | No | No | No | No | No |
| **Standalone HTTP/WS/SSE server** | Yes (Rust) | No | Yes (JVM) | Yes | No | No | Yes (JVM) |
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
| **Concurrent Linearizability (WGL)** | Yes | No | No | No | No | No | No |
| **MCP (`MCP-01..09`) & AI SSE (`AI-01..04`) Oracles** | Yes | No | No | No | No | No | No |

---

## Measured Benchmarks

### 1. Rust Core Engine (`try_match_sync` Criterion)

Wait-free `ArcSwap` 3-tier routing snapshot + 3-tier compiled template engine (zero mutexes, zero per-request allocations on Tier 1/2):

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

### 2. Bun Head-to-Head vs MSW (In-Process `fetch()`)

Each library is benchmarked in an isolated process (alternating execution order to eliminate interceptor-stacking bias):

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

### 4. Footprint & Safety

- **Lean Rust embedder (`ferrimock` with `--no-default-features --features engine`):** **176 crates** total in the dependency graph.
- **`ferrimock-verify`:** **100% pure Rust**, `#![deny(unsafe_code)]`, zero C++/Z3 dependencies.

---

## Reproducing Benchmarks Locally

```bash
# Rust Criterion microbenchmarks
cargo bench -p ferrimock --bench try_match_sync
cargo bench -p ferrimock --bench consolidator_scale
cargo bench -p ferrimock --bench matcher_concurrency

# Bun / Node head-to-head vs MSW (each library runs in its own isolated process)
cd benchmarks && bun fair.mjs
# Or with Node:
cd benchmarks && BENCH_RUNTIME=node node fair.mjs
```
