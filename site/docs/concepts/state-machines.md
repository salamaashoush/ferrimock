# State Machines

`ferrimock` includes first-class, named Extended Finite State Machines (EFSMs) declared under top-level `machines:`. They work across REST mocks, MCP tools, Entity World lifecycles (`world.states`), Tera templates, JS/QuickJS handlers, and the [`ferrimock-verify` timed EFSM model checker](/verify/model-checking).

## Declaring a Machine (`machines:`)

A machine defines its `states` (in initial-state-first order), per-state transitions (`on:`), global transitions (`machines.<name>.on:`), declarative Tera `guards:`, automatic timers (`after:`), and field emptiness invariants (`empty:`):

```yaml
machines:
  order:
    states:
      - name: draft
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

- **`empty:`** — Lists fields that must be null/absent while an entity sits in this state (e.g., an unshipped order cannot carry `shipped_at`). Enforced in the `World`, checked statically against non-nullable schema fields (`V021`), and verified on HAR traces (`V061`).
- **`guards:`** — Declarative Tera boolean expressions evaluated against the live request context (`body_json`, `headers`, `query`, `captures`, `vars`). Because guards are declarative data rather than opaque closures, `ferrimock check` can symbolically inspect and synthesize witnesses for them.
- **`after:`** — Automatic time-triggered transitions (`{ "5s": done }`). Real job lifecycles advance after elapsed duration rather than brittle poll counts, and timers reset cleanly on state exit.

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

- Omitting `key:` targets the machine's singleton instance (useful for circuit breakers or global rate-limit modes).
- Per-state `states:` entries support `body`, `json`, `template`, and `mcp` responses.
- If `fire:` is refused (no matching edge from the current state, or a guard returns `false`), `ferrimock` responds with HTTP `409 Conflict` JSON (or your custom `on_conflict:` response).

## Runtime Inspection & Control API (`/__ferrimock/machines`)

When the management API router is mounted (`api` feature), test harnesses and curl scripts can inspect, force-set, fire, and reset machines over HTTP:

| Method & Path | Purpose |
|---|---|
| `GET /__ferrimock/machines` | List all declared machines and state/edge coverage metrics |
| `GET /__ferrimock/machines/{name}` | Inspect machine definition (`states`, `globalOn`, `guards`) and live instances |
| `GET /__ferrimock/machines/{name}/{key}` | Read an instance's current `state`, `sinceMs`, and `allowedEvents` |
| `PUT /__ferrimock/machines/{name}/{key}` | Force-set an instance state (`{ "state": "paid" }`) for test setup |
| `POST /__ferrimock/machines/{name}/{key}/fire` | Fire an event (`{ "event": "ship" }`); returns `200` (`{ from, to }`) or `409` (`{ from, reason, guard, allowed }`) |
| `POST /__ferrimock/machines/reset` | Reset all machine instances and coverage counters between tests |

## Programmatic Access (Node/Bun, QuickJS & Tera)

**Node/Bun (`setupServer` / `FerrimockInterceptor`):**

```ts
server.machineState("order", "ord_1");           // "draft"
server.machineCan("order", "pay", "ord_1");      // true
server.machineFire("order", "pay", "ord_1");     // { moved: true, from: "draft", to: "paid" }
server.machineSet("order", "ord_1", "shipped");  // direct test setup
const cov = server.machineCoverage();            // visited states & edges
server.resetMachines();
```

**QuickJS scripted mocks (`scripting` feature):**

The embedded `machine` host binding exposes the same `state`, `can`, `fire`, `set`, and `reset` helpers inside `.js`/`.ts` mock files.

**Tera templates:**

Use `machine_state(machine="order", key=captures.id)` and `machine_fire(machine="order", event="pay", key=captures.id)` directly inside Tera templates.
