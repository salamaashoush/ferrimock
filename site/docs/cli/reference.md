# CLI Reference

Every `ferrimock` subcommand accepts global flags:

| Global Flag | Env Var | Default | Description |
|---|---|---|---|
| `--seed <N>` | `FERRIMOCK_SEED` | — | Reproducible seed for fake data, Entity World, and media generators |
| `--config <PATH>` | `FERRIMOCK_CONFIG` | — | Path to configuration file |
| `--log-level <LEVEL>` | `FERRIMOCK_LOG` | `warn` | `error`, `warn`, `info`, `debug`, `trace` |
| `-v`, `--verbose` | — | `false` | Shorthand for `--log-level=debug` |
| `--quiet` | — | `false` | Suppress all output except errors |
| `--color <MODE>` | `FERRIMOCK_COLOR` | `auto` | `auto`, `always`, `never` (respects `NO_COLOR`) |

---

## `ferrimock mock` (alias: `m`)

Manage, test, convert, consolidate, and serve declarative mocks.

### `ferrimock mock serve` (alias: `sv`)

Serve mocks over HTTP (REST, GraphQL, MCP, AI, SSE, WebSockets) with optional hot reload and `/__mock/*` management endpoints:

```bash
ferrimock mock serve ./mocks --port 3006 --watch --cors --log-matches
ferrimock mock serve -f mocks/api.yaml --enable-render-endpoint
```

Key flags:
- `[DIR]` / `-m, --mocks <DIR>` — Mock collections directory
- `-f, --mock-file <FILE>` — Load an additional specific mock file
- `-p, --port <PORT>` (default `3006`), `--host <HOST>` (default `127.0.0.1`)
- `-w, --watch` — Hot-reload YAML/JSON/HAR/JS/TS mock files on save
- `--cors` — Enable permissive CORS headers
- `--log-matches` — Log matched mock ID, captures, and elapsed time per request
- `--enable-render-endpoint` — Expose `POST /__mock/render` and `GET /__mock/list`
- `--no-explain` — Omit near-miss explanation payloads from `404` responses

### Other `ferrimock mock` Subcommands

| Command | Alias | Purpose & Examples |
|---|---|---|
| `ferrimock mock create [URL]` | `new` | Create a mock from flags (`-m GET -s 200 -b @body.json --template -k http\|ws\|sse`) or launch interactive wizard (`-I`) |
| `ferrimock mock list` | `ls` | List loaded mocks (`-c <COLLECTION>`, `-v`) |
| `ferrimock mock show <ID>` | `s` | Print one mock's full definition |
| `ferrimock mock test <PATH>` | `t` | Dry-run matcher without a server (`-m GET -q "a=1" -H "K: V" -b @body.json --render --debug --json`) |
| `ferrimock mock validate [PATH]` | `v` | Validate syntax & references (`-f text\|json`, `--stdin --file-format yaml`) |
| `ferrimock mock format [PATH]` | `fmt` | Canonical formatting (`--check` exits 1 on diff, `--stdin --file-format yaml`) |
| `ferrimock mock convert <HAR> <OUT>` | `conv` | Convert HAR to mock collection (`--domains`, `--static-assets`, `--absolute-urls`, `--keep-sensitive-headers`, `--extract-bodies`, `--flatten-repeats`, `--no-delays`) |
| `ferrimock mock export -o <FILE>` | `exp` | Export a mock collection to HAR (`-d <DIR>`, `-c <NAME>`) |
| `ferrimock mock consolidate <IN> <OUT>` | `opt` | Linear `O(N)` pattern consolidation (`-f yaml\|json`, `--min-pattern 3`, `--generalize`, `--no-templates`, `--verify <REC>`, `--fail-under 0.95`) |
| `ferrimock mock reload` / `recordings` | `r` / `rec` | Inspect reload count or list recorded sessions |

---

## `ferrimock check` (alias: `chk`)

Pure-Rust formal verification over mocks, specs, state machines, HAR traces, live APIs, MCP servers, and AI streams.

### Shared Flags (all `check` modes)

- `--format <text|json|sarif|junit>` (default `text`), `-o, --output <FILE>`
- `--export-repro <curl|vitest|rust|har>`, `--repro-out <FILE>`
- `--rules <CSV>` — Filter categories (`routing,contract,world,machine,invariant,mcp,ai,trace,differential,linearizability,all`)
- `--accept <RULE>` (repeatable) — Accept known rule name or code (`V002`, `shadowed-mock`)
- `--lenient` — Downgrade non-fatal warnings
- `--max-depth <N>` (default `12`), `--max-states <N>` (default `16384`)

### Static Proofs, Quint Export, HAR Trace RV & Live Differential

```bash
# Static formal proofs against OpenAPI / MCP / GraphQL specs
ferrimock check ./mocks --openapi api.openapi.yaml --mcp-manifest ops.mcp.json --graphql schema.graphql

# Export declared machines & invariants as a Quint (.qnt) specification
ferrimock check mocks/orders.yaml --export-quint orders.qnt

# Offline HAR trace runtime verification (V060..V065)
ferrimock check ./mocks --trace session.har --openapi api.openapi.yaml

# Live differential verification (--safe read-only default, or --mode sandbox)
ferrimock check ./mocks --against http://127.0.0.1:8080 --safe
ferrimock check ./mocks --against http://127.0.0.1:8080 --mode sandbox --concurrency 8 --auth-a "Bearer A" --auth-b "Bearer B" --max-sequences 16
```

