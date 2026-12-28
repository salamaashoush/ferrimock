# Checking an Implementation

`ferrimock check` proves things about the state machine you wrote down. `ferrimock check conform` finds out whether a running API follows it, and `ferrimock check learn` writes the machine down for you by talking to the API.

```mermaid
flowchart LR
  Model["machines: + invariants:"] -- "ferrimock check" --> Design["The design is right (proof)"]
  Model -- "ferrimock serve" --> Mock["A mock clients can use today"]
  Model -- "check conform URL" --> Impl["The implementation follows it (complete test)"]
  Impl -. "check learn" .-> Model
```

All of it reads the same file, so the mock your frontend uses, the design you proved and the backend you ship cannot drift apart unnoticed.

A spec validator looks at one response at a time. It cannot tell you that an order was shipped before it was paid, because both responses are valid. That is what this checks.

If all you have is an OpenAPI file, there is no workflow to follow yet. Test what the file does promise, creating, changing and deleting records one at a time and all at once, with `ferrimock check live URL api.yaml --sandbox --concurrency 8`, and let `check learn` write down the workflow.

## Quick start

```yaml
# orders.yaml
machines:
  order:
    states:
      - { name: draft, on: { pay: paid, cancel: cancelled } }
      - { name: paid, on: { ship: shipped, refund: refunded } }
      - { name: shipped }
      - { name: refunded }
      - { name: cancelled }

invariants:
  - { id: pay-before-ship, machine: order, precedes: { before: paid, target: shipped } }

conformance:
  order:
    create: { request: POST /orders, json: { total: 40 } }
    observe: { request: "GET /orders/{id}", state: $.status }
    events:
      pay: { request: "POST /orders/{id}/pay", json: { amount: 40 } }
      cancel: "POST /orders/{id}/cancel"
      ship: "POST /orders/{id}/ship"
      refund: { request: "POST /orders/{id}/refund", json: { amount: 40 } }
    delete: "DELETE /orders/{id}"
```

```bash
ferrimock check orders.yaml  # prove the design
ferrimock check conform http://127.0.0.1:8080 orders.yaml  # test the implementation
```

If the server ships unpaid orders:

```text
[error V100 conformance-deviation] order: ship: on a fresh instance, `ship` was accepted
(HTTP 200), but the model is in `draft` and expects refused; this breaks invariant `pay-before-ship`
```

:::warning
This creates, changes and deletes data. Point it at a test environment.
:::

Every test creates an instance of its own, and every later request has to contain that instance's identifier. A binding that does not is refused (`V104`), and an identifier the server hands out twice is left alone. Instances are deleted afterwards if `delete:` is known, and listed if they are not.

## What it does

| Step | Finds |
|---|---|
| **Complete suite** | Missing, extra and misrouted transitions, wrong states, ignored guards, and hidden states up to `--extra-states` |
| **Data tests** | Broken `rules:`, and bodies from `vary:` the server handles badly |
| **Random walks** | Trouble that needs a long history. Each step prefers what was tried least |
| **Races** | Every pair of events sent at the same time from every state. The answers and the final state have to match one order or the other |

Races are skipped when the server already deviates one request at a time.

Each deviation is run a second time before it is reported, and shortened by leaving out steps as long as it still fails. It names the `invariants:` that the server's own behaviour breaks and comes with a script that shows it (`--repro repro.sh`).

## What a clean run means

`V105 conformance-complete` is a precise statement, not a coverage figure:

> If the server answers the same requests the same way, and has at most *n + k* states per instance, it behaves exactly like the machine for these requests.

*n* is the number of states in the model and *k* is `--extra-states`. The suite reaches every state, follows it with every sequence of up to *k + 1* requests, and then identifies the state it ended in (the HSI method, a refinement of the W-method). It is a theorem that no server within that bound can pass it and still differ. The construction is checked against random machines in the test suite, and the whole tool against random servers with planted faults.

What the statement does not cover:

- **More hidden states than *k*.** A server that misbehaves on the tenth retry needs `--extra-states 9`. Each extra state multiplies the number of tests by the number of events.
- **Other inputs.** `amount: 40` was sent, `amount: 41` was not. Guards are tried on both sides. For more, use `vary:` with `rules:`, or [`check live`](/verify/trace-and-live) to fuzz bodies.
- **Interference between instances**, such as a limit per user.
- **Races.** Finding none is counted in `sampled_ok`. It is evidence, not a guarantee.

This is testing, with a known bound, so it is reported as `bounded_ok` and never as `proved`. Proving an implementation outright would need its source code.

## `conformance:` reference

| Key | Meaning |
|---|---|
| `create` | Starts an instance in the first state. `id:` is the JSONPath of its identifier (default: `id`, `uuid`, then the `Location` header). With `PUT: "/orders/{id}"` the client chooses it |
| `observe` | A `GET` that reads an instance. `state:` is the JSONPath of its state (default: `status`, `state`). `states:` maps a state to what the server calls it, one name or a list |
| `events` | The request that fires each event. `vary:` lists other bodies, merged into `json` |
| `delete` | Removes an instance after its test |
| `refusal` | Statuses that mean "not now". Any 4xx by default |
| `settle` | How long a read may lag behind, such as `500ms` |
| `clock` | Moves the server's clock by `{ms}`, see below |
| `rules` | Relations between values, see below |

