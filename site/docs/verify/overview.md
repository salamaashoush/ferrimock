# Formal Verification (`ferrimock check`)

Every mock suite is already a formal specification in disguise: URL matchers define request languages, OpenAPI/GraphQL/MCP schemas define contract domains, `world:` defines entity invariants, and `machines:` define timed state transitions. **`ferrimock-verify`** compiles those existing artifacts into mathematical proofs — **with zero extra YAML required for 80% of checks**.

## Architecture: 100% Pure Rust, Zero C++/Z3

`crates/ferrimock-verify` is implemented in **100% pure Rust** with `#![deny(unsafe_code)]` and zero C++, SMT solver, or Z3 FFI dependencies.

- **Lean embedder footprint preserved:** The declarative `invariants:` AST lives in a tiny zero-dependency module (`crates/ferrimock/src/config/invariants.rs` using only `serde` + `lean_string`), keeping core `ferrimock --no-default-features --features engine` at **176 crates** while `ferrimock-verify` stays cleanly separated as an optional crate.
- **Portable everywhere:** The same pure-Rust verifier powers the `ferrimock` CLI binary, the Node/Bun NAPI addon (`@ferrimock/node`), `ferridriver-gate`, and `ferricheck` with millisecond cold starts and zero external runtime prerequisites.

```mermaid
flowchart TB
  Input["YAML/JSON Mocks + OpenAPI / GraphQL / MCP Specs + HAR Traces + Live Targets"] --> Verifier["ferrimock-verify (Pure Rust, zero C++/Z3)"]
  Verifier --> P1["Static Proofs (SFA/DFA Routing Lattice, Schema Witnesses, World Algebra)"]
  Verifier --> P2["Timed EFSM Model Checker & Quint ADT Export"]
  Verifier --> P3["Offline HAR Trace RV (V060..V066)"]
  Verifier --> P4["Live Differential (V070..V079) & Linearizability (V080..V082)"]
  Verifier --> P5["MCP (MCP-01..09) & AI SSE DFAs (AI-00..04)"]
  P1 & P2 & P3 & P4 & P5 --> Out["Text / JSON / SARIF 2.1.0 / JUnit XML / Repro (curl, vitest, rust, har)"]
```

## Epistemic Honesty: 3-Valued Verdicts

Unlike heuristic linters that silently skip constructs they cannot analyze, `ferrimock-verify` tracks every proof obligation with an explicit verdict (`ProofVerdict` / `FindingVerdict`):

| Verdict (`FindingVerdict`) | Meaning |
|---|---|
| `proved` | Exhaustively proved across the entire request or state domain |
| `violated` | Concrete counterexample synthesized — and **self-verified** against the live runtime when applicable |
| `bounded_ok` | No violation found up to the `--max-depth` (default `12`) / `--max-states` (default `16384`) exploration budget |
| `unchecked` | Budget exceeded, opaque JS/Rust closure (`U001`), unsupported regex/schema feature (`U003`–`U006`), witness divergence (`U002`), Safe-mode concurrency guard (`U080`), or online-only category passed offline (`U090`) — **never silently reported as `proved`** |

### Cedar-Style Witness Self-Verification

Whenever the symbolic routing solver claims a mock is shadowed (`V002`) or ambiguous (`V004`), it synthesizes a concrete HTTP request witness (including `host`, `scheme`, headers, query, and body) and **executes it through the real `MockMatcher::find_match_request`**. If the live engine disagrees with the symbolic model for any reason, `ferrimock-verify` refuses to emit a false-positive error and instead downgrades the finding to `U002` (`witness-verification-mismatch`, `Unchecked`).

## CLI, Node/Bun & Rust Entry Points

Note the deliberate separation of verbs in the JS/TS SDK:

- `server.verify(id, expected)` asserts **runtime call counts** recorded during a test.
- `server.check(options?)` and `services.check*` run **formal verification** via `ferrimock-verify`.

### CLI (`ferrimock check`)

