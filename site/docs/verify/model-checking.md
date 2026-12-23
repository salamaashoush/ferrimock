# State Machines & Invariants

A `machines:` block describes a workflow. `invariants:` are rules it must never break. `ferrimock check` follows every path through the machine, including its timers and guards, and either proves each rule or shows a path that breaks it:

```yaml
machines:
  order:
    states:
      - { name: draft, on: { pay: paid } }
      - { name: paid, on: { ship: shipped, refund: refunded } }
      - { name: shipped }
      - { name: refunded }

invariants:
  - id: pay-before-ship
    machine: order
    precedes: { before: paid, target: shipped }
```

This is about the design. Whether your API follows it is a question for [`check conform`](/verify/conformance).

## What a Verdict Means

The checker follows **one instance of one machine**, for one property at a time. Its model contains every transition the engine might take: a transition whose guard it cannot decide is kept, not dropped.

| Verdict | Meaning |
|---|---|
| `proved` | The search closed: a finite set of states contains the start, is closed under every transition of the model, and has no step that breaks the property. The set is checked again, step by step, before the proof is issued. |
| `violated` | The engine did it. The trace was replayed on a private copy of your mocks and machines, on a clock the replay moves, and the property broke there. |
| `bounded_ok` | Nothing broke within `max_depth` steps or `max_states` states, and there was more to explore. |
| `unchecked` | Neither of the above, with the reason. |

A proof is about the machine as declared and the mocks that are loaded. It carries its assumption in the report: instances are moved only by those mocks, not by the admin API, a forced state or a reset. World records that use a machine as their lifecycle are not covered either.

These are reported as `unchecked` rather than guessed at:

- **Handlers.** A JavaScript or Rust handler, or a handler-driven SSE or WebSocket mock, can put any instance in any state. While one is loaded, no invariant is proved; violations that need no handler are still found.
- **Events computed at request time**, such as `machine_fire(machine="order", event=body_json.event)`. Every event of that machine is then assumed possible, so proofs still hold for all of them, and a violation that needs such an event is not confirmed.
- **Guards that cannot be decided**, see below.
- **Violations the engine does not reproduce**, for example because another mock answers the request, or because two mocks address different instances.

## Automatic Checks

These run without any `invariants:`:

| Code | Rule(s) | Severity | What It Finds |
|---|---|---|---|
| `V030` | `unreachable-state`, `undeclared-target` | `error` | No sequence of events and timers leads to a declared state, or a transition names a state that does not exist |
| `V031` | `non-terminal-deadlock` | `error` | Nothing leaves a reachable state that is not terminal. Without a `terminal:` invariant, a state that declares no transition counts as terminal |
| `V032` | `shadowed-timer` | `warning` | An `after:` timer another timer of the same state always beats, including one of equal length declared earlier |
| `V032` | `timer-cycle`, `timer-zeno-loop` | `error` | Timers that lead back to where they started; one read follows at most 32 of them |
| `V033` | `missing-state-handler` | `error` | A mock with `states:` answers 501 in a reachable state |
| `V034` | `invariant-*` | the invariant's own | An invariant was violated (`info` for `invariant-bounded-ok`) |
| `V034` | `invalid-invariant` | `error` | An invariant that checks nothing as written: an unknown state, event, field or machine, a predicate or duration that cannot be read, no property at all |
| `V035` | `unsatisfiable-guard` | `error` | No request can open a guard |
| `V036` | `tautological-guard` | `info` | A guard that holds for every request whose body has the objects it reads from |
| `U030` | `opaque-handler-*`, `reachability-unconfirmed`, `deadlock-unconfirmed`, `state-handler-unconfirmed`, `missing-state-handler`, `trace-only-invariant`, `scoped-invariant-unchecked`, `ambiguous-invariant-machine` | `info` | Something above that was not decided |
| `U030` | `unfired-event` | `warning` | A transition whose event no mock fires. Proofs do not cover it |
| `U034` | `undecided-invariant`, `client-dependent-liveness`, `vacuous-invariant`, `ambiguous-name` | `warning` | An invariant that was not decided, or that nothing on the machine ever puts to the test |
| `U035` | `opaque-guard` | `info` | A guard that was not decided |

## Time

Time is exact and in milliseconds. An event restarts the timer of the state it leads to, so an instance can stay in a state for up to one millisecond less than its earliest timer and then move on with a fresh one. Deadlines (`within:`) are checked against the longest such waits and cool-downs (`forbid_until:`) against the shortest. A `0ms` timer leaves before any event can arrive.

- **`eventually:` with `within:`** also has to hold for a client that does nothing. A state without a timer therefore breaks it.
- **`eventually:` without `within:`** is violated by a loop that never reaches the target, or by a dead end. It is proved only when timers alone get there. If it depends on the client sending another event, it is reported as `client-dependent-liveness`.

Counterexamples are shortest traces for the safety properties, and a stem plus a repeating loop (`counterexample.loopStart`) for liveness. `selfVerified` is `true` when every step was an HTTP request one of your mocks answered; it is `false` when no mock drives the machine and the trace was replayed on the machine directly.

## Guards and Predicates

Guards, and the predicates in invariants, are read as a subset of Tera: comparisons, `in` with a literal list, `is defined`, `is undefined`, `and`, `or`, `not`. They follow the engine's rules, for example that a query parameter is a string and comparing it with a number refuses the event.

