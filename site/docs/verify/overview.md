# Formal Verification (`ferrimock check`)

Every mock suite is already a formal specification in disguise: URL matchers define request languages, OpenAPI/GraphQL/MCP schemas define contract domains, and `machines:` define timed state transitions. **`ferrimock-verify`** turns those existing artifacts into mathematical proofs — **with zero extra YAML required for 80% of checks**.

## Architecture: 100% Pure Rust, Zero C++/Z3

`crates/ferrimock-verify` is built in pure Rust with `#![deny(unsafe_code)]` and zero C++, SMT solver, or Z3 FFI dependencies. That means it compiles into the CLI binary, the Node/Bun NAPI addon (`@ferrimock/node`), `ferridriver-gate`, and `ferricheck` with millisecond cold starts and zero external runtime prerequisites.

```mermaid
flowchart TB
  Input["YAML/JSON Mocks + OpenAPI / GraphQL / MCP Specs + HAR Traces + Live Endpoints"] --> Verifier["ferrimock-verify (Pure Rust)"]
  Verifier --> P1["Static Proofs (SFA/DFA Routing Lattice, Schema Witnesses, World Algebra)"]
  Verifier --> P2["Timed EFSM Model Checker & Quint Export"]
  Verifier --> P3["Offline HAR Trace RV (V060..V065)"]
  Verifier --> P4["Live Differential & Linearizability (WGL + P-Compositionality)"]
  Verifier --> P5["MCP (MCP-01..09) & AI SSE DFAs (AI-01..04)"]
  P1 & P2 & P3 & P4 & P5 --> Out["Text / JSON / SARIF 2.1.0 / JUnit / Runnable Repro (curl, vitest, rust, har)"]
```

## Epistemic Honesty: 3-Valued Verdicts

Unlike heuristic linters that silently ignore what they cannot analyze, `ferrimock-verify` distinguishes **proved**, **violated**, **bounded-ok**, and **unchecked** findings explicitly:

| Verdict (`FindingVerdict`) | Meaning |
|---|---|
| `proved` | Exhaustively proved across the entire request/state domain |
| `violated` | Concrete counterexample synthesized — and **self-verified** against the live `MockMatcher` |
| `bounded_ok` | No violation found up to `--max-depth` / `--max-states` exploration budget |
| `unchecked` | Budget exceeded, opaque JS/Rust closure encountered (`U001`), or runtime-only category requested offline (`U090`) — never silently reported as `proved` |

### Cedar-Style Witness Self-Verification

Whenever the symbolic routing or contract solver claims a mock is shadowed (`V002`) or ambiguous (`V004`), it synthesizes a concrete HTTP request witness and **executes it through the real `MockMatcher`**. If the live engine disagrees with the symbolic model, `ferrimock-verify` refuses to emit a false-positive violation and instead emits `U002` (`witness-verification-mismatch`).

## CLI, Node/Bun & Rust Entry Points

Note the clean separation of verbs in the JS/TS SDK:
- `server.verify(id, expected)` asserts **runtime call counts** during a test.
- `server.check(options?)` and `services.check*` run **formal verification** via `ferrimock-verify`.

**CLI:**

```bash
# Static formal proofs on mocks + specs
ferrimock check ./mocks --openapi api.openapi.yaml

# CI reports (SARIF 2.1.0 for GitHub Code Scanning, JUnit XML, JSON)
ferrimock check ./mocks --format sarif -o report.sarif
ferrimock check ./mocks --format junit -o junit.xml

# Export runnable counterexample reproducers (curl, vitest, rust, har)
ferrimock check ./mocks --export-repro vitest --repro-out repro.test.ts

# Gradual CI adoption: accept known findings or run leniently
ferrimock check ./mocks --accept V002 --accept shadowed-mock --lenient
```

**Node/Bun (`server.check()` & `services.check*`):**

```ts
import { services } from "ferrimock";

// Verify active in-memory setupServer handlers
const liveReport = server.check({
  openapi: ["./api.openapi.yaml"],
  includeSarif: true,
});

// Verify a directory or HAR trace offline
const report = await services.check({
  dir: "./mocks",
  openapi: ["./api.openapi.yaml"],
  exportRepro: "vitest",
});
```

## Verification Categories (`--rules`)

Filter which verification engines run via `--rules <CSV>` (CLI) or `rules: [...]` (JS):

`routing`, `contract`, `world`, `machine`, `invariant`, `mcp`, `ai`, `trace`, `differential`, `linearizability`, `all`.
