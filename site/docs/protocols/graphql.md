# GraphQL

`ferrimock` parses GraphQL documents using `async-graphql-parser` — not fragile string regexes — giving you accurate AST operation matching, nested & canonical object/list variable matching, GraphQL-over-GET, JSON array batching, Automatic Persisted Queries (APQ), and live subscriptions backed by the relational `World`.

## AST-Based Operation & Variable Matching

Because every request document is parsed into a real GraphQL AST:
- Comments (`# ...`), arbitrary whitespace, aliases, and named/inline fragments are handled accurately.
- Multi-operation documents resolve cleanly via `operationName`.
- Introspection queries (`__schema`, `__type`, `__typename`) can be matched explicitly.
- Variables support **scalars**, **dot-path nesting** (`"input.role": "admin"`), and **nested objects / arrays** compared canonically with recursively sorted object keys (so `{"b": 1, "a": 2}` matches `{"a": 2, "b": 1}`).

```yaml
mocks:
  # Match a specific query + scalar & nested object variables
  - id: get-user-gql
    match:
      method: POST
      url: /graphql
      graphql:
        query: GetUser
        variables:
          id: "u_42"
          filter:
            active: true
            roles: ["admin", "editor"]
    response:
      json:
        data:
          user:
            id: "u_42"
            name: "Ada Lovelace"

  # Match mutations by regex operation name
  - id: any-create-mutation
    match:
      method: POST
      url: /graphql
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
    priority: 110
    match:
      method: POST
      url: /graphql
      graphql:
        introspection: true   # true | "schema" | "type" | "typename" | "*"
    response:
      file: ./schema-introspection.json
```

### `match.graphql` Syntax Reference

| Form | Example | Matches |
|---|---|---|
| Wildcard string | `graphql: "*"` | Any valid GraphQL operation |
| Operation type string | `graphql: "query"` / `"mutation"` / `"subscription"` | Any operation of that type |
| Operation name string | `graphql: "GetUser"` | Operation named `GetUser` |
| Boolean | `graphql: true` | Any introspection query (`__schema`, `__type`, `__typename`) |
| Structured object | `{ operation, query, mutation, subscription, introspection, variables }` | Exact or `~regex` operation name, introspection kind, and variable constraints |

### GraphQL Tera Template Helpers

Inside `response.template`, use built-in GraphQL helpers to construct spec-compliant error payloads and schema-driven values:

- `graphql_error(message="...", code="FORBIDDEN")` — formats a standard GraphQL `errors` object with `extensions.code`.
- `graphql_field_error(field="user", message="...", code="NOT_FOUND")` — attaches a GraphQL `path` field error.
- `graphql_type(...)` / `graphql_schema(...)` — generate schema-consistent field values from loaded GraphQL types.

## Spec-Driven GraphQL (`serve: graphql`)

Point `world.schemas` at one or more `.graphql` SDL files (any `.graphql` file sitting beside a collection is also auto-discovered) and mount them with `serve: graphql` (requires the `spec` Cargo feature; enabled in CLI and `@ferrimock/node`):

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
    serve: graphql

  # Override a single mutation while everything else runs against the live World
  # (default priority 100 automatically beats serve: priority 50)
    at: https://api.example.com/graphql

  - id: quota-exceeded
    match:
      method: POST
      url: https://api.example.com/graphql
      graphql:
        mutation: CreateFolder
    response:
      json:
        errors:
          - message: "Storage quota exceeded"
            extensions:
              code: QUOTA_EXCEEDED
```

Mutations update the live `EntityStore`, and subsequent queries over GraphQL, REST, or MCP sharing the same `World` immediately observe the mutated records.

## Protocol Features Supported Out of the Box

### GraphQL over `GET`
- `GET /graphql?query=...&operationName=...&variables=...` is parsed identically to `POST` JSON bodies.
- Sending a `mutation` over HTTP `GET` is rejected with `405 Method Not Allowed` per the GraphQL-over-HTTP specification.

### JSON Array Batching
- Clients such as Apollo Link Batch HTTP and urql can `POST` an array of operations `[{ "query": ... }, { "query": ... }]`.
- Each operation in the batch is executed in order and returned as a JSON array of GraphQL responses.

### Automatic Persisted Queries (APQ)
- Supports Apollo-style `extensions.persistedQuery = { version: 1, sha256Hash: "..." }`.
- On a cache miss without a `query` string, `ferrimock` returns the standard `PERSISTED_QUERY_NOT_FOUND` error payload.
- When the client retries with both `query` and `sha256Hash`, `ferrimock` verifies the SHA-256 digest, caches the document in `ApqStore`, and answers subsequent hash-only requests directly.

### Live Subscriptions (`graphql-transport-ws` & `graphql-sse`)
- Mutations on the shared `EntityStore` broadcast live change events to active GraphQL subscriptions.
- Both WebSocket (`graphql-transport-ws` subprotocol) and HTTP SSE (`graphql-sse`) subscription transports are supported seamlessly.

## Programmatic GraphQL Handlers (JS/TS & Rust)

A subscription is a handler of a `graphql.link`, on Node and in the browser. It speaks `graphql-transport-ws` and the older `graphql-ws`:

```ts
import { graphql } from "ferrimock";

const api = graphql.link("https://api.example.com/graphql");

const ticks = api.subscription("OnTick", ({ subscription, finalize }) => {
  let tick = 0;
  const timer = setInterval(() => subscription.publish({ data: { tick: tick++ } }), 1000);
  finalize(() => clearInterval(timer));
});
```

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
use ferrimock::types::RequestContext;

let mock = graphql::query("GetUser", |ctx: RequestContext| async move {
    let vars = ctx.body_json.as_ref().and_then(|v| v.get("variables"));
    Ok(HttpResponse::json(&serde_json::json!({
        "data": { "user": { "id": vars.and_then(|v| v.get("id")) } }
    }))?)
});
```

Additional Rust builders: `graphql::mutation`, `graphql::operation`, `graphql::query_regex`, and `graphql::mutation_regex`.
