# Static Lattice & Contract Proofs

`ferrimock-verify`'s static verification engines analyze your mocks, OpenAPI 3.0/3.1 specs, MCP manifests, GraphQL SDL, Tera templates, and Entity `World` offline in milliseconds — finding unreachable routes, contract drift, injection bugs, and schema contradictions before a single test executes.

## 1. Minterm-Partitioned SFA Engine (`sfa.rs`)

Every string-level pattern in `ferrimock` — `UrlPattern` (`Exact`, `:param`, `{param}`, `Glob`, `Regex`, `Prefix`, `Suffix`, `HrefRegex`), `HostMatcher`, `HeaderMatchPattern`, `QueryMatchPattern`, `McpPattern`, `AiStringPattern`, `AiTextPattern`, and JSON Schema `pattern` + length bounds — compiles into a **Minterm-Partitioned Symbolic Finite Automaton (SFA)** minimized with **Hopcroft's algorithm**.

- **256-bit `ByteSet` Minterms:** Transitions are grouped into equivalence classes over `0x00..=0xFF` (`[u64; 4]`) so DFA determinization and product operations stay compact even for large Unicode character classes.
- **Exact Boolean Algebra:** `union`, `intersect`, `complement`, `difference`, `is_empty`, `is_subset_of`, and shortest printable-ASCII witness extraction (`shortest_witness` / `shortest_witness_avoiding`).
- **RFC 3629 UTF-8 Complement Guard:** Regular complement (`RegAst::any_utf8_char()` / `RegAst::any_utf8_star()`) complements strictly over valid 1-to-4-byte UTF-8 scalar sequences per RFC 3629, guaranteeing that complement/difference operations never synthesize invalid UTF-8 byte sequences as false witnesses.
- **Deterministic State Budgets:** Finite repetition expansion caps at `1024`, and DFA construction caps at `--max-states` (default `16384`). Exceeding the cap cleanly returns `UncheckedReason::AutomatonStateLimit` rather than hanging or OOMing.

## 2. Request Lattice & JSON Path-Tree Solver (`lattice.rs`)

Mocks are partitioned by `MockScope` and ordered in exact `RoutingSnapshot` precedence order (`priority` descending, `insertion_seq` ascending, `id` ascending). Each mock lowers into a multi-dimensional `RequestDomain` covering HTTP method set, URL/path+query SFAs, host + optional scheme set, header `OptionSfa` maps, query `OptionSfa` maps, and body constraints.

- **JSON Path-Tree Solver (`JsonTree`):** Unifies nested JSONPath expressions (`$.a.b[0].c` or `a.b[0].c`), exact JSON literals, and MCP `"~<regex>"` string-language SFAs over object keys and array indices, synthesizing minimal concrete JSON payloads for counterexamples.
- **HTTPS Scheme & `Exact`/`ExactOrigin` Default-Port Parity:** `HostMatcher::ExactOrigin` extracts required URL schemes (`http`, `https`, `ws`, `wss`), normalizes default ports (`:80` / `:443`) identically to `ferrimock`'s runtime matcher, and passes both `host` and `scheme` into synthesized `ConcreteRequest` witnesses and live `MockMatcher` self-verification.
- **Cedar-Style Witness Self-Verification:** Before emitting `V002` or `V004`, `lattice.rs` replays the synthesized witness against the live `MockMatcher` (built once per scope). If the runtime disagrees, it downgrades to **`U002` (`witness-verification-mismatch`)** instead of emitting a false positive.

### Routing Lattice Diagnostic Codes

| Code | Rule | Severity / Verdict | What It Proves |
|---|---|---|---|
| `V001` | `unsatisfiable-matcher` | `error` / `violated` | Mock can mathematically **never** match any request (all 7 cross-protocol UNSAT classes below) |
| `V002` | `shadowed-mock` | `error` / `violated` | Mock is **completely shadowed** — either by a single higher-precedence permanent mock or **collectively** by the union of several permanent blockers (`M_k \ U M_j = empty`), self-verified |
| `V003` | `conditionally-shadowed-mock` | `info` / `proved` | Mock is covered only when including finite (`times`/`once`) or fallthrough predecessors, and becomes reachable once they exhaust or fall through |
| `V004` | `equal-priority-ambiguity` | `warning` / `violated` | Two equal-priority permanent mocks have a **reachable** non-empty intersection (not already blocked by a strictly higher-priority mock), self-verified |
| `U002` | `witness-verification-mismatch` | `info` / `unchecked` | Symbolic witness disagreed with live `MockMatcher` during Cedar self-verification |
| `U003` | `unchecked-matcher` | `info` / `unchecked` | Matcher hit state cap, unsupported regex feature, or **cross-domain JSON + raw-byte regex** (`CrossDomainJsonByteRegex`) |
| `U004` | `unchecked-shadowing` | `info` / `unchecked` | Domain subtraction exceeded fragment (`256`) or DFA state budget |
| `U005` | `unchecked-ambiguity` | `info` / `unchecked` | Equal-priority overlap or reachability subtraction exceeded budget |

### All 7 Cross-Protocol UNSAT Axioms (`V001`)

During lowering into `RequestDomain`, `lattice.rs` proves emptiness across coupled constraints:

1. **MCP method coupling:** Non-wildcard `match.mcp` requires HTTP `POST`, contradicting a mock whose `methods:` excludes `POST` (e.g. `GET`).
2. **AI / GraphQL protocol coupling:** Contradictory protocol method/path/body requirements (e.g., a GraphQL `mutation` restricted to `GET`, or an AI protocol matcher contradicting a pinned method or non-JSON body).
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
    response: { status: 200, body: { id: "{{ captures.id }}" } }

  - id: users-post
    priority: 10
    match: { method: POST, url: "/api/users/:id" }
    response: { status: 201, body: { created: true } }

  - id: users-fallback   # V002: collectively shadowed by [users-get, users-post]!
    priority: 1
    match: { methods: [GET, POST], url: "/api/users/42" }
    response: { status: 200, body: { fallback: true } }
