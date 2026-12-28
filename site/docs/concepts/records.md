# Records Without a Specification

You need not have an OpenAPI or GraphQL file to get a backend that remembers. Describe the records, and Ferrimock makes them up, links them, and serves them: the same store that [`serve:`](/concepts/serve-and-world) fills from a specification.

## With a schema library

`world.define` takes schemas of any library that implements [Standard Schema](https://standardschema.dev) with JSON Schema: Zod 4.2 and later, ArkType, and Valibot through `toStandardJsonSchema()`. What comes back is typed:

```ts
import { http, HttpResponse, world } from "ferrimock";
import { z } from "zod";

const db = world.define(
  {
    Customer: z.object({ id: z.string(), email: z.email() }),
    Order: z.object({
      id: z.number().int(),
      customerId: z.string(),
      approvedBy: z.string(),
      status: z.enum(["open", "paid"]),
      total: z.number().min(1).max(500),
    }),
  },
  { counts: { Order: 40 }, relations: { "Order.approvedBy": "Customer" } }
);

const payOrder = http.post("/orders/:id/pay", ({ params }) => {
  const order = db.Order.get(params.id as string);
  if (!order) return new HttpResponse(null, { status: 404 });
  return HttpResponse.json(db.Order.update(order.id, { status: "paid" }));
});
```

| Method | |
|---|---|
| `get(key)` | The record, or `undefined` |
| `list({ filter, sort, skip, limit })` | `{ records, total, hasNext, hasPrevious }`. `filter: { total: { gt: 30 } }`, `sort: "-total"` |
| `create(values)` | What you leave out is made up |
| `update(key, values)`, `replace(key, values)`, `delete(key)` | |
| `related(key, field)` | The records a field refers to |
| `count()` | |

`world.reset()` undoes every write, which belongs between tests. The records are the same in every run with the same [seed](/concepts/generators).

### Which record belongs to which

`customerId` or `customer_id` holds the key of a `Customer` without being told. Say the others in `relations`: `"Order.approvedBy": "Customer"` for a field that holds a key, and `"Order.products": "Product[]"` for one that holds the records themselves.

## Without a library

A type is also a word. `?` marks a field that may be missing, and ` key` the one that identifies a record when that is not `id`:

```ts
import { world } from "ferrimock";

world.define({
  Product: { sku: "string key", name: "string", price: { type: "number", minimum: 1 } },
  Cart: { id: "integer", products: "Product[]", status: ["open", "ordered"], note: "string?" },
});
```

The words are `string`, `integer`, `number`, `boolean`, `date`, `datetime`, `email`, `url`, `uuid` and the names of your types. A list is the values a field can have, and a mapping with `type` is JSON Schema.

The same works in a mock file:

```yaml live
world:
  types:
    Track: { id: string, title: string, album: Album }
    Album: { id: string, name: string, released: date }
  counts: { Track: 200 }
  fields:
    Album.name: { one_of: [Blue, Red] }

mocks:
  - id: music
    match: { url: /music }
    serve: rest
```

```http
### Tracks
GET /music/tracks

### Albums
GET /music/albums

### Add one
POST /music/albums

{ "name": "Green", "released": "2027-01-01" }
```

## Serve them

`serve: rest` gives every type its routes, `/tracks` and `/tracks/{id}` here, with `GET`, `POST`, `PUT`, `PATCH`, `DELETE`, filters and pages. Bodies that do not fit the type are refused with `400`. A handler or a mock for one of those paths wins over it.

From code, add the same mock to a server:

```ts
await server.addMock({ id: "music", match: { url: "/music" }, serve: "rest" });
```

If an OpenAPI file is loaded as well, say which one you mean: `serve: { protocol: rest, schema: types.openapi.json }`.