```bash
# 1. Static formal proofs on mocks + attached API specs
ferrimock check ./mocks --openapi api.openapi.yaml --mcp-manifest ops.mcp.json --graphql schema.graphql

# 2. CI reports: text (default), json, SARIF 2.1.0, or JUnit XML
ferrimock check ./mocks --format sarif -o ferrimock.sarif
ferrimock check ./mocks --format junit -o ferrimock-junit.xml

# 3. Export runnable counterexample reproducers (curl, vitest, rust, har)
ferrimock check ./mocks --export-repro vitest --repro-out repro.test.ts
ferrimock check ./mocks --export-repro curl --repro-out repro.sh

# 4. Gradual CI adoption: accept known findings (by code, rule, or alias) or run leniently
ferrimock check ./mocks --accept V004 --accept dead-mock --lenient

# 5. Export Timed EFSM machines & invariants as Quint PascalCase ADTs
ferrimock check mocks/orders.yaml --export-quint orders.qnt
```

### Gradual Adoption: `--accept` Aliases & `--lenient`

- **`--accept <RULE_OR_CODE>`** (repeatable): Marks matching findings as `[accepted]` so they do not fail `CheckReport::is_ok()`, the CLI exit code, or JUnit XML. Accepts canonical codes (`V001`, `V002`, `V004`, ...), kebab-case rule names (`shadowed-mock`, ...), or friendly aliases:
  - `dead-mock` → `shadowed-mock` / `V002`
  - `unsat-matcher` → `unsatisfiable-matcher` / `V001`
  - `priority-tie` → `equal-priority-ambiguity` / `V004`
- **`--lenient`**: Only unaccepted `Error`-severity `Violated` findings fail `is_ok()` and emit JUnit `<failure>` elements; warnings pass while remaining visible in text/JSON/SARIF output.
- **Unified Report Fidelity:** `render_text()` prints `counterexample.timeline_ascii` inline for concurrent linearizability and TEFSM counterexamples, and `to_junit_xml()` uses the exact same blocking-failure predicate as `CheckReport::is_ok()`.
- **Repro Exporters (`--export-repro`):** Compiles every `Violated` counterexample into runnable `curl`, `vitest`, `rust` (`#[tokio::test]`), or `har` (HAR 1.2) artifacts. Virtual clock advances over `5000ms` emit timer comments instead of blocking real `sleep` calls.

### Node/Bun (`server.check()` & `services.check*`)

```ts
import { services } from "ferrimock";

// Verify active in-memory setupServer handlers
const liveReport = server.check({
  openapi: ["./api.openapi.yaml"],
  includeSarif: true,
  includeJunit: true,
  accept: ["priority-tie"],
});

if (!liveReport.ok) {
  throw new Error(liveReport.text ?? JSON.stringify(liveReport.findings));
}

// Verify a mock directory, single file, or HAR trace offline
const report = await services.check({
  dir: "./mocks",
  openapi: ["./api.openapi.yaml"],
  exportRepro: "vitest",
  exportQuint: true,
});
```

### Rust (`ferrimock-verify`)

```rust
use ferrimock::engine::MockRegistry;
use ferrimock_verify::{CheckConfig, Verifier};

let report = Verifier::new(&registry)
    .with_openapi_str(include_str!("api.openapi.yaml"))?
    .with_config(CheckConfig::default().accept_rule("V004").with_lenient(false))
    .run();

assert!(report.is_ok(), "{}", report.render_text());
```

## Verification Categories (`--rules`)

Filter which engines run via `--rules <CSV>` (CLI) or `rules: [...]` (JS/Rust):

- **Offline static categories (enabled by default / `all`):** `routing`, `contract`, `world`, `machine` (alias `machines`), `invariant` (alias `invariants`), `mcp` (static manifest tool-poisoning lint).
- **Online / trace categories:** `ai`, `trace`, `differential` (alias `diff`), `linearizability` (alias `lin`).

If an online or trace-only category (`ai`, `trace`, `differential`, `linearizability`) is explicitly passed to offline `Verifier::run()`, `ferrimock-verify` emits an explicit **`U090` (`offline-category-requires-runtime`)** `Unchecked` diagnostic with the exact CLI/API command required instead of silently reporting green.

## Master Diagnostic Code Reference

