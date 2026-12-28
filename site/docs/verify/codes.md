# Codes

Every finding has a code and a rule name. `--accept` takes either. `V` is a violation, `U` something that was not decided, `E` a problem with the run itself.

`--accept` takes the code or the name of a rule: `V002` or `shadowed-mock`.

`--only` limits `ferrimock check` to some categories. `routing`, `contract`, `world`, `machine`, `invariant` and `mcp` run by default. `ai`, `trace`, `differential`, `linearizability` and `conformance` need a recording or a server, and have commands of their own.

## Routing

| Code | Rule(s) | Default Severity | Meaning |
|---|---|---|---|
| `V001` | `unsatisfiable-matcher` | `error` | Mock can never match any request |
| `V002` | `shadowed-mock` | `error` | Mock is completely shadowed by one or several mocks that take precedence |
| `V003` | `conditionally-shadowed-mock` | `info` | Mock only answers once `times:`, handler or scoped mocks before it step aside |
| `V003` | `overridden-operation` | `info` | An operation of a `serve:` mount that your own mocks answer instead |
| `V004` | `equal-priority-ambiguity` | `warning` | Two mocks of equal priority both match a request, so file order decides |
| `V005` | `duplicate-id` | `warning` | Two mocks of a file have the same `id` |
| `V006` | `empty-mock` | `warning` | A script that registers nothing, or an empty `request:` |
| `V007` | `unknown-key` | `error` | A key the format does not have, so it does nothing |
| `V008` | `unrendered-template` | `warning` | `json` or `text` holds a template expression, which is sent as it is written |

## Contracts and Templates

| Code | Rule(s) | Default Severity | Meaning |
|---|---|---|---|
| `V010` | `api-surface-incomplete` | `warning` / `error` | Operation/tool/resource/prompt/GraphQL root field in spec has no covering mock |
| `V011` | `response-contract-drift`, `ws-branch-drift` | `error` | Mock response status, `Content-Type`, JSON body, or MCP `outputSchema` violates spec |
| `V012` | `template-json-injection`, `html-escape-not-json-safe` | `error` | Request data can break the JSON a template writes |
| `V013` | `envelope-hijack` | `warning` / `error` | A template whose JSON has no keys but `status`, `headers` and `body` is taken for a response description |
| `V014` | `openapi-breaking-change` | `error` | `check spec` found a change that breaks existing clients |

## World

| Code | Rule(s) | Default Severity | Meaning |
|---|---|---|---|
| `V020` | `world-schema-conflict` | `error` | Merged OpenAPI/GraphQL schemas disagree on field type or nullability |
| `V021` | `world-state-empty-conflict` | `error` | Machine `State.empty` clears a field declared `required: true, nullable: false` |
| `V022` | `world-field-constraint-conflict` | `error` | Contradictory `world.fields` override (`min > max`, `one_of` outside `enum`, invalid regex, etc.) |
| `V023` | `world-behaviour-conflict` | `error` | `behaviour` (`soft_delete`, `problem_json`, `conditional`) contradicts `validate: strict` OpenAPI spec |
| `V024` | `world-relation-cycle` | `error` / `info` | `error` on non-nullable to-one/self-relation cycle; `info` on nullable `cascade_delete: true` cycle |

## State Machines and Invariants

| Code | Rule(s) | Default Severity | Meaning |
|---|---|---|---|
| `V030` | `unreachable-state`, `undeclared-target` | `error` | No path leads to a state, or a transition names one that is not declared |
| `V031` | `non-terminal-deadlock` | `error` | Nothing leaves a state that is not meant to be final |
| `V032` | `shadowed-timer`, `timer-cycle`, `timer-zeno-loop` | `warning` / `error` | Longer `after:` timer shadowed by earlier timer (`warning`), autonomous timer cycle (`error`), or 0ms Zeno loop (`error`) |
| `V033` | `missing-state-handler` | `error` | A mock with `responses` omits one or more reachable states of that machine |
| `V034` | `invariant-never`, `invariant-always`, `invariant-precedes`, `invariant-forbid-until`, `invariant-eventually`, `invariant-bounded-response`, `invariant-bounded-ok`, `invalid-invariant` | per invariant (`error` / `warning`) / `info` | Declarative `invariants:` safety/liveness/timed-response violation (or `bounded_ok` notice) |
| `V035` | `unsatisfiable-guard` | `error` | Tera `guard:` expression can never evaluate to `true` |
| `V036` | `tautological-guard` | `info` | Tera `guard:` expression always evaluates to `true` |

