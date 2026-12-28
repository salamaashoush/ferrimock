# Records

A mock that answers the same each time is enough until an application writes something and wants it back. For that, Ferrimock keeps records: they are made up from a description, belong together, and change when a client changes them. [`serve`](/concepts/serve-and-world), templates and handlers all share them.

With an OpenAPI or GraphQL file there is nothing to describe. Without one, a few words are enough.

## Types

Here is a shop, in JavaScript and in a mock file. Both say the same with the same words:

```ts
import { serve, setupServer, world } from "ferrimock";

export const { Customer, Order } = world.define({
  types: {
    Customer: { id: "integer", name: "string", email: "email" },
    Order: {
      id: "integer",
      status: ["open", "paid", "shipped"],
      total: { type: "number", minimum: 1, maximum: 500 },
      customer: "Customer(id, name)",
      note: "string | null",
    },
  },
  counts: { Order: 40 },
});

export const server = setupServer(
  ...serve(Customer, { at: "/customers" }),
  ...serve(Order, { at: "/orders" })
);
```

```yaml live
world:
  types:
    Customer: { id: integer, name: string, email: email }
    Order:
      id: integer
      status: [open, paid, shipped]
      total: { type: number, minimum: 1, maximum: 500 }
      customer: Customer(id, name)
      note: string | null
  counts: { Order: 40 }

mocks:
  - { id: customers, serve: Customer, at: /customers }
  - { id: orders, serve: Order, at: /orders }
```

```http
### Paid orders, the largest first
GET /orders?status=paid&sort=-total&limit=3

### Make one
POST /orders

{ "total": 12.5, "customer": 1 }

### Its customer
GET /customers/1
```

| A field | |
|---|---|
| `string`, `integer`, `number`, `boolean`, `any` | |
| `date`, `datetime`, `email`, `url`, `uuid` | A string of that kind |
| `Customer` | The customer itself |
| `Customer(id, name)` | It, with these fields only |
| `Customer[]` | Several |
| `[open, paid]` | One of these |
| `string \| null` | It may be `null` |
| `string?` | It may be missing |
| `string key` | What identifies a record, if that is not `id` |
| `string alias` | Another field that a path may have for it: `/tracks/blue-train` |
| `{ type: number, minimum: 1 }` | JSON Schema, for all the rest |

