# CLI Reference

Every `ferrimock` subcommand accepts global flags:

| Global Flag | Env Var | Default | Description |
|---|---|---|---|
| `--seed <N>` | `FERRIMOCK_SEED` | — | Reproducible seed for fake data, Entity World, differential fuzzing, and media generators |
| `--config <PATH>` | `FERRIMOCK_CONFIG` | — | Path to configuration file |
| `--log-level <LEVEL>` | `FERRIMOCK_LOG` | `warn` | `error`, `warn`, `info`, `debug`, `trace` |
| `-v`, `--verbose` | — | `false` | Shorthand for `--log-level=debug` |
| `--quiet` | — | `false` | Suppress all output except errors |
| `--color <MODE>` | `FERRIMOCK_COLOR` | `auto` | `auto`, `always`, `never` (respects `NO_COLOR`) |

### Exit Codes

| Exit Code | Meaning |
|---|---|
| `0` | Command succeeded (`ferrimock check` passed, `format --check` had no diffs, `diff --fail-on-breaking` found 0 breaking changes) |
| Non-zero (`1`) | Execution error, verification violation (`ferrimock check`), formatting drift (`format --check`), breaking API diff (`diff --fail-on-breaking`), or fidelity failure (`consolidate --fail-under`) |

---

## `ferrimock mock` (alias: `m`)

Manage, create, dry-run, validate, format, convert, consolidate, and serve declarative mocks (YAML, JSON, `.har`, `.har.gz`, Playwright `.har.zip`, and JS/TS handlers).

### `ferrimock mock serve` (alias: `sv`)

Serve mocks over HTTP (REST, GraphQL, MCP Streamable HTTP, AI/LLM JSON & SSE, SSE, WebSockets) with optional hot reload and `/__mock/*` management endpoints:

```bash
ferrimock mock serve ./mocks --port 3006 --watch --cors --log-matches
ferrimock mock serve -f mocks/api.yaml --enable-render-endpoint
```

| Flag | Default | Description |
|---|---|---|
| `[DIR]` / `-m, --mocks <DIR>` | configured dir | Mock collections directory |
| `-f, --mock-file <FILE>` | — | Load an additional specific mock file (can be combined with `--mocks`) |
| `-p, --port <PORT>` | `3006` | TCP port to listen on |
| `--host <HOST>` | `127.0.0.1` | Host interface to bind |
| `-w, --watch` | `false` | Hot-reload YAML/JSON/HAR/JS/TS mock files on save |
| `--cors` | `false` | Enable permissive CORS headers |
| `--enable-render-endpoint` | `false` | Expose `POST /__mock/render` and `GET /__mock/list` |
| `--log-matches` | `false` | Log matched mock ID, captures, and elapsed time per request |
| `-v, --verbose` | `false` | Verbose request logging |
| `-o, --open` | `false` | Open browser to the server URL |
| `--no-explain` | `false` | Omit near-miss explanation payloads from `404` responses |

### `ferrimock mock consolidate` (alias: `opt`)

Linear `O(N)` pattern consolidation turning large recordings or HAR files into parameterized, templated mocks — optionally guided by a declarative JSON/YAML consolidation profile:

```bash
ferrimock mock consolidate recordings/session.har mocks/api.yaml -f yaml --profile profile.yaml
ferrimock mock consolidate recordings/session.json mocks/api.yaml --generalize --verify recordings/session.json --fail-under 0.95
```

| Flag | Default | Description |
|---|---|---|
| `<INPUT>` `<OUTPUT>` | required | Input mock collection or HAR file and output path |
| `-f, --format <json\|yaml>` | `json` | Output serialization format |
| `--min-pattern <N>` | `3` | Minimum similar requests required to form a pattern |
| `--no-templates` | `false` | Skip dynamic template extraction |
| `--generalize` | `false` | Parameterize and template endpoints recorded only once |
| `--profile <FILE>` | — | Declarative consolidation profile file (JSON or YAML: `literal_segments`, `placeholder_rules`, `field_type_overrides`, `download_hosts`, `pagination_fields`, `redact_fields`) |
| `--verify <RECORDING>` | — | Replay a recording (JSON/YAML/HAR) through the consolidated mocks and measure fidelity |
| `--fail-under <RATIO>` | — | Exit non-zero if behavioural fidelity falls below `RATIO` (requires `--verify`) |
| `-v, --verbose` | `false` | Print detailed consolidation statistics |

