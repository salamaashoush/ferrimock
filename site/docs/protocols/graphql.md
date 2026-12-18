# GraphQL

`ferrimock` parses GraphQL documents using `async-graphql-parser` — not fragile string regexes — giving you accurate AST matching, GraphQL-over-GET, JSON array batching, Automatic Persisted Queries (APQ), and live subscriptions backed by the relational `World`.

## AST-Based Operation Matching

Because every request document is parsed into a real GraphQL AST:
- Comments (`# ...`), arbitrary whitespace, aliases, and named/inline fragments are handled accurately.
- Multi-operation documents resolve cleanly via `operationName`.
- Introspection queries (`__schema`, `__type`, `__typename`) can be matched explicitly.

```yaml
mocks:
  # Match a specific query + scalar variable filter
  - id: get-user-gql
    match:
      POST: /graphql
      graphql:
        query: GetUser
        variables:
          id: "u_42"
    response:
      json:
        data:
          user:
            id: "u_42"
            name: "Ada Lovelace"

  # Match mutations by regex operation name
  - id: any-create-mutation
    match:
      POST: /graphql
      graphql:
        mutation: "~^Create"
    response:
      template: |
        {
          "data": {
            "id": "{{ fake_uuid() }}"
          }
        }

  # Match any GraphQL introspection query
  - id: gql-introspection
    match:
      POST: /graphql
      graphql:
        introspection: true   # or "schema" | "type" | "typename" | "*"
    response:
      file: ./schema-introspection.json
```

Shorthand strings are also supported directly under `match.graphql`:
- `match.graphql: "*"` — any GraphQL operation
- `match.graphql: "query"` / `"mutation"` / `"subscription"` — any operation of that type
- `match.graphql: "GetUser"` — operation name `GetUser`
- `match.graphql: true` — any introspection query

## Spec-Driven GraphQL (`serve: graphql`)

Point `world.schemas` at one or more `.graphql` SDL files and mount them with `serve: graphql` (requires the `spec` Cargo feature; enabled in CLI and `@ferrimock/node`):

```yaml
world:
  schemas:
    - filestore.graphql
  seed: 42
  counts:
    User: 25
    Folder: 100

mocks:
  - id: filestore-graphql
    match:
      url: https://api.example.com/graphql
    serve: graphql

  # Override a single mutation while everything else runs against the live World
  - id: quota-exceeded
    match:
      POST: https://api.example.com/graphql
      graphql:
        mutation: CreateFolder
    response:
      json:
        errors:
          - message: "Storage quota exceeded"
```

Mutations mutate the live `EntityStore`, and subsequent queries (over GraphQL, REST, or MCP sharing the same `World`) immediately observe the updated records.

## Protocol Features Supported Out of the Box

### GraphQL over `GET`
- `GET /graphql?query=...&operationName=...&variables=...` is parsed identically to `POST` JSON bodies.
- Sending a `mutation` over HTTP `GET` is rejected with `405 Method Not Allowed` per the GraphQL-over-HTTP specification.

### JSON Array Batching
- Clients such as Apollo Link Batch HTTP and urql can `POST` an array of operations `[{ "query": ... }, { "query": ... }]`.
- Each item in the batch is executed and returned as an ordered JSON array of GraphQL responses.

### Automatic Persisted Queries (APQ)
- Supports Apollo-style `extensions.persistedQuery = { version: 1, sha256Hash: "..." }`.
- On cache miss without a `query` string, `ferrimock` responds with the standard `PERSISTED_QUERY_NOT_FOUND` error payload.
- When the client retries with both `query` and `sha256Hash`, `ferrimock` verifies the SHA-256 digest, caches the document in `ApqStore`, and serves subsequent hash-only requests directly.

### Live Subscriptions (`graphql-transport-ws` & `graphql-sse`)
- Mutations on the shared `EntityStore` broadcast live change events to active GraphQL subscriptions.
- Both WebSocket (`graphql-transport-ws` subprotocol) and HTTP SSE (`graphql-sse`) subscription transports are supported seamlessly.

## Programmatic GraphQL Handlers (JS/TS & Rust)

**TypeScript / Node / Bun:**

```ts
import { graphql, HttpResponse } from "ferrimock";

const github = graphql.link("https://api.github.com/graphql");

export const handlers = [
  github.query("GetRepo", ({ variables }) =>
    HttpResponse.json({
      data: { repository: { name: variables.name, stars: 1337 } },
    })
  ),
  graphql.mutation(/^Delete/, () =>
    HttpResponse.json({ errors: [{ message: "Forbidden in test mode" }] })
  ),
];
```

**Rust (`ferrimock::handler::graphql`):**

```rust
use ferrimock::handler::{graphql, HttpResponse};

let mock = graphql::query("GetUser", |ctx| async move {
    let vars = ctx.body_json.as_ref().and_then(|v| v.get("variables"));
    Ok(HttpResponse::json(&serde_json::json!({
        "data": { "user": { "id": vars.and_then(|v| v.get("id")) } }
    }))?)
});
```
