# Spec-Driven Serve & Live World

Instead of hand-writing dozens of brittle static stubs, point `world:` at your OpenAPI 3.0/3.1, GraphQL SDL, or MCP manifests and mount them with `serve: rest`, `serve: graphql`, or `serve: mcp`. `ferrimock` compiles your schemas into a deterministic, relational **Entity World** (`EntityStore`) shared across every protocol, template, and script in the process.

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

A record created over REST (`POST /v1/folders`) is immediately queryable over GraphQL (`query { folders { name owner { email } } }`), visible to MCP tools (`serve: mcp`), and readable from Tera templates (`{{ entity_count(type="Folder") }}`) or JS handlers (`world.create("User", ...)`).

```yaml
world:
  schemas:
    - filestore.openapi.yaml
    - filestore.graphql
  seed: 42
  counts:
    User: 25
    Folder: 200
  scale: 1.0
  cascade_delete: true
  viewer: User
  persistence: ./world-delta.json   # persists writes laid over the seed
  fields:
    User.email: email
    "*.currency": { one_of: ["USD", "EUR", "GBP"] }
    Order.total: { float: { min: 10.0, max: 500.0 } }
    Order.code: { pattern: "^ORD-[0-9]{6}$" }
  scalars:
    Money: { float: { min: 1.0, max: 999.99 } }
  states:
    Order.status: order_lifecycle

mocks:
  - id: filestore-rest
    match:
      url: https://api.example.com/2.0
    serve:
      protocol: rest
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

## Real-Service `behaviour:` Options

OpenAPI documents describe payload schemas, not distributed-systems edge cases. Opt into real-world HTTP semantics per `serve:` mount under `behaviour:`:

| Option | Type | Behavior |
|---|---|---|
| `conditional` | `bool` | Emits `ETag` on single records; honors `If-None-Match` (`304 Not Modified`) and `If-Match` (`412 Precondition Failed`) |
| `soft_delete` | `bool` | Deleted records answer `410 Gone` instead of `404 Not Found` |
| `problem_json` | `bool` | Formats errors as RFC 9457 `application/problem+json` |
| `idempotency` | `bool` | Replays the stored response for repeated `Idempotency-Key` headers instead of re-executing writes |
| `replica_lag` | `usize` | Keeps newly created records invisible to list queries for `N` subsequent writes (deterministic write-count lag, not wall-clock) |
| `validate` | `off` \| `strict` \| `warn` \| `request` \| `response` | Runs the OpenAPI 3.0/3.1 `ContractValidator` at runtime |

### OpenAPI `ContractValidator` Modes (`behaviour.validate`)

- `off` (default): No runtime schema validation.
- `strict`: Rejects invalid requests with `400 Bad Request` and invalid responses with `500 Internal Server Error` formatted as RFC 9457 `application/problem+json`.
- `warn`: Passes traffic through, attaches `X-Ferrimock-Contract-Warnings`, and records violations for runtime inspection.
- `request`: Rejects invalid incoming requests (`400`); skips response validation.
- `response`: Rejects invalid outgoing responses (`500`); skips request validation.

## World CLI Tools: `explain`, `doctor`, and `fit`

Inspect, lint, and calibrate your Entity World directly from the CLI:

```bash
# Inspect inferred entities, relations, confidence rules, and mounted operations
ferrimock world explain --dir ./mocks --verbose

# Lint the generated world for broken invariants and synthetic "tells"
ferrimock world doctor --dir ./mocks
ferrimock world doctor --dir ./mocks --accept uniform-dates --lenient

# Measure real HAR or recorded sessions and generate a fitted `world:` overrides block
ferrimock world fit recordings/prod.har --dir ./mocks --out mocks/world-fitted.yaml
```

- **`world explain`** prints every entity, inferred foreign-key relation, cardinality, and which schema contributed each field.
- **`world doctor`** inspects sampled records for structural defects and statistical tells that distinguish fake data from real APIs (failing CI by default unless `--lenient` or `--accept <CHECK>` is passed).
- **`world fit`** reads recorded HAR/session traffic against your schemas and outputs a reviewable YAML `world:` block matching observed distributions, enums, and counts.

## Runtime HTTP & JS World Access

Read, seed, or reset the live world from test drivers without restarting the server:

```bash
# Standalone CLI server (/ __mock/world) or API router (/__ferrimock/world)
curl http://127.0.0.1:3006/__mock/world
curl http://127.0.0.1:3006/__mock/world/User?limit=10
curl -X POST http://127.0.0.1:3006/__mock/world/User -d '{"name":"Ada"}'
curl -X DELETE http://127.0.0.1:3006/__mock/world
```

```ts
import { world } from "ferrimock";

const user = world.create("User", { name: "Ada Lovelace" });
```