### `ferrimock mock convert` (alias: `conv`)

Convert `.har`, `.har.gz`, or Playwright `.har.zip` archives into clean, replay-ready mock collections:

```bash
ferrimock mock convert checkout.har.zip mocks/checkout.yaml --domains api.example.com --no-delays
```

| Flag | Default | Description |
|---|---|---|
| `<INPUT>` `<OUTPUT>` | required | Input HAR / `.har.gz` / `.har.zip` file and output mock file |
| `-f, --format <json\|yaml>` | from extension (fallback `yaml`) | Output serialization format |
| `--domains <DOMAINS>` | all | Comma-separated allowed hostnames (subdomains included automatically) |
| `--static-assets` | `false` | Include static assets (`.js`, `.css`, images, fonts, etc.) |
| `--absolute-urls` | `false` | Keep absolute URLs instead of normalizing to relative paths |
| `--preflight` | `false` | Include `OPTIONS` preflight requests |
| `--redirects` | `false` | Include `3xx` redirect responses |
| `--browser-headers` | `false` | Keep browser headers (`sec-ch-*`, `sec-fetch-*`, etc.) |
| `--keep-sensitive-headers` | `false` | Keep `Authorization`, `Cookie`, and `Set-Cookie` headers |
| `--keep-infra-headers` | `false` | Keep infrastructure headers (`date`, `server`, `x-envoy-*`, `alt-svc`) |
| `--extract-bodies` | `false` | Extract large/binary response bodies to separate files |
| `--body-threshold-kb <KB>` | `100` | Threshold in KB for `--extract-bodies` |
| `--flatten-repeats` | `false` | Answer repeated identical requests with the first recording instead of sequencing with `once: true` |
| `--no-delays` | `false` | Drop recorded HAR timings instead of preserving them as `delay` |
| `-I, --interactive` | `false` | Interactive pattern editing |

### Other `ferrimock mock` Subcommands

| Command | Alias | Flags & Purpose |
|---|---|---|
| `ferrimock mock create [URL]` | `new` | Create a mock from flags (`-o/--output`, `-m/--method`, `-s/--status`, `-b/--body <JSON_OR_@FILE>`, `-t/--template`, `-i/--id`, `-p/--priority`, `-c/--collection`, `-k/--kind http\|ws\|sse`) or launch interactive wizard (`-I/--interactive` or omit `URL`) |
| `ferrimock mock list` | `ls` | List loaded mocks (`-c/--collection <NAME>`, `-v/--verbose`) |
| `ferrimock mock show <MOCK_ID>` | `s` | Print one mock's full definition |
| `ferrimock mock test <PATH>` | `t` | Dry-run matcher without a server (`-m/--method`, `-q/--query`, `-H/--header "K: V"`, `-b/--body <JSON_OR_@FILE>`, `-r/--render`, `-d/--debug`, `-f/--mock-file`, `-j/--json`) |
| `ferrimock mock validate [PATH]` | `v` | Validate syntax, templates & references (`-f/--format text\|json`, `--stdin --file-format json\|yaml\|yml`) |
| `ferrimock mock format [PATH]` | `fmt` | Canonical formatting (`--check` exits 1 on diff, `--stdin --file-format json\|yaml\|yml`) |
| `ferrimock mock export -o <FILE>` | `exp` | Export a mock collection to HAR (`-d/--dir <DIR>`, `-c/--collection <NAME>`) |
| `ferrimock mock reload` | `r` | Load collections directory and report mock count (`-d/--dir <DIR>`) |
| `ferrimock mock recordings` | `rec` | List recorded sessions (`-d/--dir <DIR>`) |

---