### Static Routing Lattice (`sfa.rs` & `lattice.rs`)

| Code | Rule(s) | Default Severity | Meaning |
|---|---|---|---|
| `V001` | `unsatisfiable-matcher` | `error` | Mock can mathematically never match any request (all 7 cross-protocol UNSAT axioms) |
| `V002` | `shadowed-mock` | `error` | Mock is completely shadowed (by one or collectively several higher-precedence permanent mocks), self-verified |
| `V003` | `conditionally-shadowed-mock` | `info` | Mock is shadowed by finite (`times`/`once`) or fallthrough predecessors and becomes reachable once they exhaust |
| `V004` | `equal-priority-ambiguity` | `warning` | Two equal-priority permanent mocks share a reachable overlapping request (self-verified) |

### Contracts, Templates & OpenAPI Subtyping (`schema_witness.rs`)

| Code | Rule(s) | Default Severity | Meaning |
|---|---|---|---|
| `V010` | `api-surface-incomplete` | `warning` / `error` | Operation/tool/resource/prompt/GraphQL root field in spec has no covering mock |
| `V011` | `response-contract-drift` | `error` | Mock response status, `Content-Type`, JSON body, or MCP `outputSchema` violates spec |
| `V012` | `template-json-injection` | `error` | Unescaped or unquoted Tera capture interpolation breaks JSON syntax on crafted input |
| `V013` | `envelope-hijack` | `warning` / `error` | Rendered template JSON object matches `looks_like_response_envelope` (`status`/`headers`/`body` subset) |
| `V014` | `openapi-breaking-change` | `error` | Sound OpenAPI schema subtyping detected a breaking change between spec versions |

### World Algebraic Consistency (`world_check.rs`)

| Code | Rule(s) | Default Severity | Meaning |
|---|---|---|---|
| `V020` | `world-schema-conflict` | `error` | Merged OpenAPI/GraphQL schemas disagree on field type or nullability |
| `V021` | `world-state-empty-conflict` | `error` | Machine `State.empty` clears a field declared `required: true, nullable: false` |
| `V022` | `world-field-constraint-conflict` | `error` | Contradictory `world.fields` override (`min > max`, `one_of` outside `enum`, invalid regex, etc.) |
| `V023` | `world-behaviour-conflict` | `error` | `serve.behaviour` (`soft_delete`, `problem_json`, `conditional`) contradicts `validate: strict` OpenAPI spec |
| `V024` | `world-relation-cycle` | `error` / `info` | `error` on non-nullable to-one/self-relation cycle; `info` on nullable `cascade_delete: true` cycle |

### Timed EFSM Model Checking & Invariants (`tefsm.rs`)

| Code | Rule(s) | Default Severity | Meaning |
|---|---|---|---|
| `V030` | `unreachable-state` | `warning` | Declared machine state is semantically unreachable from initial state |
| `V031` | `non-terminal-deadlock`, `unknown-terminal-state` | `error` | Reachable non-terminal state has no enabled outgoing transition, or declared `terminal:` state is unknown |
| `V032` | `shadowed-timer`, `timer-cycle`, `timer-zeno-loop` | `warning` / `error` | Longer `after:` timer shadowed by earlier timer (`warning`), autonomous timer cycle (`error`), or 0ms Zeno loop (`error`) |
| `V033` | `missing-state-handler` | `warning` | Route using `when:`/`states:` omits one or more reachable states of that machine |
| `V034` | `invariant-never`, `invariant-always`, `invariant-precedes`, `invariant-forbid-until`, `invariant-eventually`, `invariant-bounded-response`, `invariant-bounded-ok` | per invariant (`error` / `warning`) / `info` | Declarative `invariants:` safety/liveness/timed-response violation (or `bounded_ok` notice) |
| `V035` | `unsatisfiable-guard` | `error` | Tera `guard:` expression can never evaluate to `true` |
| `V036` | `tautological-guard` | `warning` | Tera `guard:` expression always evaluates to `true` |

### Offline HAR Trace RV (`trace_rv.rs`)