```

## 3. Attouche-Style Schema Witnesses, Contracts & Tera Analysis (`schema_witness.rs`)

Inspired by Attouche et al. (PVLDB 2022), `schema_witness.rs` compiles JSON Schema 2020-12 / OpenAPI 3.0 & 3.1 schemas into an algebraic `SchemaExpr` backed by `Sfa`:

- **Exact Numeric Interval Arithmetic:** Intersects `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`, and `multipleOf` over `integer` and `number` domains, cleanly detecting empty numeric intervals (e.g., `exclusiveMinimum: 5, exclusiveMaximum: 6` on `type: integer`).
- **Multi-Negation Backtracking & `Not(Const)` Elimination:** Handles negated subschemas (`not`), `oneOf` exclusivity, `enum` exclusions, and multiple negated property/item constraints via bounded DNF backtracking (`MAX_WITNESS_BRANCHES = 256`, `MAX_SCHEMA_DEPTH = 12`).
- **Standard Format SFAs:** Compiles standard JSON Schema `format` keywords directly into exact regular automata for `uuid`, `date`, `date-time`, `email` / `idn-email`, `ipv4`, and `uri` / `url` / `iri`. Subtyping is sound in both directions: `format: uuid` is proved a subtype of plain `string`, while plain `string` is never falsely proved a subtype of `format: uuid` (and unknown negated formats downgrade cleanly to `Unchecked`).

### Contract, Template & Subtyping Diagnostic Codes

| Code | Rule | What It Catches |
|---|---|---|
| `V010` | `api-surface-incomplete` | Operations declared in OpenAPI 3.0/3.1, tools/resources/prompts in MCP manifests, or root Query/Mutation fields in GraphQL SDL that no enabled mock covers |
| `V011` | `response-contract-drift` | Mock response status code, `Content-Type`, JSON body, or MCP `outputSchema` violates the attached specification |
| `V012` | `template-json-injection` | Unescaped quoted (`"{{ captures.id }}"`) or unquoted Tera capture interpolation inside a JSON body where the route capture regex permits a JSON-breaking character — self-verified by rendering and parsing JSON |
| `V013` | `envelope-hijack` | Tera template branch renders a JSON object whose top-level keys are a non-empty subset of `{"status", "headers", "body"}`, which `looks_like_response_envelope` interprets as a response envelope instead of a response body |
| `V014` | `openapi-breaking-change` | Sound OpenAPI subtyping (`diff_openapi_breaking`) between two spec versions: removed operations/statuses, tightened request constraints, or widened/incompatible response schemas (invariant to benign path parameter renames like `{id}` → `{userId}`) |
| `U001` | `opaque-handler` | Mock uses a Rust or JS closure handler whose response cannot be statically proved |
| `U006` | `unchecked-openapi-operation` | Operation schema uses an unsupported dynamic keyword or exceeded witness budget |
| `U007` | `unchecked-file-body` | Mock serves an external file body not statically verified against the contract |

### Tera `{%- if -%}` Branch Analysis, Injection (`V012`) & Envelope Hijack (`V013`)

`schema_witness.rs` extracts every branch of Tera conditionals — including whitespace-trimming tags (`{%- if ... -%}`, `{%- elif ... -%}`, `{%- else -%}`, `{%- endif -%}`) — and validates each branch independently:

```yaml
# V012 (template-json-injection) — capture regex `[^/]+` allows `"` or `\`
response:
  body: '{"name": "{{ captures.name }}"}'

# Fix: pipe through `json_encode` (or tighten the capture regex)
response:
  body: '{"name": {{ captures.name | json_encode }}}'
```

```yaml
# V013 (envelope-hijack) — `looks_like_response_envelope` treats `{"status": "ok"}`
# as a response envelope because its keys are a subset of {"status", "headers", "body"}!
response:
  body: |
    {%- if query.health -%}
    {"status": "ok"}
    {%- else -%}
    {"status": "ok", "version": "1.0"}
    {%- endif -%}
```

## 4. World Algebraic Consistency (`world_check.rs`)

When you combine multiple specs, `machines:`, `world.fields`, and `serve.behaviour` into a unified `World`, `world_check.rs` verifies five algebraic soundness properties:

| Code | Rule | Severity | What It Catches |
|---|---|---|---|
| `V020` | `world-schema-conflict` | `error` | Conflicting field types or nullability when merging multiple OpenAPI / GraphQL schemas into one `World` |
| `V021` | `world-state-empty-conflict` | `error` | A machine state's `empty: [field]` clears a field declared `required: true, nullable: false` in the schema |
| `V022` | `world-field-constraint-conflict` | `error` | Contradictory `world.fields` overrides (`min > max`, `one_of` values outside schema `enum`, invalid regex `pattern`, or type mismatch) |
| `V023` | `world-behaviour-conflict` | `error` | `serve.behaviour` contradictions against `validate: strict` OpenAPI specs (e.g., `soft_delete: true` emitting `410`, `problem_json: true` emitting `application/problem+json`, or `conditional` emitting `412` when undocumented) |
| `V024` | `world-relation-cycle` | `error` / `info` | **`error`** for non-nullable self-relations or non-nullable to-one cycles that cannot be seeded finitely; **`info`** for nullable `cascade_delete: true` cycles (`EntityStore` terminates safely via a fixpoint `seen` set, so nullable cascade cycles are informational rather than fatal) |