### `ferrimock check mcp`

Audit a live Streamable HTTP or `stdio` MCP server (`MCP-01..09`):

```bash
ferrimock check mcp http://127.0.0.1:3006/mcp --manifest ops.mcp.json --strict
ferrimock check mcp --stdio "ferrimock mcp serve --stdio -f mocks/ops.yaml"
```

Flags: `--stdio <CMD>`, `--manifest <FILE>`, `--safe` (default), `--allow-destructive`, `--strict`, `-H <K:V>`, `--timeout-ms <MS>` (default `5000`).

### `ferrimock check ai`

Verify a live LLM streaming SSE endpoint (`AI-01..04`):

```bash
ferrimock check ai http://127.0.0.1:3006/v1/chat/completions --protocol openai_chat
ferrimock check ai https://api.anthropic.com/v1/messages --protocol anthropic -H "x-api-key: $KEY" --body @req.json --tool-schema tools.json
```

Flags: `--protocol <openai_chat|openai_responses|anthropic|gemini>`, `-H <K:V>`, `--body <JSON_OR_@FILE>`, `--tool-schema <FILE>`, `--timeout-ms <MS>` (default `30000`).

---

## `ferrimock mcp`

First-class MCP server tooling:

```bash
# Introspect live Streamable HTTP MCP server into .mcp.json or .mcp.yaml
ferrimock mcp introspect http://localhost:8080/mcp -o ops.mcp.json --bearer "$TOKEN" --format json

# Serve MCP mocks over newline-delimited JSON stdio (zero stdout logs) or Streamable HTTP
ferrimock mcp serve --stdio -f mocks/ops-mcp.yaml --url /mcp
ferrimock mcp serve -m ./mocks --port 3006 --watch --cors

# List MCP endpoints, tools, resources, templates, and prompts
ferrimock mcp list -m ./mocks --json
```

---

## `ferrimock proxy` (alias: `px`)

Streaming reverse proxy and forward `HTTP_PROXY`/`HTTPS_PROXY` selective `CONNECT` MITM proxy with VCR cassette modes:

```bash
# Reverse proxy (longest prefix wins; mocks first)
ferrimock proxy -r /api=http://localhost:8080 -r /=http://localhost:5173 --mocks ./mocks --watch

# Forward selective MITM proxy + VCR cassette recording/replay
ferrimock proxy --forward --mitm selective --ca-dir ~/.ferrimock-ca --vcr record-new --cassette ./cassettes/api.yaml
ferrimock proxy --forward --mitm all --vcr replay-strict --cassette ./cassettes/api.yaml
ferrimock proxy --ca-dir ~/.ferrimock-ca --ca-cert > ca.pem
```

Key flags:
- `[UPSTREAM]`, `-r, --route PREFIX=UPSTREAM`, `-p, --port` (default `3010`), `--host` (default `127.0.0.1`)
- `-m, --mocks <DIR>`, `-f, --mock-file <FILE>`, `-w, --watch`, `--no-mocks`, `--strip-prefix`, `--preserve-host`
- `--tls`, `--tls-cert <FILE>`, `--tls-key <FILE>`, `--tls-name <NAME>`
- `--forward`, `--mitm <selective|all|off>`, `--ca-dir <DIR>`, `--ca-cert`, `--bypass-host <HOST>`
- `--vcr <passthrough|replay-strict|record-new|record-all>`, `--cassette <PATH>`
- `--record <DIR>`, `--record-format <FORMAT>`, `--insecure`, `--no-http2`, `--timeout <SECS>`

---

## `ferrimock world` (alias: `w`)

Inspect, lint, and calibrate spec-derived Entity Worlds:

```bash
ferrimock world explain --dir ./mocks --verbose
ferrimock world doctor --dir ./mocks --lenient --accept <CHECK>
ferrimock world fit recording.har --dir ./mocks --out mocks/world.yaml
```

---

## `ferrimock diff`

Semantic breaking-change diff between HAR recordings, mock collections, or directories:

```bash
ferrimock diff baseline.har candidate.har \
  --ignore-volatile \
  --ignore-header x-request-id \
  --latency-threshold 50.0 \
  --fail-on-breaking \
  --json
```

---

## `ferrimock fake` (alias: `f`)

Generate deterministic fake values, procedural images (21 kinds), multi-page PDFs (20 presets), preview templates, or run an HTTP fake-data server:

```bash
ferrimock fake data email -n 10 -f json
ferrimock fake image screenshot --dark -W 1440 -H 900 -o app.png
ferrimock fake pdf --preset invoice --pages 2 --table 6x4 --chart bar:8 --watermark DRAFT -o invoice.pdf
ferrimock fake list --category pdf
ferrimock fake preview '{"name":"{{ fake_name() }}"}' -n 3
ferrimock fake serve --port 3005 --cors
```

---

## Utilities

- `ferrimock completions <bash|zsh|fish|elvish|powershell>` (alias: `comp`)
- `ferrimock manpage`
- `ferrimock self-update [--check]` (alias: `up`)