## `ferrimock check` (alias: `chk`)

Pure-Rust formal verification (`ferrimock-verify`) over mock suites, API specs, timed state machines, HAR traces, live APIs, MCP servers, and streaming LLM endpoints.

### Shared Flags (Available on `check`, `check mcp`, and `check ai`)

| Flag | Default | Description |
|---|---|---|
| `--format <text\|json\|sarif\|junit>` | `text` | Output format (`sarif` emits SARIF 2.1.0; `junit` emits JUnit XML) |
| `-o, --output <FILE>` | stdout | Write rendered report to `FILE` |
| `--export-repro <curl\|vitest\|rust\|har>` | — | Export runnable counterexample reproducers |
| `--repro-out <FILE>` | stdout | Write exported reproducer to `FILE` (when omitted, report moves to stderr so stdout stays clean) |
| `--accept <RULE>` | — | Repeatable. Suppress failure for a rule code, name, or alias (`V002`, `shadowed-mock`, `dead-mock`, `unsat-matcher`, `priority-tie`) |
| `--lenient` | `false` | Downgrade non-fatal warnings so CI can adopt checks incrementally |
| `--rules <CSV>` | static set | Comma-separated categories: `routing`, `contract`, `world`, `machine`, `invariant`, `mcp`, `ai`, `trace`, `differential`, `linearizability`, `all` |
| `--max-depth <N>` | `12` | Maximum exploration depth for bounded EFSM verification |
| `--max-states <N>` | `16384` | Maximum automaton / state-space budget before reporting `Unchecked` |

### Static Proofs, Quint Export, HAR Trace RV & Live Differential (`ferrimock check [PATH]`)

```bash
# Static formal proofs against OpenAPI / MCP / GraphQL specs
ferrimock check ./mocks --openapi api.openapi.yaml --mcp-manifest ops.mcp.json --graphql schema.graphql

# Export declared machines & invariants as a Quint (.qnt) module (omit FILE for stdout)
ferrimock check mocks/orders.yaml --export-quint orders.qnt

# Offline HAR trace runtime verification (V060..V065, cross-origin JWT/cookie leak V062)
ferrimock check ./mocks --trace session.har --openapi api.openapi.yaml

# Live differential verification (--safe read-only default, or --mode sandbox + concurrency)
ferrimock check ./mocks --against http://127.0.0.1:8080 --safe
ferrimock check ./mocks --against http://127.0.0.1:8080 --mode sandbox --concurrency 8 --auth-a "Bearer A" --auth-b "Bearer B" --max-sequences 16
```

| Flag | Default | Description |
|---|---|---|
| `[PATH]` | configured dir / `./mocks` / `.` | Mock file or directory to verify |
| `--openapi <FILE>` | — | Attach OpenAPI 3.0/3.1 spec (repeatable) |
| `--mcp-manifest <FILE>` | — | Attach MCP manifest JSON/YAML (repeatable) |
| `--graphql <FILE>` | — | Attach GraphQL SDL schema (repeatable) |
| `--trace <HAR_FILE>` | — | Run offline HAR 1.2/1.3 runtime verification (`V060`–`V065`). Conflicts with `--against` |
| `--against <URL>` | — | Run live differential verification against base URL. Conflicts with `--trace` |
| `--safe` | `true` (default) | Read-only safe mode for `--against`. Conflicts with `--mode` |
| `--mode <safe\|sandbox>` | `safe` | `safe` (read-only) or `sandbox` (stateful CRUD + LIFO cleanup) |
| `--concurrency <N>` | — | Enable active concurrent WGL linearizability checks in `--against` mode |
| `--shrink` / `--no-shrink` | shrink enabled | Enable or disable `ddmin` counterexample shrinking in `--against` mode |
| `--auth-a <HEADER_VALUE>` | — | Primary `Authorization` header value for `--against` |
| `--auth-b <HEADER_VALUE>` | — | Secondary `Authorization` header value for cross-tenant BOLA checks |
| `--max-sequences <N>` | `16` | Maximum stateful fuzz sequences in `sandbox` mode |
| `--timeout-ms <MS>` | `5000` | Per-request timeout in ms for `--against` |
| `--export-quint [FILE]` | — | Export declared state machines & invariants as Quint (`.qnt`); writes to stdout when `FILE` is omitted |