## Recordings (`check trace`)

| Code | Rule(s) | Default Severity | Meaning |
|---|---|---|---|
| `V060` | `trace-har-parse-error`, `trace-openapi-request-violation`, `trace-openapi-response-violation` | `error` | Invalid HAR or recorded request/response violates attached OpenAPI contract |
| `V061` | `trace-machine-illegal-transition`, `trace-machine-undeclared-state`, `trace-machine-empty-field-violation` | `error` | Observed `2xx` trajectory violates `machines:` graph or leaks a `State.empty` field |
| `V062` | `trace-cross-origin-secret-leak` | `error` | A secret, JWT or cookie of one origin was sent to another |
| `V063` | `trace-retry-backoff-violation` | `warning` / `error` | Client retried before `429`/`503` `Retry-After` (numeric or RFC 9110 HTTP-date) elapsed |
| `V064` | `trace-mcp-rpc-id-mismatch`, `trace-mcp-session-use-after-free` | `error` | Recorded MCP traffic reused a deleted session or mixed up JSON-RPC ids |
| `V065` | `trace-world-enum-drift`, `trace-world-lifecycle-drift`, `trace-world-nullability-drift` | `warning` | Recorded traffic drifted from `World` enums, lifecycles, or nullability |
| `V066` | `<invariant-id>` | per invariant | Declarative `invariants:` rule violated on a parametric trace slice |

## Live Servers (`check live`)

| Code | Rule(s) | Default Severity | Meaning |
|---|---|---|---|
| `V070` | `live-availability` | `error` | Live target unreachable, timed out, invalid UTF-8/JSON, or returned `5xx` |
| `V071` | `live-openapi-contract` | `error` | Live server response violated attached OpenAPI 3.0/3.1 schema |
| `V072` | `provider-breaking-drift` | `error` | Live server broke a contract satisfied by the mock |
| `V073` | `stale-mock-drift` | `warning` | Mock schema drifted behind the live server response |
| `V074` | `protocol-etag-not-modified`, `protocol-stale-if-match`, `protocol-idempotency-replay`, `protocol-idempotency-mismatch` | `error` | Broken HTTP `ETag`/`If-None-Match` (`304`), stale `If-Match` (`412`), or `Idempotency-Key` replay |
| `V075` | `resource-availability`, `lost-update`, `use-after-free` | `error` | Created resource missing on immediate `GET` or deleted resource still readable (`2xx`) |
| `V076` | `negative-data-rejection` | `error` | Server accepted invalid/malformed negative fuzz payload with `2xx` |
| `V077` | `cross-tenant-bola`, `ignored-auth` | `error` | Another tenant (`--other-auth`) or an anonymous caller could read or change what tenant A created |
| `V078` | `metamorphic-read-idempotence`, `metamorphic-limit`, `metamorphic-filter-soundness`, `metamorphic-pagination-partition` | `error` / `warning` | Two related requests got answers that cannot both be right, such as a filter that returns more |
| `V079` | `stale-mock-value-drift` | `info` / `warning` | Kinds of values in the mock differ from the live ones |
| `V083` | `sandbox-cleanup-incomplete` | `warning` | Something the run created could not be deleted |

## Concurrency (`--concurrency`)

| Code | Rule | Default Severity | Meaning |
|---|---|---|---|
| `V080` | `cas-linearizability` | `error` | Non-linearizable concurrent `If-Match`/`ETag` compare-and-swap history |
| `V081` | `idempotency-linearizability` | `error` | Non-linearizable concurrent `POST` requests sharing an `Idempotency-Key` |
| `V082` | `crud-linearizability` | `error` | Non-linearizable concurrent CRUD read/write/delete history |

## Implementations (`check conform`)

See [Checking an Implementation](/verify/conformance).

| Code | Rule | Default Severity | Meaning |
|---|---|---|---|
| `V100` | `conformance-deviation` | `error` | A running API and the machine disagree |
| `V101` | `conformance-race` | `error` | Simultaneous events had an outcome that neither order gives |
| `V102` | `conformance-data-rule` | `error` | A `conformance.rules` entry does not hold |
| `V103` | `conformance-server-error` | `error` | A step was answered with a 5xx |
| `V104` | `invalid-conformance` | `error` | The binding is wrong or could touch other data |
| `V105` | `conformance-complete` | `info` | The complete suite passed (`bounded_ok`, with its bound) |

## MCP and AI