Requests are written `METHOD: path`, with optional `json:` and `headers:`. `{id}` is the instance, `{uuid}` a fresh identifier.

### What is inferred

You can leave out what ferrimock can work out. An event comes from the mock whose `fire:` drives it, or from an operation such as `POST /orders/{id}/pay` in a document passed with `--openapi`. `create`, `observe`, `delete` and example bodies come from the document too. Events for which nothing was found are reported (`U100`), never dropped.

### Guards

When an event has a `guard:`, two requests are generated: one that opens it and one that does not. The second has to be refused. You do not write either.

### Data rules

```yaml
    events:
      refund:
        POST: "/orders/{id}/refund"
        json: { amount: 40 }
        vary: [{ amount: 1 }, { amount: 41 }]
    rules:
      - id: total-never-changes
        that: "after.total == created.total"
      - id: refund-within-payment
        on: [refund]
        that: "request.amount <= before.amount_paid"
```

`that:` is a Tera expression. In scope are `created` (the body the instance was created with), `request`, `response`, `before` and `after` (the instance around the event), `event` and `state`. The server may refuse a `vary:` body. If it accepts one, the rules judge the result.

### Timers

`after:` transitions can only be tested if the server's clock can be moved. Many test environments have an endpoint for that:

```yaml
    clock: { POST: /test/clock, json: { advance_ms: "{ms}" } }
```

Timers are then checked from both sides, so that one which fires too early or too late is found. Tests run one at a time, because the clock is shared. Without `clock:` the timed transitions are reported as untested.

## Learning the machine

```bash
ferrimock check learn http://127.0.0.1:8080 --machine order --openapi api.yaml -o learned.yaml
```

```yaml
machines:
  order:
    states:
      - { name: "draft", on: { "cancel": "cancelled", "pay": "paid" } }
      - { name: "cancelled" }
      - { name: "paid", on: { "refund": "refunded", "ship": "shipped" } }
      - { name: "refunded" }
      - { name: "shipped" }
```

This is Angluin's L\* algorithm for Mealy machines, with the complete suite above deciding whether a guess is right. The result carries the same guarantee as a clean `conform` run.

Use it to get a first model of an API that has none, then read it: a transition that should not be there is a bug you found without writing a test. Add `invariants:` and run `ferrimock check` on it to have that done for you.

States that look alike but behave differently get a number, such as `paid_2`, and are pointed out. They are often how a bug shows itself.

Learning needs a deterministic server. If it reports that the same requests were answered differently, instances probably share something, such as a limit per user. Try `--workers 1`.

## In CI

```yaml
steps:
  - run: ./start-test-server &
  - run: ferrimock check mocks/orders.yaml --strict
  - run: ferrimock check conform http://127.0.0.1:8080 mocks/orders.yaml --strict
```

`--strict` fails the run on unbound events and untested timers. The order API in [`examples/conformance`](https://github.com/salamaashoush/ferrimock/tree/main/examples/conformance) takes 259 tests and about 4,200 requests, which is well under a second for a local server.

If a run against a local server on Linux is slow, look for 40 ms per request: a server that sends the headers and the body in two writes waits for a delayed acknowledgement each time. Set `TCP_NODELAY`; in Python's `http.server` that is `disable_nagle_algorithm = True` on the handler.

## Node and Bun

```ts
import { services } from "ferrimock";

const report = await services.checkConformance({
  targetUrl: "http://127.0.0.1:8080",
  file: "mocks/orders.yaml",
});
if (!report.ok) throw new Error(JSON.stringify(report.findings, null, 2));

const learned = await services.learnMachine({
  targetUrl: "http://127.0.0.1:8080",
  machine: "order",
  openapi: ["api.yaml"],
});
console.log(learned.yaml);
```

## Codes

| Code | Rule | Meaning |
|---|---|---|
| `V100` | `conformance-deviation` | The server and the machine disagree |
| `V101` | `conformance-race` | Two simultaneous events had an outcome that neither order gives |
| `V102` | `conformance-data-rule` | A rule under `rules:` does not hold |
| `V103` | `conformance-server-error` | A step was answered with a 5xx |
| `V104` | `invalid-conformance` | The binding is wrong, or could touch data it did not create |
| `V105` | `conformance-complete` | The complete suite passed, with its bound. Informational |
| `U100` | several | Not checked: unbound events, timers without a clock, nondeterministic answers, instances left behind. An unreachable server fails the run |

## Reading

- T. S. Chow, *Testing Software Design Modeled by Finite-State Machines*, 1978 (the W-method)
- G. Luo, A. Petrenko, G. v. Bochmann, *Selecting Test Sequences for Partially-Specified Nondeterministic Finite State Machines*, 1994 (HSI)
- F. Vaandrager, I. Melse, [*New Fault Domains for Conformance Testing of Finite State Machines*](https://arxiv.org/abs/2410.19405), 2025
- D. Angluin, *Learning Regular Sets from Queries and Counterexamples*, 1987
- J. Bornholt et al., [*Using Lightweight Formal Methods to Validate a Key-Value Storage Node in Amazon S3*](https://www.cs.utexas.edu/~bornholt/papers/shardstore-sosp21.pdf), 2021
- A. J. J. Davis et al., [*eXtreme Modelling in Practice*](https://arxiv.org/abs/2006.00915), 2020