### `ferrimock check mcp [URL | --stdio <COMMAND>]`

Audit a live Streamable HTTP or `stdio` MCP server against MCP `2025-11-25` (`MCP-01..09`):

```bash
ferrimock check mcp http://127.0.0.1:3006/mcp --manifest ops.mcp.json --strict
ferrimock check mcp --stdio "ferrimock mcp serve --stdio -f mocks/ops.yaml"
```

| Flag | Default | Description |
|---|---|---|
| `[URL]` | — | Streamable HTTP MCP endpoint URL (mutually exclusive with `--stdio`) |
| `--stdio <COMMAND>` | — | Stdio MCP command line to spawn and audit (mutually exclusive with `URL`) |
| `--manifest <FILE>` | — | Expected MCP manifest JSON/YAML for differential contract checks (`MCP-09`) |
| `--safe` / `--allow-destructive` | `--safe` | Skip tools annotated `destructiveHint: true` (default) or explicitly allow invoking them |
| `--strict` | `false` | Promote optional/advisory MCP conformance checks to errors |
| `-H, --header <K:V>` | — | Extra HTTP request header (repeatable) |
| `--timeout-ms <MS>` | `5000` | Per-request / per-probe timeout in milliseconds |

### `ferrimock check ai <URL>`

Verify a live LLM streaming SSE endpoint against exact provider wire-grammar DFAs (`AI-01..04`):

```bash
ferrimock check ai http://127.0.0.1:3006/v1/chat/completions --protocol openai_chat
ferrimock check ai https://api.anthropic.com/v1/messages --protocol anthropic -H "x-api-key: $KEY" --body @req.json --tool-schema tools.json
```

| Flag | Default | Description |
|---|---|---|
| `<URL>` | required | Target streaming LLM HTTP endpoint URL |
| `--protocol <PROTOCOL>` | required | `openai_chat` (alias `openai-chat`), `openai_responses` (alias `openai-responses`), `anthropic`, or `gemini` |
| `-H, --header <K:V>` | — | Extra HTTP request header (repeatable) |
| `--body <JSON_OR_@FILE>` | minimal streaming request | Custom JSON request body string or `@path` file |
| `--tool-schema <FILE>` | — | JSON file mapping tool names to JSON Schema objects for tool-call validation |
| `--timeout-ms <MS>` | `30000` | Request timeout in milliseconds |

---

## `ferrimock mcp`

First-class Model Context Protocol (`2025-11-25`) server tooling:

```bash
# Introspect live Streamable HTTP MCP server into .mcp.json or .mcp.yaml
ferrimock mcp introspect http://localhost:8080/mcp -o ops.mcp.json --bearer "$TOKEN" --format json

# Serve MCP mocks over newline-delimited JSON stdio (zero stdout logs) or Streamable HTTP
ferrimock mcp serve --stdio -f mocks/ops-mcp.yaml --url /mcp
ferrimock mcp serve -m ./mocks --port 3006 --watch --cors

# List MCP endpoints, tools, resources, templates, and prompts
ferrimock mcp list -m ./mocks --json
```

- **`introspect` (alias `inspect`):** `<URL>`, `-o/--output <FILE>`, `--format <json|yaml>` (default `json`), `--bearer <TOKEN>`, `-H/--header <K:V>`, `--protocol-version <VER>`, `--timeout <SECS>` (default `30`).
- **`serve` (alias `sv`):** `--stdio`, `-m/--mocks <DIR>`, `-f/--mock-file <FILE>`, `--url <PATH>` (default `/mcp`), `--host <HOST>`, `-p/--port <PORT>` (default `3006`), `-w/--watch`, `--cors`.
- **`list` (alias `ls`):** `-m/--mocks <DIR>`, `-f/--mock-file <FILE>`, `--url <PATH>`, `-j/--json`.

