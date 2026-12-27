# Spec-Driven Serve & Live World

Instead of hand-writing dozens of brittle static stubs, point `world:` at your OpenAPI 3.0/3.1, GraphQL SDL, or MCP manifests and mount them with `serve: rest`, `serve: graphql`, or `serve: mcp`. `ferrimock` compiles your schemas into a deterministic, relational **Entity World** (`EntityStore`) shared across every protocol, template, and script in the process.

No specification yet? [Learn it from traffic](/concepts/learn), or [describe the records yourself](/concepts/records), in YAML or with Zod.

## One Shared World Across REST, GraphQL & MCP

```mermaid
flowchart TB
  Specs["OpenAPI 3.0/3.1 + GraphQL SDL + MCP Manifests"] --> World["Shared Entity World (Seeded EntityStore)"]
  World --> REST["serve: rest (priority 50)"]
  World --> GQL["serve: graphql (priority 50)"]
  World --> MCP["serve: mcp (priority 50)"]
  World --> Scripts["JS/TS Handlers & Tera Templates"]
  Overrides["Hand-Written Mocks (priority 100)"] -. "Override any single route/op" .-> REST
```

A record created over REST (`POST /2.0/folders`) is immediately queryable over GraphQL (`query { folders { name owner { email } } }`), visible to MCP tools (`serve: mcp`), and readable from Tera templates (`{{ entity_count(type="Folder") }}`) or JS handlers (`world.create("User", ...)`).

```yaml
world:
  schemas:
    - filestore.openapi.yaml
    - filestore.graphql
  seed: 42
  count: 25                         # default instances per entity
  scale: 1.0                        # multiplies default counts (leaves explicit `counts` intact)
  counts:
    User: 25
    Folder: 200
  lenient: false                    # set true to repair malformed schemas instead of rejecting them
  records: ./filestore.records.yaml # records it starts with, in a file or right here
  cascade_delete: true              # true = ON DELETE CASCADE; false = refuse orphan-creating deletes; required = keep what may be without it
  viewer: User                      # entity backing caller-identity roots (`viewer`, `me`, `currentUser`)
  persistence: ./world-delta.json   # persists writes laid over the seed
  fields:
    User.email: email               # named generator (`Entity.field` beats `*.field`)
    "*.currency": { one_of: ["USD", "EUR", "GBP"] }
    Order.total: { float: { min: 10.0, max: 500.0 } }
    Order.items_count: { int: { min: 1, max: 10 } }
    Order.code: { pattern: "^ORD-[0-9]{6}$" }
    Order.source: { constant: "web" }
    User.handle: "@{{ fake_username() | lower }}"   # Tera template escape hatch
  scalars:
    Money: { float: { min: 1.0, max: 999.99 } }     # custom GraphQL scalar or OpenAPI format
  states:
    Order.status: order_lifecycle   # named machine from `machines:` (or inline state list)

machines:
  order_lifecycle:
    states:
      - { name: draft, on: { pay: paid } }
      - { name: paid }

mocks:
  - id: filestore-rest
    match:
      url: https://api.example.com/2.0
    serve:
      protocol: rest                # alias: openapi
      behaviour:
        conditional: true
        soft_delete: true
        problem_json: true
        idempotency: true
        replica_lag: 0
        validate: strict

  - id: filestore-graphql
    match:
      POST: https://api.example.com/graphql
    serve: graphql

  - id: filestore-mcp
    match:
      url: https://api.example.com/mcp
    serve: mcp

  # Hand-written overrides win automatically (default priority 100 > served priority 50)
  - id: uploads-maintenance
    match: "POST https://api.example.com/2.0/files/content"
    response:
      status: 503
      json: { error: "maintenance" }
```

### `world.fields` & `world.scalars` Override Forms

Key `fields:` by `Entity.field` (highest precedence) or `*.field` / bare `field` (all entities). Key `scalars:` by GraphQL custom scalar name (`Money`) or OpenAPI `format` (`date-time`):

| Form | Example | Effect |
|---|---|---|
| Named generator | `email`, `uuid`, `company` | Uses the built-in semantic generator (typos fail fast with Levenshtein suggestions) |
| Tera template | `"{{ fake_word() \| upper }}"` | Recognized whenever the string contains `{{` |
| Integer range | `{ int: { min: 1, max: 100 } }` | Bounded seeded integer |
| Float range | `{ float: { min: 0.5, max: 99.95 } }` | Bounded seeded floating-point number |
| Enum choices | `{ one_of: ["USD", "EUR", "GBP"] }` | Seeded choice from explicit list |
| Constant value | `{ constant: "ADD_METADATA" }` | Fixed JSON value |
| Regex pattern | `{ pattern: "^ORD-[0-9]{6}$" }` | Seeded string matching regex pattern |

### Records of your own

`records:` puts records in the world that are answered as you wrote them, before any that are made up. `counts` says how many there are in all, with these among them; without it there are only these. A reset brings them back. They can be in the mock file, or in one whose name ends in `.records.yaml` or `.records.json`:

```yaml
world:
  types:
    Customer: { id: integer, name: string }
    Order: { id: integer, status: string, customer_id: integer }
  counts: { Order: 40 }
  records:
    Customer:
      - { id: 7, name: Ada Lovelace }
    Order:
      - { id: 1041, status: paid, customer_id: 7 }
mocks:
  - id: shop
    match: { url: / }
    serve: rest
```

### Pages

A list answers what its document says about pages from the page it is on, also in an object such as `meta` or `pagination`: `total`, `page`, `total_pages`, `has_more`, `next_cursor`, `next` and their usual spellings. A client that follows them sees each record once. The parameters are `limit`, `offset`, `page`, `cursor`, `starting_after` and the like, and the `default` of the limit is the length of a page.

