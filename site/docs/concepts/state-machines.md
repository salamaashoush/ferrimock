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
    machine: { name: order, key: "{{ captures.id }}" }
    responses:
      draft: { json: { status: draft } }
      paid: { json: { status: paid } }
      shipped: { json: { status: shipped } }
      expired: { status: 410, json: { status: expired } }

  - id: pay
    match: "POST /orders/:id/pay"
    machine: { name: order, key: "{{ captures.id }}", fire: pay }
    response: { json: { status: paid } }

  - id: ship
    match: "POST /orders/:id/ship"
    machine: { name: order, key: "{{ captures.id }}", fire: ship }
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

## Answering by a State

`machine` names the machine, and `key` which one of them it is. With `responses` a mock has an answer for each state. With `fire` the request is an event, and `refused` is the answer where that is not allowed now. Reading and moving are two things, so that a `GET` never changes anything by accident:

```yaml
mocks:
  # Read current state for instance key `{{ captures.id }}`
  - id: get-order-status
    match: "GET /api/orders/:id"
    machine: { name: order, key: "{{ captures.id }}" }
    responses:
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

  # An event, before it is answered
  - id: pay-order
    match: "POST /api/orders/:id/pay"
    machine: { name: order, key: "{{ captures.id }}", fire: pay }
    response:
      status: 200
      template: '{"id":"{{ captures.id }}","status":"paid"}'
    refused:
      status: 409
      json:
        error: "Order cannot be paid in its current state or amount is invalid"
```

- Without a `key` there is one for all, which is what a circuit breaker or a maintenance mode is.
- A response in `responses` has `json`, `text`, `template` or `mcp`.
- Without `refused` the answer is a `409` that says where the machine is and what it allows.

If the states are those of a record, let [the records](/concepts/records#states) have them: `states` in the `world`, and `actions` in `serve`. Then lists, `PATCH` and GraphQL follow the same rules.

## Runtime Inspection & Control API (`/__ferrimock/machines`)

A Rust server that mounts the management router (`api` feature) lets tests inspect and drive machines over HTTP. `ferrimock serve` does not have these endpoints; there, use mocks with `fire`:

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

### JavaScript

`machine` is the same in Node, Bun, the browser, and in mock files that are scripts. It shares its machines with the mock files:

```ts
import { http, HttpResponse, machine } from "ferrimock";

machine.define("parcel", { packed: { send: "sent" }, sent: { arrive: "home" }, home: {} });

export const handlers = [
  http.post("/parcels/:id/:event", ({ params }) => {
    const moved = machine.fire("parcel", params.event as string, params.id as string);
    return HttpResponse.json(moved, { status: moved.ok ? 200 : 409 });
  }),
];
```

| | |
|---|---|
| `define(name, states)` | Short as here, or all that a file has: `{ states, on, guards }` |
| `state(name, key?)` | Where it is, or `undefined` if there is no such machine |
| `can(name, event, key?)` | Whether `fire` would move it |
| `fire(name, event, key?)` | `{ ok: true, status: "moved", from, to }`, or `{ ok: false }` with `status: "no_edge"` and what is `allowed`, or with `status: "refused"` and the `guard` |
| `set(name, key, state)` | Put it there, whatever leads there. For the start of a test |
| `guard(name, guard, holds)` | An expression, or a function of the key |
| `coverage()` | States and edges that were reached, and those that were not |
| `reset()` | All of them back to where they start |

### Tera Templates

All five state-machine helpers are available inside `response.template`:
- `machine_state(machine="order", key=captures.id)` — read state without mutating
- `machine_can(machine="order", event="pay", key=captures.id)` — check whether edge + guard hold
- `machine_fire(machine="order", event="pay", key=captures.id)` — fire event (errors on refusal)
- `machine_try_fire(machine="order", event="pay", key=captures.id)` — fire event and return structured result without throwing
- `machine_reset(machine="order")` — reset machine instances
