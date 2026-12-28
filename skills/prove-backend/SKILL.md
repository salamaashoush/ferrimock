---
name: prove-backend
description: Test a running API against the workflow it is meant to follow, with ferrimock. Use when you have written or changed a server whose records move through states (orders, payments, subscriptions, tickets, approvals), when asked whether a backend is correct, or when looking for races and transitions that should be refused.
---

# Prove a backend

Your own tests repeat your own assumptions. Here you write the workflow down as a **model**, and `ferrimock check conform` generates every test needed to tell the server from the model, simultaneous requests included.

It creates, changes and deletes records. Run it against a server you started for this, on a scratch database.

## 1. Write the model from the requirements

Take the states and moves from the ticket, the README or the user, **before reading the handler code**. A model copied from the code agrees with its bugs. Ask the user about any move the requirements leave open.

```yaml
# order.conform.yaml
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

- The first state is where a new record starts. A move that is not listed has to be refused with a 4xx.
- `states:` under `observe` maps names that differ: `states: { cancelled: [canceled, void] }`.
- Amounts and other data go in `rules:`, checked around every accepted event: `- { id: total-is-kept, that: "after.total == before.total" }`. `created`, `request`, `response`, `before` and `after` are there to compare.

Done when every state and every move in the requirements is in the file, and `ferrimock check order.conform.yaml` exits 0. That proves the invariants of the model itself.

## 2. Run it

```bash
ferrimock check conform http://127.0.0.1:8080 order.conform.yaml
```

Read the exit code and the codes in the report:

| Code | Meaning |
|---|---|
| `V100` | A request was answered against the model. The steps to repeat it are printed |
| `V101` | Two requests at once gave what no order of them could |
| `V102` | A `rules:` entry was broken |
| `V103` | The server crashed |
| `V104` | The model file is wrong |
| `V105` | The whole suite ran and passed |
| `U100` | Something was not tested, and why |

## 3. Fix the server and run it again

One finding hides others: races, for one, are only tried on a server that behaves one request at a time. Fix the cause and run the whole check after each fix.

- `V101`: make the check and the write one step (`UPDATE ... WHERE id = ? AND status = 'draft'`, then look at the number of rows changed), or lock the row.
- When the server looks right and the model wrong, go back to the requirements. Change the model only for what they say, and tell the user which line you changed and why.

Done when the run exits 0 **and** reports `V105`, with every `U100` either gone or explained to the user.

## Without a workflow

If records are only created, changed and deleted, use the API description instead:

```bash
ferrimock check live http://127.0.0.1:8080 api.yaml --sandbox --concurrency 8
```

## What to tell the user

Quote the `V105` line: it states the bound under which the server is equal to the model. Everything outside it was sampled. Keep the model in the repository and add the command to CI.

`ferrimock` missing: `npm install -g @ferrimock/cli`. Timers, settling reads, authentication and server clocks: https://salamaashoush.github.io/ferrimock/verify/conformance.
