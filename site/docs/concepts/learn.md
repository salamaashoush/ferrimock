# Learn an API From Its Traffic

A recording has the answers to the requests that were made. An application under test makes others: it creates an order and then lists the orders. `ferrimock learn` reads off a recording what the API behind it is about, and gives you a backend that remembers.

```bash
ferrimock proxy https://api.example.com --learn mocks   # use the application, then press Ctrl-C
ferrimock serve mocks
```

With a recording that you have already, from the network panel of a browser, Playwright or `ferrimock proxy --record`:

```bash
ferrimock learn session.har -o mocks
```

```text
▸ example
  ● Customer  2 records
  ● Order  148 records, 20 of them recorded  customer: Customer

Remembers
  ● GET    /v1/orders
  ● POST   /v1/orders
  ● GET    /v1/orders/{order_id}
  ● POST   /v1/orders/{order_id}/ship
  ● GET    /v1/customers/{customer_id}/orders
  ● GET    /v1/me

Repeats what was recorded
  ● GET    /v1/search?q  it is about no record

ℹ 41 of 41 requests are answered as they were recorded, 38 of them from memory
```

No model is asked, nothing leaves your machine, and the same recording gives the same files.

## What it finds out

- **Entities and their keys.** `/orders/1041` that is answered with `"id": 1041` is an order. `/products/red-shoe` is a product, because its answer has `"slug": "red-shoe"`, and `/products/featured` is not one.
- **What belongs together**, from paths such as `/customers/7/orders`, from fields that hold the key of something else, and from records inside of records.
- **What is done to them.** `POST /orders` makes one, and `POST /orders/1041/ship` sets its `status` to `shipped`, where the recording shows it before and after.
- **How lists work**: what they are wrapped in, how long a page is, which parameters filter, and how many there are in all. The records that were not seen are made up in the likeness of the others.
- **How errors look.**

## What it writes

| File | |
|---|---|
| `example.openapi.yaml` | A description of the API, which `check`, code generators and people can read |
| `example.records.yaml` | The records as they were when the recording began |
| `example.yaml` | The mock file that serves both, and repeats what is not about a record |

They are ordinary files. A mock of yours for one of the paths wins over what was learned, so put changes into a file beside them:

```yaml
# mocks/mine.yaml
mocks:
  - id: payments-are-down
    match: { POST: /v1/payments }
    response:
      status: 503
      json: { error: unavailable }
```

Learning again replaces files that nobody has changed. If one was changed, nothing is written, and the message names it; `--force` replaces it.

`proxy --learn DIR` keeps each session in `DIR/recordings` and learns from all of them, so what you click through today adds to what you did yesterday. While it records, every request goes to the server, unless `--mocks` names mocks to answer first.

## How far to trust it

The whole recording is replayed against the result, in its order, with the keys that new records get. An operation that answers with another status, another shape or other records than it did is not served from memory but from the recording, and the report says why. That is what happens to a full-text search, or to a list that depends on who asks.

Errors that a server gives for reasons of its own, such as a `422`, are described in the document and not answered. Passwords, tokens and cookies are taken out when a proxy records, see [Proxy, VCR, HAR & Diff](/concepts/proxy-vcr-har). A HAR file of a browser has everything that it saw, so read the records before you commit them.

| Option | |
|---|---|
| `--domain example.com` | Only requests to this host and its subdomains. Each host is an API of its own |
| `--name shop` | The name of the files |
| `--dry-run` | Only say what would be learned |
| `--fail-under 0.95` | Fail if less of the recording is answered as it was, for CI |
| `-f json` | The report for a program |

## From Node

```ts
import { services } from "ferrimock";

const { report, written } = await services.learn({
  recordings: ["./recordings"],
  output: "./mocks",
  domains: ["example.com"],
});
for (const api of report.apis) {
  console.log(api.name, api.entities.map((entity) => entity.name));
}
```

## `learn` or `consolidate`

[`consolidate`](/concepts/proxy-vcr-har#linear-on-consolidation--declarative-consolidationprofile) makes a recording shorter: requests that differ in an id become one mock with a template, which answers for any id and forgets everything. Use it for traffic that is not about records, such as events, GraphQL or model output. `learn` does so itself for what it cannot serve from memory.
