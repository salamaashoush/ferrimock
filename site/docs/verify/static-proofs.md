# Static Lattice & Contract Proofs

`ferrimock-verify`'s static verification engines analyze your mocks, OpenAPI/GraphQL/MCP specs, Tera templates, and Entity World offline in milliseconds — finding bugs before a single test executes.

## 1. Exact Routing Lattice Proofs (`sfa.rs` & `lattice.rs`)

URL patterns (`Exact`, `:param`, `{param}`, `Glob`, `Regex`, `Prefix`, `Suffix`, `HrefRegex`), `HostMatcher`s, header regexes, query matchers, and MCP/AI matchers are compiled into **Minterm Symbolic Finite Automata (SFAs)** minimized with Hopcroft's algorithm. Boolean operations (intersection, union, complement, emptiness, witness extraction) are exact over UTF-8 byte partitions.

### Diagnostic Codes

| Code | Rule | What It Proves |
|---|---|---|
| `V001` | `unsatisfiable-matcher` | Mock can mathematically **never** match any request (all 7 cross-protocol UNSAT axioms below) |
| `V002` | `shadowed-mock` | Mock is **completely shadowed** (either by one higher-priority mock or **collectively** by the union of several higher-priority mocks), with a self-verified witness |
| `V003` | `conditionally-shadowed-mock` | Mock is shadowed whenever an unconditional or broader higher-priority mock fires first |
| `V004` | `equal-priority-ambiguity` | Two equal-priority mocks have a reachable non-empty intersection (ordering depends on fragile load order) |
| `U002`..`U005` | `witness-verification-mismatch` / `unchecked-*` | Explicit epistemic transparency when automaton state budgets are exceeded or live witness replay diverges |

### All 7 Cross-Protocol UNSAT Axioms (`V001`)

During lowering into `RequestDomain`, `ferrimock-verify` proves emptiness across coupled cross-protocol constraints:

1. **MCP method coupling:** Non-wildcard `match.mcp` requires HTTP `POST`, contradicting a mock that restricts `methods:` to e.g. `GET`.
2. **AI / GraphQL protocol coupling:** Contradictory protocol method/path/body requirements (e.g., mutation restricted to `GET`, or AI protocol contradicting pinned method/body).
3. **Empty host or URL language:** A `HostMatcher` or URL regex/glob whose SFA accepts the empty language.
4. **Embedded `?query` vs `match.query` clash:** Exact URL with embedded query string (e.g., `/search?status=paid`) contradicting `match.query` (e.g., `status: "draft"` or `status: "!"`).
5. **Body / MCP / JSONPath conjunction conflicts:** Contradictory `BodyMatcher::All` JSON Path-Tree constraints, incompatible raw-byte regex + JSON constraints, or conflicting MCP `tool`/`prompt`/`arguments`/`params` constraints.
6. **Header & query conjunction contradictions:** Multiple constraints on the same header or query parameter whose `OptionSfa` intersection is empty (e.g., `present` + `absent`, or disjoint regexes).
7. **`HostMatcher` vs `Host` header / `HrefRegex`:** `match.host` contradicting an explicit `headers.host` matcher or a scheme-anchored `HrefRegex` URL pattern.

## 2. Schema Witnesses, Contracts & Tera Static Analysis (`schema_witness.rs`)

Using an Attouche-style algebraic JSON Schema witness generator and subtyping checker, `ferrimock-verify` validates mock responses and API evolution directly against OpenAPI 3.0/3.1, MCP manifests, and GraphQL SDL:

| Code | Rule | What It Catches |
|---|---|---|
| `V010` | `api-surface-incomplete` | Operations declared in OpenAPI, MCP manifests, or GraphQL SDL that no mock covers |
| `V011` | `response-contract-drift` | Mock response status, `Content-Type`, JSON body, or MCP `outputSchema` violates the attached spec |
| `V012` | `template-json-injection` | Unescaped Tera interpolation inside a JSON string (e.g., `"name": "{{ query.q }}"` without `\| json_encode`) where crafted input breaks JSON syntax |
| `V013` | `envelope-hijack` | Structured template whose interpolated input can inject or overwrite top-level `{status, headers, body}` envelope keys |
| `V014` | `openapi-breaking-change` | OpenAPI subtyping breaking changes between schema versions (tightened request constraints, widened/removed response fields, removed operations) |
| `U001`, `U006`, `U007` | `opaque-handler` / `unchecked-*` | Explicitly flags opaque JS/Rust handler closures or external file bodies that cannot be statically proved |

## 3. World Algebraic Consistency (`world_check.rs`)

Verifies structural soundness across merged multi-schema Worlds, state lifecycles, field overrides, and `serve.behaviour`:

| Code | Rule | What It Catches |
|---|---|---|
| `V020` | `world-schema-conflict` | Conflicting field types or nullability when merging OpenAPI + GraphQL schemas into one `World` |
| `V021` | `world-state-empty-conflict` | A machine state's `empty: [field]` clears a field declared `required: true, nullable: false` in the schema |
| `V022` | `world-field-constraint-conflict` | Contradictory `world.fields` overrides (e.g., `min > max`, `one_of` values outside schema `enum`, invalid regex `pattern`) |
| `V023` | `world-behaviour-conflict` | `serve.behaviour` contradictions against strict OpenAPI contracts (e.g., `soft_delete: true` emitting `410` or `problem_json: true` when undocumented under `validate: strict`) |
| `V024` | `world-relation-cycle` | Non-nullable self-relations or `cascade_delete: true` cycles that cannot be seeded or deleted cleanly |
