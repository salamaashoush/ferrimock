# Learn an API From Its Traffic

A recording has the answers to the requests that were made. An application under test makes others: it creates an order and then lists the orders. `ferrimock learn` finds out from the traffic what the API behind it is about, and writes the mocks that you would have written.

```bash
ferrimock learn https://api.example.com -o mocks
```

This stands in front of the server at `http://127.0.0.1:3010`. Point your application there, click through what matters, and press Ctrl-C. Then the server is no longer needed:

```bash
ferrimock serve mocks
```

A recording that you have already does as well, from the network panel of a browser, Playwright, or `ferrimock proxy --record`:

```bash
ferrimock learn session.har -o mocks
```

## What it writes

`records.ts` has what there is:

```ts
import { world } from "ferrimock";
import records from "./seed.json" with { type: "json" };

export const { Customer, Order } = world.define({
  types: {
    Customer: { id: "integer", name: "string", email: "email" },
    Order: { id: "integer", status: ["open", "paid", "shipped"], total: "number", customer: "Customer(id, name)" },
  },
  records,
  counts: { Order: 148 },
  states: { "Order.status": { open: { pay: "paid" }, paid: { ship: "shipped" }, shipped: {} } },
});
```

`handlers.ts` has what is served where:

```ts
import { http, HttpResponse, serve } from "ferrimock";
import { Customer, Order } from "./records.js";

export const handlers = [
  ...serve(Customer, { at: "/v1/me", record: 7, only: ["get"] }),
  ...serve(Order, {
    at: "/v1/orders",
    only: ["list", "get", "create"],
    list: {
      answer: { data: "Order(id, status, total)[]", total: "integer", next_cursor: "string | null" },
      query: { cursor: "string", limit: "integer", status: "string" },
    },
    errors: { 404: { error: "not_found" }, 409: { error: "wrong_state" } },
    actions: { pay: {}, ship: {} },
  }),
  http.get("/v1/config", () => HttpResponse.json({ currency: "EUR", beta: false })),
];
```

| File | |
|---|---|
| `records.ts` | The types, how they belong together, and where their states lead |
| `handlers.ts` | The routes, and the answers that are about no record |
| `seed.json` | The records as they were when the recording began |
| `report.md` | What is certain and what is guessed |
| `recorded.yaml` | Answers that no handler can give, such as files. Mostly there is none |
| `recordings/` | The traffic, to learn from again |

They work in `ferrimock serve`, in Node and Bun, and in the browser, and they are yours: [change](/concepts/records) what you like. `--as yaml` writes a mock file instead, which says the same.

If the traffic goes to several hosts, each is an API with files of its own: `example.handlers.ts`, `auth.handlers.ts`.

## What it finds out

- **Records and their keys.** `/orders/1041` that is answered with `"id": 1041` is an order. `/products/red-shoe` is a product, because its answer has `"slug": "red-shoe"`, and `/products/featured` is not one.
- **What belongs together**, from paths such as `/customers/7/orders`, from fields that hold the key of something else, and from records inside of records.
- **What is done to them.** `POST /orders` makes one, and `POST /orders/1041/ship` sets its `status` to `shipped`, where the traffic shows it before and after.
- **Where states lead.** If the server refused something with a `409`, there are rules. The changes that worked are the ones that are allowed. Without a refusal there is nothing that says so, and every change is.
- **How lists work**: what they are wrapped in, how long a page is, which parameters filter, and how many there are in all. The records that were not seen are made up in the likeness of the others.
- **How errors look.**

No model is asked, nothing leaves your machine, and the same traffic gives the same files.

## How far to trust it

The whole recording is replayed against the result, in its order, with the keys that new records get. What answers with another status, another shape or other records than it did is not served from memory: that request keeps its recorded answer, and `report.md` says why. That is what happens to a full-text search, or to a list that depends on who asks.

```text
▸ example
  ● Customer  2 records
  ● Order  148 records, 20 of them recorded  customer: Customer
  ● Order.status  {"open":{"pay":"paid"},"paid":{"ship":"shipped"},"shipped":{}}

Remembers
  ● GET    /v1/orders
  ● POST   /v1/orders
  ● POST   /v1/orders/{order_id}/pay
  ● GET    /v1/me

Repeats what was recorded
  ● GET    /v1/config  it is about no record

ℹ 41 of 41 requests are answered as they were recorded, 38 of them from memory
```

The report also lists what is a guess: that a shipped order cannot be paid was perhaps never tried, and is refused all the same.

## Learning again

Learn from the same server, or from another recording, into the same directory. The traffic of before is still in `recordings/`, so the result has both, and:

- what is new is added,
- what you changed stays as you made it,
- a record that you deleted from `seed.json` does not come back.

If you changed the very lines that are learned otherwise now, yours stay, and `report.md` shows what would be there. `--force` starts over from the traffic.

Keep `recordings/` in your repository if others are to learn into the same files. It has no cookies and no `Authorization` headers, but the bodies are as they were, so read them first. The proxy also replaces passwords and tokens in bodies, see [Proxy, VCR & HAR](/concepts/proxy-vcr-har).

## Options

| | |
|---|---|
| `-o DIR` | Where to write. `./mocks`, unless you say so |
| `--as yaml` | A mock file, and not TypeScript |
| `--port 4000` | Where to listen in front of a server |
| `--domain example.com` | Only requests to this host and its subdomains |
| `--name shop` | What the files are called: `shop.handlers.ts` |
| `--dry-run` | Only say what would be learned |
| `--fail-under 0.95` | Fail if less of the recording is answered as it was, for CI |
| `--force` | Write over what you changed |
| `-f json` | The report for a program |

`ferrimock proxy URL --learn DIR` is the same with all [options of the proxy](/concepts/proxy-vcr-har), such as TLS or several routes.

## From Node

```ts
import { services } from "ferrimock";

const { report, written, kept } = await services.learn({
  recordings: ["./session.har"],
  output: "./mocks",
  domains: ["example.com"],
});
for (const api of report.apis) {
  console.log(api.name, api.entities.map((entity) => entity.name));
}
```

## `learn` or `consolidate`

[`consolidate`](/concepts/proxy-vcr-har#linear-on-consolidation--declarative-consolidationprofile) makes a recording shorter: requests that differ in an id become one mock with a template, which answers for any id and forgets everything. Use it for traffic that is not about records, such as events, GraphQL or the output of a model.