| Code | Domain | Summary |
|---|---|---|
| `MCP-01`..`MCP-10` | MCP | Handshake (`01`), HTTP framing (`02`), sessions & `DELETE` UAF (`03`), `Last-Event-ID` SSE (`04`), catalog & Draft 2020-12 (`05`), tool fuzzing & `outputSchema` (`06`), resources/prompts (`07`), static tool-poisoning & dynamic rug-pull (`08`), differential `--manifest` (`09`) |
| `AI-00`..`AI-04` | LLM Streaming SSE | Transport & truncated SSE framing (`00`), OpenAI Chat (`01`), OpenAI Responses (`02`), Anthropic Messages (`03`), Google Gemini (`04`) |

## Not Decided

| Code | Rule(s) | Trigger |
|---|---|---|
| `E001` | `nothing-verified` | No obligation was decided (always fails) |
| `E002` | `input-not-loaded` | An input could not be loaded (always fails) |
| `U100` | several | Part of a conformance run was not checked, see [Checking an Implementation](/verify/conformance) |
| `U001` | `opaque-handler` | Mock uses an opaque Rust/JS closure handler whose body cannot be inspected statically |
| `U001` | `served-from-document` | A `serve:` mount answers from its document at run time, so its answers are not read here; reported once for each mount |
| `U002` | `witness-verification-mismatch` | The model and the real `MockMatcher` disagree about a request |
| `U003` | `unchecked-matcher` | Unsupported regex feature, state budget exceeded, or cross-domain JSON + raw-byte regex |
| `U004` | `unchecked-shadowing` | Neither reachable nor shadowed could be established |
| `U005` | `unchecked-ambiguity` | Overlap could not be confirmed or excluded |
| `U006` | `unchecked-openapi-operation` | OpenAPI operation schema uses non-algebraic/unsupported keyword or hit witness budget |
| `U007` | `unchecked-file-body` | Mock serves an external file body not statically analyzed for contract subsumption |
| `U008` | `unchecked-openapi-change` | Part of an OpenAPI baseline comparison could not be decided |
| `U009` | `unchecked-template` | Request data in a template could not be followed |
| `U010` | `unchecked-coverage` | Coverage of an operation could not be decided |
| `U011` | `unchecked-response-contract` | A response could not be checked against its contract |
| `U012` | `unchecked-world` | A `world:` rule could not be checked |
| `U015` | `script-not-checked` | Node only: a script mock file in a checked directory, which an offline check does not load |
| `U030` | `opaque-handler-machine-reachability`, `opaque-handler-machine-deadlock`, `reachability-unconfirmed`, `deadlock-unconfirmed`, `state-handler-unconfirmed`, `unfired-event`, `trace-only-invariant`, `scoped-invariant-unchecked`, `ambiguous-invariant-machine` | Something about a machine or invariant needs a recording, a handler hides it, or no mock fires the event |
| `U034` | `undecided-invariant`, `client-dependent-liveness`, `vacuous-invariant`, `ambiguous-name` | An invariant that was not decided, or that nothing puts to the test |
| `U035` | `opaque-guard` | Tera guard expression uses dynamic/unsupported construct outside the decidable AST fragment |
| `U060` | `trace-openapi-unmatched`, `trace-openapi-body-not-recorded`, `trace-har-timestamps`, `trace-har-opaque-body` | Recorded traffic that could not be checked |
| `U061` | `trace-machine-undecided` | A recording does not show whether a machine was followed |
| `U066` | `<invariant-id>` | A recording does not decide an invariant |
| `U070` | `live-operation-unchecked` | Operations that were not exercised, and why |
| `U075` | `sandbox-resource-unchecked` | Sandbox checks that could not run on a collection |
| `U077` | `object-authorization-unchecked` | Access control was not checked |
| `U078` | `metamorphic-pagination-partition` | Endpoint returned too few items or non-uniform pagination to check partition cleanly |
| `U083` | `sandbox-cleanup-incomplete` | Resources that cannot be deleted or identified |
| `U080` | `concurrency-requires-sandbox`, `cas-linearizability` | Concurrency was asked for without a sandbox, or the search ran out of steps |
| `U081` | `idempotency-linearizability` | Idempotency linearizability search hit budget or endpoint lacked `POST` support |
| `U082` | `crud-linearizability` | CRUD linearizability search hit budget or endpoint lacked CRUD operations |
| `U090` | `offline-category-requires-runtime` | Online/trace-only category was asked for in a run that is neither |