### Errors

An error is answered as the document describes it for that status: with its `example`, or with one of its schema whose `message` and `status` are filled in. Without a description it is `{ "error": { "status": 404, "message": "..." } }`.

### What OpenAPI has no words for

| Extension | On | |
|---|---|---|
| `x-relation: Customer` | A string or number | It holds the key of a `Customer`, where its name does not say so |
| | An object | It is a `Customer` with these fields only, as lists often have them |
| `x-key: sku` | A schema | The field that identifies one |
| `x-aliases: [name]` | A schema | Other fields that a path may have in place of the key |
| `x-sets: { status: shipped }` | An operation | What `POST /orders/{id}/ship` does to the order |
| `x-record: 7` | An operation | The record that `/me` is about |
| `x-merges: true` | A `PUT` | It keeps what the request leaves out |

## Real-Service `behaviour:` Options

OpenAPI documents describe payload schemas, not distributed-systems edge cases. Opt into real-world HTTP semantics per `serve:` mount under `behaviour:`:

| Option | Type | Behavior |
|---|---|---|
| `conditional` | `bool` | Emits `ETag` on single records; honors `If-None-Match` (`304 Not Modified`) and `If-Match` (`412 Precondition Failed`) |
| `soft_delete` | `bool` | Deleted records answer `410 Gone` instead of `404 Not Found` |
| `problem_json` | `bool` | Formats errors as RFC 9457 `application/problem+json` |
| `idempotency` | `bool` | Replays the stored response for repeated `Idempotency-Key` headers instead of re-executing writes |
| `replica_lag` | `usize` | Keeps newly created records invisible to list queries for `N` subsequent writes (deterministic write-count lag, not wall-clock) |
| `validate` | `off` \| `strict` \| `warn` \| `request` \| `response` | Checks requests and responses against the OpenAPI document. Left out, invalid requests are refused with `400`. `off` accepts anything |

### OpenAPI `ContractValidator` Modes & `/__ferrimock/contract/violations`

- `off`: No runtime schema validation.
- `strict`: Rejects invalid incoming requests with `400 Bad Request` and invalid outgoing responses with `500 Internal Server Error`, formatted as RFC 9457 `application/problem+json`.
- `warn`: Passes traffic through, attaches `X-Ferrimock-Contract-Warnings`, and records violations for inspection.
- `request` (default): Rejects invalid incoming requests (`400`); skips response validation. Two things clients commonly leave out are accepted: the `Content-Type` header, and required fields where the document describes the request and the answer with the same schema, since `id` or `created_at` is then required of the answer. `strict` refuses both.
- `response`: Rejects invalid outgoing responses (`500`); skips request validation.

Inspect or clear recorded violations at runtime. These endpoints exist in a Rust server that mounts the management router (`api` feature), not in `ferrimock serve`.

```bash
# List recorded OpenAPI contract violations ({ total, violations })
curl http://127.0.0.1:8080/__ferrimock/contract/violations

# Clear recorded violations between test cases
curl -X DELETE http://127.0.0.1:8080/__ferrimock/contract/violations
```

## World CLI Tools: `explain`, `doctor`, and `fit`

Inspect, lint, and calibrate your Entity World directly from the CLI:

```bash
# Inspect inferred entities, relations, confidence rules, and mounted operations
ferrimock world explain ./mocks --long

# Lint the generated world for broken invariants and synthetic "tells"
ferrimock world doctor ./mocks
ferrimock world doctor ./mocks --accept uniform-dates --lenient

# Measure real HAR or recorded sessions and generate a fitted `world:` overrides block
ferrimock world fit recordings/prod.har -o mocks/world-fitted.yaml -m ./mocks
```

- **`world explain`** prints every entity, inferred foreign-key relation, cardinality, and which schema contributed each field.
- **`world doctor`** inspects sampled records for structural defects and statistical tells that distinguish fake data from real APIs (failing CI by default unless `--lenient` or `--accept <CHECK>` is passed).
- **`world fit`** reads recorded HAR/session traffic against your schemas and outputs a reviewable YAML `world:` block matching observed distributions, enums, and counts.

## Runtime HTTP, JS & Tera World Access

Read, mutate, or reset the live world without restarting the server:

**`ferrimock serve` (`/__mock/world`):**

```bash
curl http://127.0.0.1:3006/__mock/world
curl "http://127.0.0.1:3006/__mock/world/User?limit=10"
curl -X POST http://127.0.0.1:3006/__mock/world/User -H 'content-type: application/json' -d '{"name":"Ada"}'
curl -X PATCH http://127.0.0.1:3006/__mock/world/User/u_1 -H 'content-type: application/json' -d '{"name":"Ada L."}'
curl -X DELETE http://127.0.0.1:3006/__mock/world/User/u_1
curl -X DELETE http://127.0.0.1:3006/__mock/world        # drop every write
```

A Rust server that mounts the management router has the same under `/__ferrimock/world`, with `POST /__ferrimock/world/reset` for the last one.

**Node/Bun (`world` namespace):**

```ts
import { world } from "ferrimock";

const types = world.types();
const user = world.create("User", { name: "Ada Lovelace" });
const fetched = world.get("User", user.id);
const page = world.list("User", { limit: 10 });
world.reset();
```

**Tera templates:**

Use `entity_types()`, `entity_count(type=...)`, `entity_get(type=..., key=...)`, `entity_list(type=..., filter={}, sort="-createdAt", skip=0, limit=25)`, `entity_related(type=..., key=..., field=...)`, `entity_create(type=..., values={})`, `entity_update(type=..., key=..., values={})`, and `entity_delete(type=..., key=...)` directly inside `response.template`.