| Code | Rule(s) | Default Severity | Meaning |
|---|---|---|---|
| `V060` | `trace-har-parse-error`, `trace-openapi-request-violation`, `trace-openapi-response-violation` | `error` | Invalid HAR or recorded request/response violates attached OpenAPI contract |
| `V061` | `trace-machine-illegal-transition`, `trace-machine-empty-field-violation` | `error` | Observed `2xx` trajectory violates `machines:` graph or leaks a `State.empty` field |
| `V062` | `trace-cross-origin-secret-leak` | `error` | Secret/JWT/cookie from one origin leaked to another (verbatim, URL-encoded, or Base64) |
| `V063` | `trace-retry-backoff-violation` | `warning` / `error` | Client retried before `429`/`503` `Retry-After` (numeric or RFC 9110 HTTP-date) elapsed |
| `V064` | `trace-mcp-rpc-id-mismatch`, `trace-mcp-session-use-after-free` | `error` | Embedded MCP trace reused a `DELETE`d session or mismatched JSON-RPC IDs |
| `V065` | `trace-world-enum-drift`, `trace-world-lifecycle-drift`, `trace-world-nullability-drift` | `warning` | Recorded traffic drifted from `World` enums, lifecycles, or nullability |
| `V066` | `<invariant-id>` | per invariant | Declarative `invariants:` rule violated on a parametric trace slice |

### Live Differential Refinement (`differential.rs`)

| Code | Rule(s) | Default Severity | Meaning |
|---|---|---|---|
| `V070` | `live-availability` | `error` | Live target unreachable, timed out, invalid UTF-8/JSON, or returned `5xx` |
| `V071` | `live-openapi-contract` | `error` | Live server response violated attached OpenAPI 3.0/3.1 schema |
| `V072` | `provider-breaking-drift` | `error` | Live server broke a contract satisfied by the mock |
| `V073` | `stale-mock-drift` | `warning` | Mock schema drifted behind the live server response |
| `V074` | `protocol-etag-not-modified`, `protocol-stale-if-match`, `protocol-idempotency-mismatch` | `error` | Broken HTTP `ETag`/`If-None-Match` (`304`), stale `If-Match` (`412`), or `Idempotency-Key` replay |
| `V075` | `resource-availability`, `use-after-free` | `error` | Created resource missing on immediate `GET` or deleted resource still readable (`2xx`) |
| `V076` | `negative-data-rejection` | `error` | Server accepted invalid/malformed negative fuzz payload with `2xx` |
| `V077` | `cross-tenant-bola`, `ignored-auth` | `error` | Tenant A's resource was readable by Tenant B (`--auth-b`) or without authentication |
| `V078` | `metamorphic-read-idempotence`, `metamorphic-limit`, `metamorphic-filter-soundness`, `metamorphic-pagination-partition` | `error` / `warning` | Violated zero-LLM Segura metamorphic relation |
| `V079` | `stale-mock-value-drift` | `info` / `warning` | Mock representative semantic value types drifted from live responses |

### Concurrent Linearizability (`linearizability.rs`)

| Code | Rule | Default Severity | Meaning |
|---|---|---|---|
| `V080` | `cas-linearizability` | `error` | Non-linearizable concurrent `If-Match`/`ETag` compare-and-swap history |
| `V081` | `idempotency-linearizability` | `error` | Non-linearizable concurrent `POST` requests sharing an `Idempotency-Key` |
| `V082` | `crud-linearizability` | `error` | Non-linearizable concurrent CRUD read/write/delete history |

### MCP (`mcp_oracle.rs`) & AI Streaming SSE (`ai_oracle.rs`) Oracles

| Code | Domain | Summary |
|---|---|---|
| `MCP-01`..`MCP-09` | MCP `2025-11-25` | Handshake (`01`), HTTP framing (`02`), sessions & `DELETE` UAF (`03`), `Last-Event-ID` SSE (`04`), catalog & Draft 2020-12 (`05`), tool fuzzing & `outputSchema` (`06`), resources/prompts (`07`), static tool-poisoning & dynamic rug-pull (`08`), differential `--manifest` (`09`) |
| `AI-00`..`AI-04` | LLM Streaming SSE | Transport & truncated SSE framing (`00`), OpenAI Chat (`01`), OpenAI Responses (`02`), Anthropic Messages (`03`), Google Gemini (`04`) |

