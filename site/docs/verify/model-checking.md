# Timed EFSM Model Checking & Invariants

`ferrimock-verify` compiles every declared `machines:` block — along with the routes that `when:`/`states:`/`fire:`/`on_conflict:` it, `after:` timers, declarative `guards:`, and top-level `invariants:` — into a **Timed Extended Finite State Machine (TEFSM)** model (`tefsm.rs`) and exhaustively explores it for unreachable states, deadlocks, timer anomalies, guard bugs, safety counterexamples, and liveness lassos.

## State-Space Explosion Mitigation

To keep verification sub-second even on multi-machine collections, `tefsm.rs` applies three classic model-checking reductions in pure Rust:

- **Scalarset Canonical Symmetry Reduction:** Hashes canonicalized state vectors into `FxHashSet<u128>`.
- **Static Partial-Order Reduction (POR):** Prunes redundant interleavings of independent transitions.
- **Next-Event Clock-Jump Abstraction:** Jumps virtual time directly to the next enabled `after:` timer threshold instead of stepping millisecond-by-millisecond.

## Automatic Checks (Zero `invariants:` Required)

Even if you never write an `invariants:` block, `ferrimock check` automatically verifies every declared machine and its bound routes:

| Code | Rule(s) | Severity | What It Proves / Finds |
|---|---|---|---|
| `V030` | `unreachable-state` | `warning` | A declared state cannot be reached from the initial state via any sequence of events or `after:` timers |
| `V031` | `non-terminal-deadlock`, `unknown-terminal-state` | `error` | A reachable non-terminal state has zero enabled outgoing transitions, or an invariant declares an unknown `terminal:` state |
| `V032` | `shadowed-timer`, `timer-cycle`, `timer-zeno-loop` | `warning` / `error` | A longer `after:` timer is shadowed by an earlier timer on the same state (`warning`); an autonomous timer-only cycle hits the runtime `CHAIN = 32` cap (`error`); or a `0ms` Zeno timer loop spins infinitely (`error`) |
| `V033` | `missing-state-handler` | `warning` | A route using `when:` / `states:` omits one or more reachable states of that machine |
| `V034` | `invariant-never`, `invariant-always`, `invariant-precedes`, `invariant-forbid-until`, `invariant-eventually`, `invariant-bounded-response`, `invariant-bounded-ok` | per invariant (`error`/`warning`) or `info` | A declarative `invariants:` property was violated (or held up to the finite depth/state budget as `bounded_ok`) |
| `V035` | `unsatisfiable-guard` | `error` | A declarative Tera `guard:` expression can never evaluate to `true` |
| `V036` | `tautological-guard` | `warning` | A declarative Tera `guard:` expression always evaluates to `true` (dead branch / logic typo) |
| `U030` | `opaque-handler-machine-reachability`, `opaque-handler-machine-deadlock`, `trace-only-invariant`, `scoped-invariant-unchecked`, `ambiguous-invariant-machine`, `unchecked-invariant` | `info` | Machine reachability/deadlock impacted by opaque handlers, or invariant requires `--trace` / unambiguous machine binding |
| `U034` | `unchecked-invariant`, `unknown-invariant-machine` | `info` | Invariant references an unknown machine or an uncompilable predicate |
| `U035` | `opaque-guard` | `info` | Tera `guard:` expression uses constructs outside the decidable AST fragment |

## Timed Semantics, Guard Synthesis & Counterexamples

### Timer-Reset Semantics in Weak Fairness & Bounded `within:` Response

At runtime (`ferrimock/src/core/machine.rs`), **every event transition resets the state's timer clock (`since = now_millis()`)**. `tefsm.rs` models this exact semantics:

- **Unbounded Liveness (`eventually:`):** Iterative **Tarjan Strongly Connected Components (SCC)** search enforces weak fairness of urgent `after:` timers while recognizing that clock-resetting event cycles (such as `A --retry--> A` or `A --e1--> B --e2--> A`) can reset the timer forever and prevent a timer-only escape from ever firing.
- **Bounded Response (`eventually:` with `within:`):** Computes worst-case elapsed time across both timer chains and clock-resetting event cycles; if a clock-resetting cycle adds positive delay per iteration, repeating it pushes elapsed time past any finite `within:` bound and emits a concrete counterexample with `advanceClockMs`.

### Float & Multi-Variable Chain Guard Witness Synthesis

For declarative Tera guards (such as `body_json.amount > 0` or `body_json.discount < body_json.subtotal and body_json.subtotal < body_json.limit`), `tefsm.rs` parses the guard AST, extracts integer and floating-point (`OrderedFloat`) boundary thresholds, propagates thresholds across coupled variables to solve multi-variable chains (`a < b < c < d`), and synthesizes concrete JSON bodies, headers, and query parameters for every step in a counterexample trace.

### Minimal BFS Safety Traces & Tarjan SCC Lassos

