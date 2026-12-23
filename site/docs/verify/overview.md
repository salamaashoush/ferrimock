# Formal Verification

`ferrimock check` answers questions that example-based tests cannot, such as "can an order *ever* ship unpaid?" and "is there *any* request this mock answers?"

## Which question do you have?

| Question | Command | Kind of answer |
|---|---|---|
| Can every mock be reached? Does it send valid JSON? Does it fit the spec? | `ferrimock check ./mocks --openapi api.yaml` | Proof |
| Is my workflow right? Can a refunded order still ship? | `ferrimock check orders.yaml` | Proof |
| Does my real API follow that workflow? | `ferrimock check conform URL orders.yaml` | Complete test |
| What workflow does this API have? | `ferrimock check learn URL --openapi api.yaml` | Learned model |
| Does my real API still agree with its spec and my mocks? | `ferrimock check live URL ./mocks` | Test |
| Did anything go wrong in this recorded session? | `ferrimock check trace session.har ./mocks` | Test |
| Would this new spec version break clients? | `ferrimock check spec old.yaml new.yaml` | Proof |
| Is this MCP server or LLM endpoint correct? | `ferrimock check mcp URL`, `ferrimock check ai URL` | Test |

## A first run

```yaml
machines:
  order:
    states:
      - { name: draft, on: { pay: paid } }
      - { name: paid, on: { ship: shipped } }
      - { name: shipped }
      - { name: cancelled }
    on: { cancel: cancelled }

invariants:
  - id: shipped-orders-stay-shipped
    machine: order
    never: "state == 'cancelled' after state == 'shipped'"

mocks:
  - id: get-order
    match: "GET /orders/:id"
    response: { json: { id: "1", status: draft } }
  - id: export-orders
    match: "GET /orders/export"
    priority: 50
    response: { body: "id,status" }
```

This file loads and serves without complaint, and has two mistakes:

```text
FAIL  5 proved, 2 violated  (18ms)
  [error V002 shadowed-mock] export-orders: mock `export-orders` (priority 50) is shadowed and
  unreachable; every matching request is intercepted by [get-order]
    witness (self-verified): Request GET /orders/export matches `export-orders` but is intercepted by [get-order]

  [error V034 invariant-never] shipped-orders-stay-shipped: invariant violated on `order`
    timeline:
      order: draft --pay--> paid
      order: paid --ship--> shipped
      order: shipped --cancel--> cancelled (via global on.cancel)
```

No test had to guess either case. The first is found by comparing the sets of requests both mocks accept, the second by following every path through the machine. Each finding shows a concrete request or path, so you can check it yourself.

To fix them, give `export-orders` a priority above `100`, and move `cancel` from the global `on:` to the states that allow it.

## Reading the result

| Verdict | Meaning | Fails the run |
|---|---|---|
| `violated` | Something is wrong, and here is an example | Yes. Warnings do not with `--lenient` |
| `proved` | Holds for every case, not only the ones tried | No |
| `bounded_ok` | Holds up to a stated bound, such as a number of steps or hidden states | No |
| `sampled_ok` | Nothing wrong in what was tried. Says nothing about the rest | No |
| `unchecked` | Could not be decided, and why | Only with `--strict` |

`proved` and `sampled_ok` are never mixed up: whatever watches traffic or tries inputs cannot report `proved`, however many requests it sent.

Two findings always fail, so that a run which checked nothing cannot look like success: `E001` (nothing was decided, for example because the directory is empty) and `E002` (a file could not be loaded).

Use `--strict` in CI when a green run has to mean that everything was decided.

## What it can and cannot tell you

A proof is about **what you wrote**: these mocks, this machine, this spec. It covers every request and every order of events, and it cannot tell you whether you wrote down the right thing.

A proof says nothing about **your backend**. That is running code, and showing that it follows the model takes requests. `check conform` sends a set of requests that is complete up to a stated bound, which is the strongest statement possible without reading the source. See [Checking an Implementation](/verify/conformance).

So the usual order is: write the workflow, prove it, let clients build against the mock, and test the backend against the same file.

## Pages

- [Routing, Contracts & World](/verify/static-proofs): dead mocks, response contracts, template safety, breaking spec changes
- [State Machines & Invariants](/verify/model-checking): writing rules about a workflow and proving them
- [Checking an Implementation](/verify/conformance): conformance and learning
- [Recordings & Live Servers](/verify/trace-and-live): HAR traces, comparing with a live API, concurrency
- [MCP & AI Servers](/verify/mcp-ai-oracles): protocol checks
- [Codes](/verify/codes): every finding