Names say most about what is made up: `email`, `first_name` or `created_at` look like it, and `created_at` comes before `updated_at`. [`fields`](/concepts/serve-and-world#how-values-are-made-up) says it where a name does not.

### From a schema library

A type may be a schema of any library that implements [Standard Schema](https://standardschema.dev) with JSON Schema: Zod 4.2 and later, ArkType, and Valibot through `toStandardJsonSchema()`. The collections are typed by it:

```ts
import { http, HttpResponse, world } from "ferrimock";
import { z } from "zod";

const { Invoice } = world.define({
  types: {
    Client: z.object({ id: z.string(), email: z.email() }),
    Invoice: z.object({
      id: z.number().int(),
      clientId: z.string(),
      approvedBy: z.string(),
      status: z.enum(["open", "paid"]),
      total: z.number().min(1).max(500),
    }),
  },
  relations: { "Invoice.approvedBy": "Client" },
});

const total = http.get("/invoices/total", () => {
  const { records } = Invoice.list({ filter: { status: "open" } });
  return HttpResponse.json({ open: records.reduce((sum, invoice) => sum + invoice.total, 0) });
});
```

### Which record belongs to which

`customerId` and `customer_id` hold the key of a `Customer` without being told. `relations` says the others: `"Invoice.approvedBy": "Client"` for a field that has a key, and `"Cart.items": "Product[]"` for one that has the records themselves.

What a field links to is one record, wherever it shows. When a client renames a customer, all their orders have the new name.

## Records of your own

`records` are there as you wrote them, before any that are made up. A link is the key of what it refers to. With `counts` there are as many in all, and without it only these:

```yaml
world:
  types:
    Customer: { id: integer, name: string }
    Order: { id: integer, status: string, customer: Customer }
  counts: { Order: 40 }
  records:
    Customer:
      - { id: 7, name: Ada Lovelace }
    Order:
      - { id: 1041, status: paid, customer: 7 }

mocks:
  - { id: orders, serve: Order, at: /orders }
```

In a mock file, `records: shop.records.json` has them in a file of their own, whose name ends in `.records.json` or `.records.yaml`. In JavaScript, import a file and pass what is in it.

## States

A field may only change along the ways that `states` names. The first state is where a new record starts:

```yaml live
world:
  types:
    Order: { id: integer, status: string }
  records:
    Order: [{ id: 1, status: open }]
  states:
    Order.status: { open: { pay: paid, cancel: cancelled }, paid: { ship: shipped }, shipped: {}, cancelled: {} }

mocks:
  - id: orders
    serve: Order
    at: /orders
    actions: [pay, ship, cancel]
    errors: { 409: { error: not_now } }
```

```http
### Pay it
POST /orders/1/pay

### A paid order cannot be cancelled
POST /orders/1/cancel

### Nor by writing to it
PATCH /orders/1

{ "status": "open" }
```

An action is an event of `states`, at a path below the record. One that is none says what it does: `actions: { archive: { set: { archived: true } } }`. [State Machines](/concepts/state-machines) have guards and timers besides.

## In handlers

What `world.define` returns has a collection for each type:

| | |
|---|---|
| `get(key)` | The record, or `undefined` |
| `list({ filter, sort, skip, limit })` | `{ records, total, hasNext, hasPrevious }`, with `filter: { total: { gt: 30 } }` and `sort: "-total"` |
| `create(values)` | What you leave out is made up |
| `update(key, values)`, `replace(key, values)`, `delete(key)` | |
| `related(key, field)` | The records that a field refers to |
| `count()` | |

A handler of your own wins over what `serve` has for the same path:

```ts
import { http, HttpResponse, serve, world } from "ferrimock";

const { Order } = world.define({
  types: { Order: { id: "integer", status: "string", total: "number" } },
});

export const handlers = [
  ...serve(Order, { at: "/orders" }),
  http.post("/orders/:id/refund", ({ params }) => {
    const order = Order.get(params.id as string);
    if (!order) return new HttpResponse(null, { status: 404 });
    if (order.total > 100) return HttpResponse.json({ error: "ask_support" }, { status: 403 });
    return HttpResponse.json(Order.update(order.id, { status: "refunded" }));
  }),
];
```

`world.reset()` undoes every change, which belongs between tests. The records are the same in every run with the same `seed`.

## How `serve` answers

`serve(Order, …)` has a list at `at` with filters by every field, sorting and pages, and `GET`, `PUT`, `PATCH` and `DELETE` for each record below it. An API that you are to imitate is seldom quite like that, so all of it can be said:

```ts
import { serve, world } from "ferrimock";

const { Order } = world.define({
  types: { Order: { id: "integer", status: "string", total: "number", customerId: "integer" } },
});

export const handlers = [
  ...serve(Order, {
    at: "https://api.example.com/v1/orders",
    only: ["list", "get", "create"],
    list: {
      answer: { data: "Order(id, status)[]", meta: { total: "integer", next_cursor: "string | null" } },
      query: { status: "string", cursor: "string", limit: { type: "integer", default: 20 } },
    },
    get: { answer: { data: "Order" } },
    create: { answer: { data: "Order" }, status: 201 },
    errors: { 404: { code: "missing" } },
    behaviour: { conditional: true, idempotency: true },
  }),
  // The orders of one customer.
  ...serve(Order, { at: "https://api.example.com/v1/customers/:customerId/orders", only: ["list"] }),
];
```

[The mock file](/guide/yaml-grammar#a-type) has the full list, with the same names in `snake_case`. `serve("rest", { at: "/api" })` serves every type at once, at `/orders` and `/customers`.