- **Safety invariants (`never`, `always`, `precedes`, `forbid_until`):** Breadth-first search guarantees the **shortest possible** counterexample trace.
- **Liveness invariants (`eventually:`):** Iterative Tarjan SCC detection outputs a stem + repeating cycle (`counterexample.loopStart`) and an inline `timeline_ascii` diagram rendered directly by `render_text()` and exportable via `--export-repro curl|vitest|rust|har`.

## Complete `invariants:` YAML Reference

Declare invariants at the top level of your mock collection file under `invariants:`:

```yaml
machines:
  order:
    initial: draft
    states:
      draft:
        on: { pay: paid, cancel: cancelled }
      paid:
        on: { ship: shipped, cancel: cancelled }
        after: { 60s: expired }
      shipped: {}
      cancelled: {}
      expired: {}

invariants:
  # 1. Safety: forbidden state or Past-LTL `A after B` ordering
  - id: no-cancel-after-ship
    description: "Orders cannot be cancelled after shipping"
    severity: error          # error (default) | warning
    machine: order
    never: "state == 'cancelled' after state == 'shipped'"

  # 2. Always: Tera-style boolean invariant that must hold in every reachable state
  - id: valid-status
    machine: order
    always: "state != 'corrupt'"

  # 3. Precedence: `before` must occur before `target` (optional `within` window)
  - id: pay-before-ship
    machine: order
    precedes:
      before: pay
      target: ship

  # 4. Liveness: once `trigger` holds, `target` must eventually occur (optional `within` bound)
  - id: paid-eventually-resolves
    machine: order
    eventually:
      trigger: "state == 'paid'"
      target: "state == 'shipped' or state == 'expired' or state == 'cancelled'"
      within: "60s"

  # 5. Terminal states for deadlock-freedom checks (V031)
  - id: order-terminals
    machine: order
    terminal: [shipped, cancelled, expired]

  # 6. Temporal cool-down: forbid `event` until `elapsed` passes after `after`
  - id: retry-cooldown
    machine: order
    on: "POST /api/orders/:id/retry"
    scope: order_id          # default, single key, or composite ["origin", "path"]
    after: fail
    forbid_until:
      elapsed: "5s"
      event: retry
```

### All `InvariantConfig` Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` (required) | Unique identifier reported in diagnostics, SARIF `ruleId`, and JUnit XML |
| `description` | `string?` | Human-readable explanation |
| `severity` | `error` \| `warning` | Violation severity (defaults to `error`) |
| `machine` | `string?` | Target machine name |
| `on` | `string?` | Optional route filter (e.g. `"POST /api/orders/:id/retry"`) |
| `mcp` | `bool` | Restricts trace invariant evaluation to MCP traffic (defaults to `false`) |
| `scope` | `string` \| `string[]` | Parametric tracking scope key (e.g. `"session"` or `["origin", "path"]`) |
| `never` | `string?` | Forbidden state predicate or Past-LTL `"A after B"` ordering predicate |
| `always` | `string?` | Boolean invariant that must hold in every reachable state |
| `precedes` | `{ before, target, within? }` | Ordering constraint with optional Metric Temporal Logic `within` window |
| `eventually` | `{ trigger, target, within? }` | Liveness constraint (verified via Tarjan SCC / bounded worst-case response) |
| `terminal` | `string[]` | Declared valid terminal states (non-terminal sinks trigger `V031`) |
| `after` + `forbid_until` | `after: string`, `forbid_until: { elapsed, event }` | Temporal cool-down constraint forbidding `event` until `elapsed` passes after `after` |

## Exporting to Quint (`--export-quint`)

Need unbounded symbolic proofs in Apalache or randomized simulation in Quint? Export your declared `machines:` and `invariants:` as a valid **Quint (`.qnt`) module** with PascalCase Algebraic Data Type (ADT) state sum types, explicit clocks, and Past-LTL history monitors:

```bash
# Write directly to a .qnt file
ferrimock check mocks/orders.yaml --export-quint orders.qnt

# Or emit to stdout
ferrimock check mocks/orders.yaml --export-quint
```

Example generated Quint module:

```ts title="order.qnt"
// Auto-generated by ferrimock-verify TEFSM model checker
module FerrimockMachines {
  type OrderState = Draft | Paid | Shipped | Cancelled | Expired

  var order_state: OrderState
  var order_clock_ms: int
  var order_seen_shipped: bool

  action init = all {
    order_state' = Draft,
    order_clock_ms' = 0,
    order_seen_shipped' = false,
  }

  // Per-edge and per-timer transition actions + `action step = any { ... }`
  // Compiled `val inv_no_cancel_after_ship = ...` temporal invariants
}
```

In Node/Bun, pass `exportQuint: true` to `server.check()` or `services.check()` to retrieve the generated Quint specification on `report.quint`.
