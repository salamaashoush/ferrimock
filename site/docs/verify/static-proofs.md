# Routing, Contracts & World

`ferrimock check ./mocks` reads your mocks, and any OpenAPI, GraphQL or MCP document you attach, and looks for:

- mocks that can never answer, or that compete for the same request ([Routing](#routing))
- responses that do not fit the spec, operations without a mock, and templates that request data can break ([Contracts](#contracts))
- spec changes that break existing clients ([Breaking Changes](#breaking-changes-v014))
- generated data that contradicts its schema ([World](#world))

Nothing is started and no request is sent. This page describes each check and its limits. [Codes](/verify/codes) has the short version.

## Routing

Mocks are taken in the matcher's precedence order (`priority` descending, registration order, `id`) and lowered to a `RequestDomain`: methods, request line, host, scheme, headers, query parameters and body constraints. A URL pattern is modelled the way the matcher applies it, against the bare path and against `path?query`, over request lines that start with `/`. Glob automata are built from the regex `globset` itself generates.

What each claim rests on:

- **Reachable** is proved by running a synthesized request through the real `MockMatcher` with every enabled mock loaded. The model proposes the request, the matcher decides.
- **Dead** (`V002`) needs the target's whole domain to be covered by permanent mocks whose domains are exact. Every emptiness decision behind it is backed by a closed set of automaton states that is validated again on its own, and up to 64 requests are then run on the real matcher: a single one that reaches the mock withdraws the finding (`U002`).
- **Everything else is `U004`.** A blocker that could not be modelled, a `HrefRegex`, or constraints the solver cannot combine leave the mock undecided, with the reason in the message.

The subtraction that splits a domain into fragments is ordinary Rust. It is not proved, it is compared with the matcher: `tests/routing_differential.rs` generates mock suites, runs every request of a small universe, and fails if a verdict contradicts what happened.

Two consequences worth knowing:

- The matcher ignores scopes, so a scoped mock can hide an unscoped one. That is reported as `V003`, because removing the scope lifts it.
- A pattern that constrains an optional part (`body: ".*"`, an MCP tool name) does not cover requests that lack the part.

### Routing codes

| Code | Rule | Severity / Verdict | Meaning |
|---|---|---|---|
| `V001` | `unsatisfiable-matcher` | `error` / `violated` | The mock's predicates contradict each other (classes below) or its URL matches no request path |
| `V002` | `shadowed-mock` | `error` / `violated` | One or several permanent higher-precedence mocks take every request it matches |
| `V003` | `conditionally-shadowed-mock` | `info` / `proved` | Reachable only once finite (`times`/`once`), handler or scoped predecessors step aside |
| `V003` | `overridden-operation` | `info` / `proved` | An operation of a `serve:` mount that your own mocks answer instead, which is what their low priority is for |
| `V004` | `equal-priority-ambiguity` | `warning` / `violated` | Two permanent equal-priority mocks both match a request that was run |
| `U002` | `witness-verification-mismatch` | `info` / `unchecked` | The model says shadowed, the matcher disagrees or no request could be built |
| `U003` | `unchecked-matcher` | `info` / `unchecked` | The matcher uses something the model does not cover (word boundaries, state cap, JSON plus raw-byte constraints) |
| `U004` | `unchecked-shadowing` | `info` / `unchecked` | Neither reachable nor dead could be established |
| `U005` | `unchecked-ambiguity` | `info` / `unchecked` | Neither overlap nor its absence could be established |

### Contradictions reported as `V001`

1. **MCP method coupling:** Non-wildcard `match.mcp` requires HTTP `POST`, contradicting a mock whose `methods:` excludes `POST` (e.g. `GET`).
2. **AI protocol coupling:** A URL whose path fixes one provider protocol while `ai.protocol` asks for another, or `has_tool_result: false` next to a `tool_result` pattern.
3. **Empty host or URL language:** A `HostMatcher` or URL regex/glob whose SFA accepts the empty language.
4. **Embedded `?query` vs `match.query` clash:** An exact URL carrying an embedded query string (e.g., `/search?status=paid`) contradicting `match.query` (e.g., `status: "draft"` or absent `status: "!"`).
5. **Body / MCP / JSONPath conjunction conflicts:** Contradictory `BodyMatcher::All` JSON Path-Tree constraints (e.g., `$.role == "admin"` and `$.role == "guest"`), incompatible structural JSON constraints, or conflicting MCP `tool`/`prompt`/`arguments`/`params` constraints.
6. **Header & query conjunction contradictions:** Multiple predicates on the same header or query parameter whose `OptionSfa` intersection is empty (e.g., `present` + `absent`, or disjoint regexes).
7. **`HostMatcher` vs `Host` header / `HrefRegex`:** `match.host` contradicting an explicit `headers.host` matcher or a scheme-anchored `HrefRegex` URL pattern.

```yaml
# Example: Collective Shadowing (V002) caught even though NO single mock covers `fallback`
mocks:
  - id: users-get
    priority: 10
    match: { method: GET, url: "/api/users/:id" }
    response: { status: 200, json: { id: "42" } }

  - id: users-post
    priority: 10
    match: { method: POST, url: "/api/users/:id" }
    response: { status: 201, body: { created: true } }

  - id: users-fallback   # V002: collectively shadowed by [users-get, users-post]!
    priority: 1
    match: { methods: [GET, POST], url: "/api/users/42" }
    response: { status: 200, body: { fallback: true } }
```

## Contracts

Every check in this section has three outcomes:

- **Proved**: a structural derivation, an empty automaton, or a finite set evaluated member by member. A proof lists what it assumes.
- **Violated**: a JSON value or request that was evaluated and shows the problem.
- **Unchecked**: a `U` finding saying what could not be decided. Failing to find a counterexample is never a proof.

Templates have a fourth: a render for a sampled request that conforms is counted in `sampledOkCount`. It says nothing about the requests that were not rendered.

### Schema Inclusion

`check_subtype(sub, sup)` decides whether every value `sub` accepts is accepted by `sup`. It first looks for a derivation, then for a value accepted by one and rejected by the other, which it evaluates against both before reporting it.

| Construct | Treatment |
|---|---|
| `type`, `enum`, `const`, `nullable`, `allOf`, `anyOf`, `oneOf`, `not` | Exact. `1` and `1.0` are the same number, and `number` is not `integer` at any depth |
| `minimum`, `maximum`, `exclusive*`, `multipleOf` | Exact decimal arithmetic. OpenAPI bounds with more than 15 significant digits are unchecked |
| `minLength`, `maxLength`, `pattern` | Exact as automata, up to 1000 counted characters. Lookaround is unchecked, and so are strings on which the ECMA-262 and Rust readings of a pattern differ (`\d` and non-ASCII digits, for example) |
| `format` | `uuid`, `date`, `ipv4`: exact. `date-time`, `time`, `email`, `idn-email`, `ipv6`, `hostname`, `uri`, `url`, `iri`, `byte`: held between a language that is certainly valid and one that certainly contains every valid value. `password`, `binary`, `float`, `double`: annotations. `int32`, `int64`: values inside the range conform, whether others do is unchecked. Any other name: equal only to itself |
| `properties`, `required`, `additionalProperties`, `minProperties`, `maxProperties`, `items`, `minItems`, `maxItems` | Compared structurally |
| `patternProperties`, `propertyNames`, `dependentRequired`, `dependentSchemas`, `dependencies`, `unevaluated*`, `prefixItems`, array-form `items`, `contains`, `minContains`, `maxContains`, `uniqueItems`, `if`/`then`/`else`, `$dynamicRef`, nested `$id` | Unchecked, naming the keyword. Equal to themselves when everything they refer to is equal |
| Recursive `$ref` | Equal to itself when the definitions are equal, otherwise compared one level deep. Concrete response bodies are evaluated in full |
| External or missing `$ref` | Unchecked, even against itself: the other document may have changed |
| `readOnly` in requests, `writeOnly` in responses | Not required there; whether sending one is rejected is unchecked |
| `discriminator` | Ignored by inclusion, as OpenAPI says it cannot change what validates |

The search is bounded, so two schemas made only of exact constructs can still end up unchecked. The rules are not complete for objects constrained by several negations or for numeric unions that only cover a range together.

`generate_witness` evaluates its result before returning it and reports a schema as unsatisfiable only with a derivation. It treats a `format` nobody defines as an annotation.

### Diagnostic Codes

| Code | Rule | What It Means |
|---|---|---|
| `V010` | `api-surface-incomplete` | A valid request of an OpenAPI operation, MCP item or GraphQL root field that no permanent mock matches, replayed against the live matcher |
| `V011` | `response-contract-drift` | A response whose status, `Content-Type`, required headers, header values or JSON body violate the specification, or a template that fails to render for a valid request |
| `V012` | `template-json-injection` | Request data that breaks the JSON a template writes it into, confirmed by rendering |
| `V013` | `envelope-hijack` | A template whose output is taken for a response envelope because its keys are a subset of `{"status", "headers", "body"}` |
| `V014` | `openapi-breaking-change` | A change that breaks existing clients of a baseline document |
| `U001` | `opaque-handler` | The response comes from a Rust or JS closure |
| `U006` | `unchecked-openapi-operation` | Coverage of an operation, or the paths it answers on, could not be decided |
| `U007` | `unchecked-file-body` | The body is an external file that was not loaded |
| `U008` | `unchecked-openapi-change` | Part of an operation whose compatibility could not be decided |
| `U009` | `unchecked-template` | A template that could not be rendered or whose data flow could not be followed |
| `U010` | `unchecked-coverage` | Coverage of an MCP or GraphQL item could not be decided |
| `U011` | `unchecked-response-contract` | A response that could not be compared with its schema, such as `patch:`, `sse:`, `ws:` and non-JSON bodies |

### Surface Coverage (`V010`)

A proof means that the language of paths of the operation is contained in the union of the paths of mocks that answer every request on them. A mock limited by `times` or `once` never counts. A mock with a query or header condition counts only when the operation requires that parameter and its schema implies the condition; one with a body condition never does.

- Requests are taken to go to the host a mock is pinned to, and to any path prefix named by `servers` or by a `serve: rest` mount. The proof states which.
- Path parameters are taken to be non-empty, and numbers and booleans to be sent in canonical decimal form. An `integer` parameter without a `minimum` includes negative numbers.
- When only conditional mocks match, the check tries a request per `oneOf`/`anyOf` branch and per top-level property of the body. One that no mock matches is a `V010`; if all of them match, the operation is `U006`.
- MCP items and GraphQL fields are proved when a mock constrains only the endpoint and the name, or when every value of a required `enum` argument has its own mock. GraphQL assumes clients name the operation after the field.

### Response Contracts (`V011`)

A response is compared with the most specific operation its mock can answer, so a `/users/me` mock is not held to `/users/{id}`. Bodies that are the same for every request are proved; `states:` and `on_conflict:` responses are rendered first. The runtime contract validator and an exact evaluator both have to accept a body, and a schema with a keyword neither evaluates is `U011`.

Templates are rendered for one request with only the required parameters and one with every parameter the template mentions, plus once per `{% if %}` branch.

### Template Data Flow (`V012`)

The template is followed through `{% if %}`, `{% for %}` and `{% set %}` with the JSON position of every interpolation. Data from `captures`, `query`, `headers`, `body`, `body_json`, `path` and `uri` is safe when it is `json_encode`d outside quotes, numeric, or a capture whose pattern excludes the characters that matter. Everything else is tried on hostile values.

```yaml
# V012: the capture regex `[^/]+` allows `"` and `\`
response:
  template: '{"greeting": "hello {{ captures.name }}"}'

# Fix: encode the whole value and drop the quotes
response:
  template: '{"greeting": {{ ("hello " ~ captures.name) | json_encode }}}'
```

`"{{ captures.name | json_encode }}"` is reported as well: `json_encode` writes its own quotes. Included templates, macros and `{% filter %}` blocks are not followed and give `U009`.

```yaml
# V013: `{"status": "ok"}` is read as a response envelope
response:
  template: |
    {%- if query.health -%}
    {"status": "ok"}
    {%- else -%}
    {"status": "ok", "version": "1.0"}
    {%- endif -%}
```

### Breaking Changes (`V014`)

`check_openapi_baseline(baseline, current, config)` compares two documents. Requests valid under the baseline have to stay valid, and responses of the new version have to be ones the baseline allowed.

It covers removed operations, parameters (path parameters by position, headers without regard to case), request bodies, media types, statuses including ranges and `default`, response headers, and the schemas of all of these, including a schema that appears or disappears. A new response status is reported as breaking. An operation it cannot decide is `U008` and does not stop the others. Security, servers, callbacks, links and parameter serialization styles are not compared.

## World

| Code | Rule | Severity | What It Means |
|---|---|---|---|
| `V020` | `world-schema-conflict` | `error` | Two loaded schemas disagree on the type, enum values, lifecycle states, requiredness or nullability of a field, including inside embedded objects. Differing bounds and patterns are not compared |
| `V021` | `world-state-empty-conflict` | `error` | A state's `empty: [field]` clears a field that is required and not nullable |
| `V022` | `world-field-constraint-conflict` | `error` | Field constraints that admit no value, or a `world.fields` rule that can produce a value the schema rejects |
| `V023` | `world-behaviour-conflict` | `error` / `warning` | A `serve.behaviour` that answers something a strictly validated document does not declare: `410` on `GET`, `PUT`, `PATCH` or `DELETE` of a removed record, `application/problem+json` where the error response (or `default`) declares other content, `304` or `412` |
| `V024` | `world-relation-cycle` | `error` / `info` | `error` for a cycle of required, non-nullable to-one relations, which no finite world satisfies; `info` for a nullable cycle under `cascade_delete: true`, which the store handles |
| `U012` | `unchecked-world` | `info` | A rule that does not state its values (`semantic`, `shape`, a template), a templated field, or a `V023` conflict while several OpenAPI documents are loaded and it is not known which one the mount serves |

## How Patterns Are Compared

Every string-level pattern in `ferrimock` — `UrlPattern` (`Exact`, `:param`, `{param}`, `Glob`, `Regex`, `Prefix`, `Suffix`, `HrefRegex`), `HostMatcher`, `HeaderMatchPattern`, `QueryMatchPattern`, `McpPattern`, `AiStringPattern`, `AiTextPattern`, and JSON Schema `pattern` + length bounds — compiles into a **Minterm-Partitioned Symbolic Finite Automaton (SFA)** minimized with **Hopcroft's algorithm**.

- **256-bit `ByteSet` Minterms:** Transitions are grouped into equivalence classes over `0x00..=0xFF` (`[u64; 4]`) so DFA determinization and product operations stay compact even for large Unicode character classes.
- **Exact Boolean Algebra:** `union`, `intersect`, `complement`, `difference`, `is_empty`, `is_subset_of`, and shortest printable-ASCII witness extraction (`shortest_witness` / `shortest_witness_avoiding`).
- **RFC 3629 UTF-8 Complement Guard:** Regular complement (`RegAst::any_utf8_char()` / `RegAst::any_utf8_star()`) complements strictly over valid 1-to-4-byte UTF-8 scalar sequences per RFC 3629, guaranteeing that complement/difference operations never synthesize invalid UTF-8 byte sequences as false witnesses.
- **Deterministic State Budgets:** Finite repetition expansion caps at `1024`, and DFA construction caps at `--max-states` (default `16384`). Exceeding the cap cleanly returns `UncheckedReason::AutomatonStateLimit` rather than hanging or OOMing.