---

## `ferrimock proxy` (alias: `px`)

Streaming reverse proxy and forward `HTTP_PROXY`/`HTTPS_PROXY` selective HTTPS `CONNECT` MITM proxy with VCR cassette modes and zero-buffering SSE/WebSocket passthrough and SSE recording:

```bash
# Reverse proxy (longest prefix wins; mocks answered locally first)
ferrimock proxy -r /api=http://localhost:8080 -r /=http://localhost:5173 --mocks ./mocks --watch

# Forward selective MITM proxy + VCR cassette recording/replay
ferrimock proxy --forward --mitm selective --ca-dir ~/.ferrimock-ca --vcr record-new --cassette ./cassettes/api.yaml
ferrimock proxy --forward --mitm all --vcr replay-strict --cassette ./cassettes/api.yaml
ferrimock proxy --ca-dir ~/.ferrimock-ca --ca-cert > ca.pem
```

| Flag | Default | Description |
|---|---|---|
| `[UPSTREAM]` / `-r, --route <PREFIX=UPSTREAM>` | — | Catch-all upstream or repeatable prefix routes (longest prefix wins) |
| `-p, --port <PORT>` / `--host <HOST>` | `3010` / `127.0.0.1` | Listen address |
| `-m, --mocks <DIR>` / `-f, --mock-file <FILE>` / `-w, --watch` | — | Load and hot-reload mocks (`--no-mocks` forwards everything) |
| `--strip-prefix` / `--preserve-host` | `false` | Strip matched route prefix or preserve browser `Host` header |
| `--tls` / `--tls-cert <FILE>` / `--tls-key <FILE>` / `--tls-name <NAME>` | — | Terminate TLS with self-signed or PEM certs |
| `--forward` | `false` | Run as forward HTTP/HTTPS (`CONNECT`) proxy |
| `--mitm <selective\|all\|off>` | `selective` | Selective MITM only decrypts mocked hosts |
| `--ca-dir <DIR>` / `--ca-cert` / `--bypass-host <HOST>` | — | Persistent MITM Root CA directory, print Root CA PEM and exit, or blind-tunnel specific hosts |
| `--vcr <passthrough\|replay-strict\|record-new\|record-all>` / `--cassette <PATH>` | `passthrough` | VCR cassette replay and recording modes (supports SSE stream recording) |
| `--record <DIR>` / `--record-format <FORMAT>` | — / `json` | Record forwarded traffic to directory |
| `--insecure` / `--no-http2` / `--timeout <SECS>` / `-v, --verbose` | `false` / `false` / `60` / `false` | Upstream TLS, HTTP/1.1, header timeout (`0` disables), and per-request logging |

---

## `ferrimock world` (alias: `w`)

Inspect, lint, and calibrate spec-derived Entity Worlds:

```bash
ferrimock world explain -d ./mocks --verbose
ferrimock world doctor -d ./mocks --lenient --accept <CHECK>
ferrimock world fit recording.har -d ./mocks -o mocks/world.yaml
```

