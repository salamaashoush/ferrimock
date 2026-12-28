# State Machines

`ferrimock` includes first-class, named Extended Finite State Machines (EFSMs) declared under top-level `machines:`. They work across REST mocks, MCP tools, Entity World lifecycles (`world.states`), Tera templates, Rust, Node/Bun, QuickJS scripts, and the [`ferrimock-verify` timed EFSM model checker](/verify/model-checking).

## Declaring a Machine (`machines:`)

A machine defines its `states` (at least 2 states, initial state first; names cannot contain `#`), per-state transitions (`on:`), global transitions (`machines.<name>.on:`), declarative Tera `guards:`, automatic timers (`after:`), population weights (`weight:`), and field emptiness invariants (`empty:`):

```yaml live
machines:
  order:
    states:
      - name: draft
        on:
          pay: { target: paid, guard: positive_amount }
      - name: paid
        on: { ship: shipped }
        after: { "30s": expired }
      - name: shipped
      - name: expired
    guards:
      positive_amount: "body_json.amount > 0"

mocks:
  - id: get-order
    match: "GET /orders/:id"
    when: { machine: order, key: "{{ captures.id }}" }
    states:
      draft: { json: { status: draft } }
      paid: { json: { status: paid } }
      shipped: { json: { status: shipped } }
      expired: { status: 410, json: { status: expired } }

  - id: pay
    match: "POST /orders/:id/pay"
    fire: { machine: order, event: pay, key: "{{ captures.id }}" }
    response: { json: { status: paid } }

  - id: ship
    match: "POST /orders/:id/ship"
    fire: { machine: order, event: ship, key: "{{ captures.id }}" }
    response: { json: { status: shipped } }
```

```http
### Status
GET /orders/42

### Pay
POST /orders/42/pay

{ "amount": 20 }

### Ship
POST /orders/42/ship
```

Ship before you pay, or pay twice, and the answer is `409`. Pay and wait half a minute, and the order has expired.

Everything a machine can have:

```yaml
machines:
  order:
    states:
      - name: draft
        weight: 2.0                   # relative population weight when attached to world.states
        empty: [paid_at, shipped_at]
        on:
          pay:
            target: paid
            guard: positive_amount
      - name: paid
        empty: [shipped_at]
        on:
          ship: shipped
        after:
          "30s": expired
      - name: shipped
      - name: cancelled
      - name: expired
    on:
      # Global event available from every state unless overridden on that state
      cancel: cancelled
    guards:
      positive_amount: "body_json.amount > 0"
```

```mermaid
stateDiagram-v2
  [*] --> draft
  draft --> paid : "pay [positive_amount]"
  paid --> shipped : ship
  paid --> expired : "after 30s"
  draft --> cancelled : cancel
  paid --> cancelled : cancel
```

### Key Primitives

- **Global `on:` vs per-state `on:`** — Edges declared on `machines.<name>.on` are reachable from every state unless a state defines an edge with the same event name. Every edge target is validated at load time so typos fail fast.
- **`empty:`** — Lists fields that must be null/absent while an entity sits in this state (e.g., an unshipped order cannot carry `shipped_at`). Enforced in the `World`, checked statically against non-nullable schema fields (`V021`), and verified on HAR traces (`V061`).
- **`guards:`** — Declarative Tera boolean expressions evaluated against the live request context (`body_json`, `headers`, `query`, `captures`, `vars`). Because guards are declarative data rather than opaque closures, `ferrimock check` can symbolically inspect and synthesize witnesses for them.
- **`after:`** — Automatic time-triggered transitions (`{ "5s": done }`). Real job lifecycles advance after elapsed duration rather than brittle poll counts, and timers reset cleanly on state exit.
- **`weight:`** — Controls the relative share of seeded entities starting in each state when a machine is bound via `world.states` (default `1.0`).

## Binding Routes: `when:`, `states:`, `fire:`, `on_conflict:`

Reading state and mutating state are intentionally distinct verbs so safe `GET` routes never accidentally mutate a lifecycle:

```yaml
mocks:
  # Read current state for instance key `{{ captures.id }}`
  - id: get-order-status
    match: "GET /api/orders/:id"
    when:
      machine: order
      key: "{{ captures.id }}"
    states:
      draft:
        status: 200
        json: { status: "draft", canPay: true }
      paid:
        status: 200
        json: { status: "paid", canShip: true }
      shipped:
        status: 200
        json: { status: "shipped" }
      cancelled:
        status: 200
        json: { status: "cancelled" }
      expired:
        status: 410
        json: { status: "expired" }

  # Fire an event before answering; refused transitions emit 409 Conflict (or custom on_conflict)
  - id: pay-order
    match: "POST /api/orders/:id/pay"
    fire:
      machine: order
      event: pay
      key: "{{ captures.id }}"
    response:
      status: 200
      template: '{"id":"{{ captures.id }}","status":"paid"}'
    on_conflict:
      status: 409
      json:
        error: "Order cannot be paid in its current state or amount is invalid"
```

- Omitting `key:` targets the machine's singleton instance (ideal for circuit breakers or global rate-limit modes).
- Per-state `states:` entries support `body`, `json`, `template`, and `mcp` responses.
- If `fire:` is refused (no matching edge from the current state, or a guard returns `false`), `ferrimock` responds with HTTP `409 Conflict` JSON (or your custom `on_conflict:` response).

## Runtime Inspection & Control API (`/__ferrimock/machines`)

A Rust server that mounts the management router (`api` feature) lets tests inspect and drive machines over HTTP. `ferrimock serve` does not have these endpoints; there, use the mocks that `fire:` events:

| Method & Path | Purpose |
|---|---|
| `GET /__ferrimock/machines` | List all declared machines and state/edge coverage metrics |
| `GET /__ferrimock/machines/{name}` | Inspect machine definition (`states`, `globalOn`, `guards`) and live instances |
| `GET /__ferrimock/machines/{name}/{key}` | Read an instance's current `state`, `sinceMs`, and `allowedEvents` |
| `PUT /__ferrimock/machines/{name}/{key}` | Force-set an instance state (`{ "state": "paid" }`) for test setup |
| `POST /__ferrimock/machines/{name}/{key}/fire` | Fire an event (`{ "event": "ship" }`); returns `200` (`{ from, to }`) or `409` (`{ from, reason, guard, allowed }`) |
| `POST /__ferrimock/machines/reset` | Reset all machine instances and coverage counters between tests |

## Programmatic Access (Rust, Node/Bun, QuickJS & Tera)

### Rust (`ferrimock::core::machine::Machines`)

```rust
use std::sync::Arc;
use ferrimock::engine::MockRegistry;
use ferrimock::types::RequestContext;

let registry = MockRegistry::new();
let machines = registry.machines();

// Register a declarative Tera guard or a Rust predicate guard
machines.register_expr_guard("order", "positive_amount", "body_json.amount > 0");
machines.register_guard("order", "vip_only", Arc::new(|_key: &str, ctx: Option<&RequestContext>| {
    ctx.is_some_and(|c| c.headers.get("x-tier").map(String::as_str) == Some("vip"))
}));

// Drive and inspect instances
assert_eq!(machines.state_of("order", "ord_1").as_deref(), Some("draft"));
machines.force_state("order", "ord_1", "paid")?;
let allowed = machines.allowed_events("order", "ord_1");
let coverage = machines.coverage();
machines.reset();
```

### Node/Bun (`setupServer` / `FerrimockInterceptor`)

```ts
server.machineState("order", "ord_1");           // "draft"
server.machineCan("order", "pay", "ord_1");      // true
server.machineFire("order", "pay", "ord_1");     // { moved: true, from: "draft", to: "paid" }
server.machineSet("order", "ord_1", "shipped");  // direct test setup
const cov = server.machineCoverage();            // visited states & edges
server.resetMachines();
```

### QuickJS Scripted Mocks (`scripting` feature)

The embedded `machine` host global exposes:
- `machine.state(name, key?)`
- `machine.can(name, event, key?)`
- `machine.fire(name, event, key?)` — returns `{ ok, status, from, to?, guard?, allowed? }`
- `machine.set(name, key, state)` (or keyless `machine.set(name, state)`)
- `machine.guard(name, guardName, exprOrFn)` — accepts either a Tera expression string or a JS predicate `(key) => boolean`
- `machine.coverage()` and `machine.reset()`

### Tera Templates

All five state-machine helpers are available inside `response.template`:
- `machine_state(machine="order", key=captures.id)` — read state without mutating
- `machine_can(machine="order", event="pay", key=captures.id)` — check whether edge + guard hold
- `machine_fire(machine="order", event="pay", key=captures.id)` — fire event (errors on refusal)
- `machine_try_fire(machine="order", event="pay", key=captures.id)` — fire event and return structured result without throwing
- `machine_reset(machine="order")` — reset machine instances
