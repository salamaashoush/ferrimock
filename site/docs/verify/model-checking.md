# Timed EFSM Model Checking & Invariants

`ferrimock-verify` compiles every declared `machines:` block — along with the routes that `when:`/`fire:` it and any top-level `invariants:` — into a **Timed Extended Finite State Machine (TEFSM)** model (`tefsm.rs`) and exhaustively explores it for deadlocks, unreachable states, guard bugs, safety counterexamples, and liveness lassos.

## Automatic Checks (Zero `invariants:` Required)

Even if you never write an `invariants:` block, `ferrimock check` automatically verifies every declared machine:

| Code | Rule | What It Proves / Finds |
|---|---|---|
| `V030` | `unreachable-state` | A declared state cannot be reached from the initial state via any sequence of events or `after:` timers |
| `V031` | `non-terminal-deadlock` / `unknown-terminal-state` | A reachable non-terminal state has zero enabled outgoing transitions (or a declared `terminal:` state does not exist) |
| `V032` | `missing-state-handler` / `shadowed-timer` | A `when:`/`states:` mock omits a reachable state, or a longer `after:` timer is shadowed by an earlier unconditional timer on the same state |
| `V035` | `unsatisfiable-guard` | A Tera `guard:` expression can never evaluate to `true` (synthesized witness fails) |
| `V036` | `tautological-guard` | A Tera `guard:` expression always evaluates to `true` (dead branch / logic typo) |
| `U030`..`U035` | `opaque-guard` / `unchecked-invariant` | Explicitly flags opaque handlers or external guard predicates that cannot be solved statically |

### Timed Semantics & Counterexample Synthesis

- **Timer-Reset Semantics:** Entering a state starts its `after:` timers from `0`; leaving the state resets them cleanly.
- **Guard Witness Synthesis:** For declarative Tera guards (e.g., `body_json.amount > 0`), the checker synthesizes concrete request payloads satisfying (and falsifying) the guard so counterexamples contain runnable HTTP steps with `advanceClockMs`.
- **BFS Minimal Safety Counterexamples:** Breadth-first search guarantees the shortest possible violating sequence.
- **Tarjan SCC Liveness Lassos:** For `eventually:` properties, Tarjan's strongly connected components algorithm detects infinite cycles that never reach the target state, outputting a stem + loop (`loopStart`) lasso counterexample.

## Complete `invariants:` YAML Reference

Declare business and protocol invariants at the top level of your collection file under `invariants:`:

```yaml
invariants:
  # 1. Safety: forbidden predicate / state ordering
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

  # 4. Liveness: once `trigger` holds, `target` must eventually occur
  - id: paid-eventually-resolves
    machine: order
    eventually:
      trigger: "state == 'paid'"
      target: "state == 'shipped' or state == 'expired' or state == 'cancelled'"
      within: "60s"

  # 5. Terminal states for deadlock-freedom checks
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
| `id` | `string` (required) | Unique identifier reported in diagnostics, SARIF, and JUnit |
| `description` | `string?` | Human-readable explanation |
| `severity` | `error` \| `warning` | Defaults to `error` |
| `machine` | `string?` | Target machine name |
| `on` | `string?` | Optional route pattern (e.g. `"POST /api/orders/:id/refund"`) |
| `mcp` | `bool` | Applies the invariant to MCP tool/session interactions |
| `scope` | `string` \| `string[]` | Tracking scope key (e.g. `"session"` or `["origin", "path"]`) |
| `never` | `string?` | Forbidden state/transition predicate |
| `always` | `string?` | Boolean invariant that must hold in all reachable states |
| `precedes` | `{ before, target, within? }` | Ordering constraint |
| `eventually` | `{ trigger, target, within? }` | Liveness constraint (verified via Tarjan SCC) |
| `terminal` | `string[]` | Declared valid terminal states (non-terminal sinks trigger `V031`) |
| `after` + `forbid_until` | `after: string`, `forbid_until: { elapsed, event }` | Temporal cool-down constraint |

## Exporting to Quint (`--export-quint`)

Need to feed your state machines into Apalache or Quint's simulator for unbounded symbolic proofs? Export your declared `machines:` and `invariants:` as a clean, typed **Quint (`.qnt`) ADT specification**:

```bash
# Write to a file
ferrimock check mocks/orders.yaml --export-quint orders.qnt

# Or print directly to stdout
ferrimock check mocks/orders.yaml --export-quint
```

In Node/Bun, pass `exportQuint: true` to `server.check()` or `services.check()` to retrieve the generated Quint spec on `report.quint`.