- **`explain`:** `-d/--dir <DIR>`, `-v/--verbose` (show every entity's scalar fields in addition to relations).
- **`doctor`:** `-d/--dir <DIR>`, `--lenient` (exit 0 on tells; defects still fail), `--accept <CHECK>` (repeatable).
- **`fit`:** `<RECORDINGS>...` (session files or HARs), `-d/--dir <DIR>`, `-o/--out <FILE>`.

---

## `ferrimock diff`

Semantic breaking-change diff between two HAR recordings, mock collection files, or mocks directories:

```bash
ferrimock diff baseline.har candidate.har \
  --ignore-volatile \
  --ignore-header x-request-id \
  --latency-threshold 50.0 \
  --fail-on-breaking \
  --json
```

| Flag | Default | Description |
|---|---|---|
| `<LEFT>` `<RIGHT>` | required | Baseline and candidate HAR file, mock collection file, or directory |
| `--json` | `false` | Output machine-readable JSON diff report |
| `--fail-on-breaking` | `false` | Exit non-zero if breaking changes are detected |
| `--ignore-volatile` | `false` | Ignore volatile churn (UUIDs, timestamps, JWTs, request IDs, numeric IDs) |
| `--ignore-header <HEADER>` | — | Additional response header to ignore (repeatable) |
| `--latency-threshold <PCT>` | `50.0` | Latency regression percentage threshold |

---

## `ferrimock fake` (alias: `f`)

Generate deterministic fake values, procedural images (**21 kinds**), multi-page PDFs (**20 presets**), preview templates, or run an HTTP fake-data server:

```bash
ferrimock fake data email -n 10 -f json
ferrimock fake image screenshot --dark -W 1440 -H 900 -o app.png
ferrimock fake pdf --preset invoice --pages 2 --table 6x4 --chart bar:8 --watermark DRAFT -o invoice.pdf
ferrimock fake list --category pdf --verbose
ferrimock fake preview '{"name":"{{ fake_name() }}"}' -n 3
ferrimock fake serve --port 3005 --cors
```

- **`data` (alias `d`):** `<TYPE>`, `-n/--count`, `--min`, `--max`, `-w/--words`, `-l/--length`, `-f/--format <text|json|csv>`, `-c/--copy`, `--list [CATEGORY]`.
- **`image` (alias `img`):** `[TYPE]` (default `placeholder`; 21 kinds: `placeholder`, `avatar`, `gradient`, `mesh`, `checkerboard`, `noise`, `stripes`, `text`, `solid`, `plasma`, `photo`, `scan`, `chart`, `qr`, `barcode`, `identicon`, `screenshot`, `heatmap`, `waveform`, `map`, `blueprint`), `-W/--width`, `-H/--height`, `-s/--size`, `-b/--bg-color`, `-t/--text-color`, `--text`, `-i/--initials`, `--start`, `--end`, `-d/--direction`, `-F/--image-format <png|jpeg>`, `-q/--quality`, `--colored`, `--octaves`, `--cells`, `--rows`, `--kind <bar|line|area>`, `--points`, `--id-seed`, `--dark`, `-n/--count`, `-o/--output`, `--base64`, `--data-uri`, `--open`.
- **`pdf` (alias `doc`):** `--preset` (20 presets: `plain`, `invoice`, `contract`, `report`, `letter`, `resume`, `payslip`, `statement`, `receipt`, `purchase-order`, `form`, `memo`, `newsletter`, `manual`, `certificate`, `timesheet`, `packing-slip`, `lab-report`, `nda`, `slides`), `-p/--pages`, `-t/--text`, `--title`, `--repeat`, `--paragraphs`, `--table <ROWSxCOLS>`, `--image <WxH>`, `--chart <KIND:POINTS>`, `--list <ITEMS>`, `--kv <PAIRS>`, `--callouts`, `--columns <COLSxPARAS>`, `--page-size <a4|a3|a5|letter|legal|tabloid>`, `--orientation <portrait|landscape>`, `--font <helvetica|times|courier>`, `--accent <HEX>`, `--margin <PT>`, `--watermark`, `--header`, `--footer`, `--no-page-numbers`, `--author`, `--subject`, `--keywords`, `-n/--count`, `-o/--output`, `--base64`, `--data-uri`, `--open`.
- **`list` (alias `ls`):** `-c/--category`, `-s/--search`, `-v/--verbose`, `-f/--format <text|json>`.
- **`preview` (alias `tpl`):** `[TEMPLATE]`, `-f/--file`, `-c/--context <JSON>`, `-n/--count`, `-F/--format <text|json>`.
- **`serve` (alias `s`):** `-p/--port` (default `3005`), `--host` (default `127.0.0.1`), `--cors`, `-o/--open`, `-v/--verbose`.

---

## Utilities

- `ferrimock completions <bash|zsh|fish|elvish|powershell>` (alias: `comp`) — Emit shell completion scripts
- `ferrimock manpage` — Render man page to stdout
- `ferrimock self-update [--check]` (alias: `up`) — Check for updates or self-update the binary