## In CI

```yaml
name: Check mocks
on: [pull_request]
permissions:
  contents: read
jobs:
  check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: salamaashoush/ferrimock@v0.13.0
        with:
          path: mocks
          openapi: api.yaml
```

Every error and warning is shown in the pull request, at the line it is about. The action needs no permission beyond reading the repository.

To check your server as well, start it in an earlier step:

```yaml
      - run: npm start &
      - uses: salamaashoush/ferrimock@v0.13.0
        with:
          command: conform
          url: http://127.0.0.1:8080
          path: orders.yaml
```

Elsewhere, install `@ferrimock/cli` from npm and run `ferrimock check`. `--format junit` suits most CI systems, `--format sarif` code scanning, and `--format json` scripts.

To adopt it on a project that already has findings, accept them one by one with `--accept V004` or `--accept shadowed-mock`. Accepted findings stay visible and stop failing the run. `--lenient` does the same for all warnings.

`--repro repro.sh` writes a script that reproduces every finding. Name it `.test.ts`, `.rs` or `.har` for the other forms.

## From code

In a test, `server.check()` looks at the handlers that are loaded. `services.check()` looks at files:

```ts
import { services } from "ferrimock";

const report = await services.check({
  dir: "./mocks",
  openapi: ["./api.openapi.yaml"],
  includeText: true,
});

if (!report.ok) throw new Error(report.text);
```

`server.verify(id, count)` is something else: it asserts how often a mock was called.

```rust
use ferrimock::engine::MockRegistry;
use ferrimock_verify::Verifier;

fn check(registry: &MockRegistry) -> anyhow::Result<()> {
    let report = Verifier::new(registry)
        .with_openapi_str(&std::fs::read_to_string("api.openapi.yaml")?)?
        .run();
    anyhow::ensure!(report.is_ok(), "{}", report.render_text());
    Ok(())
}
```

## Why a proof can be trusted

A `Proof` cannot be constructed directly. It takes evidence, and the evidence is checked on its own first:

| Evidence | Shows | Checked by |
|---|---|---|
| `replayed` | Something can happen | Running the request on the real matcher |
| `closedStateSet` | No request does this | A set of automaton states that holds the start, is closed under every step, and has no accepting state |
| `inductiveInvariant` | A bad state is never reached | A set of machine states that holds the start, is closed under every step, and has no bad state |
| `exhaustive` | A finite set has a property | Evaluating every element |
| `derivation` | One schema is contained in another | A chain of named rules, each sound on its own |

### The part that is itself proved

The checks behind the second and third row are one small file, `crates/ferrimock-verify/src/kernel.rs`. From version 0.14, [Verus](https://github.com/verus-lang/verus) proves that Rust code correct, for inputs of any size and without assumptions:

- If it says that an automaton accepts nothing, there is no word that the automaton accepts.
- If it confirms the automaton of a pattern, that accepts exactly the words of the nondeterministic one it was made from.
- If it confirms a combination of two automata, or a smaller version of one, that accepts exactly the words it should.
- If it says that a state machine never meets a bad state, no run of the machine does.

What builds automata and searches machines is much larger, and it is not proved. It does not have to be: its results only count once the kernel has confirmed them. A mistake there leads to `unchecked`, not to a false `proved`.

`scripts/verify-kernel.sh` runs the proof. `scripts/verify-kernel-mutants.py` breaks the kernel in 41 places, one at a time, and the proof has to fail each time. Both run for every pull request. The reasoning is also written down in [Lean](https://lean-lang.org), in `proofs/Certificates.lean`.

### The part that is tested

These steps are ordinary Rust, and a mistake in one of them could still make a proof wrong:

- reading your mocks and turning them into a model
- translating patterns into nondeterministic automata
- the rules of `derivation`, and what counts as a step of a state machine

The Rust compiler, its standard library, and Verus with its solver are taken as they are.

They are compared with the real engine in every pull request: every URL pattern of up to three parts on every short request line, and generated mocks, machines and schemas. Every night this goes deeper, and [fuzzers](https://github.com/salamaashoush/ferrimock/tree/main/fuzz) run as well. `report.proofs` lists each proof with its evidence and assumptions.

There is no SMT solver. What would need one is reported as `unchecked`.