A guard is decided by trying one value from every class its literals distinguish, with enough different values for the fields it compares with each other. It counts as unsatisfiable only when that covers every case. Arithmetic, filters, function calls, orderings across three or more body fields, and guards that outgrow the search budget are `opaque-guard`, and so is a guard a callback decides.

## `invariants:` Reference

A predicate is the name of a state, the name of an event, or an expression over `state` and the request that moved the machine (`body_json`, `body`, `headers`, `query`, `captures`, `method`, `path`, `uri`, `vars`, `key`). An expression that reads the request is evaluated on every request that moves the machine, and has no value when a timer does. An event comes before the state it leads to.

```yaml
machines:
  order:
    states:
      - name: draft
        on: { pay: paid, cancel: cancelled }
      - name: paid
        on: { ship: shipped, cancel: cancelled }
        after: { 60s: expired }
      - name: shipped
      - name: cancelled
      - name: expired

invariants:
  # 1. A forbidden state, or a forbidden order: `A after B`
  - id: no-cancel-after-ship
    description: "Orders cannot be cancelled after shipping"
    severity: error          # error (default) | warning
    machine: order
    never: "state == 'cancelled' after state == 'shipped'"

  # 2. Something that holds in every reachable state
  - id: known-status
    machine: order
    always: "state in ['draft', 'paid', 'shipped', 'cancelled', 'expired']"

  # 3. `before` has to happen before `target` (optionally at most `within` earlier)
  - id: pay-before-ship
    machine: order
    precedes:
      before: pay
      target: ship

  # 4. Once `trigger` holds, `target` follows (optionally at most `within` later)
  - id: paid-resolves-in-a-minute
    machine: order
    eventually:
      trigger: paid
      target: "state == 'shipped' or state == 'expired' or state == 'cancelled'"
      within: 60s

  # 5. The states an order may end in (V031)
  - id: order-terminals
    machine: order
    terminal: [shipped, cancelled, expired]
```

A cool-down needs both `after:` and `forbid_until:`:

```yaml
machines:
  job:
    states:
      - name: running
        on: { fail: backing_off }
      - name: backing_off
        after: { 5s: failed }
      - name: failed
        on: { retry: running }

invariants:
  - id: retry-cooldown
    machine: job
    after: fail
    forbid_until:
      elapsed: 5s
      event: retry
```

| Field | Type | Description |
|---|---|---|
| `id` | `string` (required) | Identifier used in diagnostics, SARIF `ruleId`, and JUnit XML |
| `description` | `string?` | Human-readable explanation |
| `severity` | `error` \| `warning` | Severity of a violation (defaults to `error`) |
| `machine` | `string?` | Target machine; may be left out when only one is declared |
| `never` | `string?` | Forbidden predicate, or `"A after B"` |
| `always` | `string?` | Predicate that never fails |
| `precedes` | `{ before, target, within? }` | Ordering constraint |
| `eventually` | `{ trigger, target, within? }` | Response constraint |
| `terminal` | `string[]` | States an instance may end in |
| `after` + `forbid_until` | `after: string`, `forbid_until: { elapsed, event }` | Forbids `event` until `elapsed` has passed since `after` |
| `on` | `string?` | Route the invariant is about (e.g. `"POST /api/orders/:id/retry"`); checked by `check trace` only |
| `mcp` | `bool` | About MCP traffic; checked by `check trace` only |
| `scope` | `string` \| `string[]` | Tracks the invariant per key; checked by `check trace` only |

Durations here are whole numbers with `us`, `ms`, `s`, `m`, `h` or `d`. A machine's own `after:` only takes `us`, `ms` and `s`.

## Exporting to Quint

The same transition system can be printed as a [Quint](https://quint-lang.org) module, to simulate it or to check it with Apalache:

```bash
# Write to a .qnt file
ferrimock export mocks/orders.yaml -o orders.qnt

# Or to stdout
ferrimock export mocks/orders.yaml -o orders.qnt
```

There is one action per transition and one set of monitor variables per invariant. `never`, `always`, `precedes`, `forbid_until` and bounded `eventually` become `val inv_...`, and unbounded `eventually` becomes `temporal prop_...`, which needs a fairness assumption of your choosing. What a request makes of a predicate over its fields is a nondeterministic choice among the combinations the guard allows. An invariant that cannot be exported is left out with a comment saying why.

```text title="order.qnt"
module FerrimockMachines {
  type OrderState = Draft | Paid | Shipped | Cancelled | Expired

  var order_state: OrderState
  var order_no_cancel_after_ship_open: bool
  var order_no_cancel_after_ship_ok: bool

  action init = all {
    order_state' = Draft,
    order_no_cancel_after_ship_open' = false,
    order_no_cancel_after_ship_ok' = true,
  }

  // One action per transition, then `action step = any { ... }`

  // never `state == 'cancelled' after state == 'shipped'`
  val inv_no_cancel_after_ship = order_no_cancel_after_ship_ok
}
```

When two machines share a state name, their constructors carry the machine's name (`OrderPending`, `RefundPending`).

In Node/Bun, pass `exportQuint: true` to `server.check()` or `services.check()` to get the module on `report.quint`.