### Explicit Epistemic `Unchecked` Codes (`U001..U090`)

| Code | Rule(s) | Trigger |
|---|---|---|
| `U001` | `opaque-handler` | Mock uses an opaque Rust/JS closure handler whose body cannot be inspected statically |
| `U002` | `witness-verification-mismatch` | Synthesized routing witness disagreed with live `MockMatcher` during Cedar self-verification |
| `U003` | `unchecked-matcher` | Unsupported regex feature, state budget exceeded, or cross-domain JSON + raw-byte regex |
| `U004` | `unchecked-shadowing` | Domain subtraction exceeded fragment/state budget |
| `U005` | `unchecked-ambiguity` | Intersection/reachability check exceeded state budget |
| `U006` | `unchecked-openapi-operation` | OpenAPI operation schema uses non-algebraic/unsupported keyword or hit witness budget |
| `U007` | `unchecked-file-body` | Mock serves an external file body not statically analyzed for contract subsumption |
| `U030` | `opaque-handler-machine-reachability`, `opaque-handler-machine-deadlock`, `trace-only-invariant`, `scoped-invariant-unchecked`, `ambiguous-invariant-machine`, `unchecked-invariant` | Machine/invariant aspect requires runtime/trace context or opaque handlers exist |
| `U034` | `unchecked-invariant`, `unknown-invariant-machine` | Invariant references an unknown machine or an uncompilable predicate |
| `U035` | `opaque-guard` | Tera guard expression uses dynamic/unsupported construct outside the decidable AST fragment |
| `U066` | `<invariant-id>` | Invariant declares `terminal:` states in `--trace` mode (requires static TEFSM analysis) |
| `U078` | `metamorphic-pagination-partition` | Endpoint returned too few items or non-uniform pagination to check partition cleanly |
| `U080` | `concurrency-requires-sandbox`, `cas-linearizability` | `--concurrency > 1` requested in `--safe` mode (refused), OR CAS linearizability search hit budget/precondition |
| `U081` | `idempotency-linearizability` | Idempotency linearizability search hit budget or endpoint lacked `POST` support |
| `U082` | `crud-linearizability` | CRUD linearizability search hit budget or endpoint lacked CRUD operations |
| `U090` | `offline-category-requires-runtime` | Online/trace-only category (`ai`, `trace`, `differential`, `linearizability`) passed to offline `Verifier::run()` |

## GitHub Actions CI Workflow (SARIF + JUnit)

Drop this workflow into `.github/workflows/ferrimock-verify.yml` to upload formal verification findings straight into **GitHub Code Scanning** and publish JUnit test summaries on every PR:

```yaml
name: Ferrimock Formal Verification

on:
  pull_request:
  push:
    branches: [main]

permissions:
  contents: read
  security-events: write

jobs:
  verify:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4

      - name: Install ferrimock CLI
        run: npm install -g @ferrimock/cli

      - name: Run static proofs (SARIF 2.1.0 + Vitest repro)
        id: verify_sarif
        continue-on-error: true
        run: |
          ferrimock check ./mocks \
            --openapi api.openapi.yaml \
            --format sarif -o ferrimock.sarif \
            --export-repro vitest --repro-out ferrimock-repro.test.ts

      - name: Upload SARIF to GitHub Code Scanning
        if: always()
        uses: github/codeql-action/upload-sarif@v3
        with:
          sarif_file: ferrimock.sarif
          category: ferrimock-verify

      - name: Generate JUnit XML report
        if: always()
        run: |
          ferrimock check ./mocks \
            --openapi api.openapi.yaml \
            --format junit -o ferrimock-junit.xml
        continue-on-error: true

      - name: Upload JUnit & repro artifacts
        if: always()
        uses: actions/upload-artifact@v4
        with:
          name: ferrimock-verify-reports
          path: |
            ferrimock.sarif
            ferrimock-junit.xml
            ferrimock-repro.test.ts

      - name: Enforce verification verdict
        if: steps.verify_sarif.outcome == 'failure'
        run: exit 1
```
