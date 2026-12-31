# Ferrimock

**Sub-microsecond declarative mocking & pure-Rust formal verification for HTTP, GraphQL, MCP (`2026-07-28`), and AI/LLM streaming.**

`ferrimock` pairs a wait-free Rust matching engine (`27.6 ns` miss, `101.9 ns` Tier 1 hit) with a drop-in MSW API for Node, Bun and the browser (**4–6× faster than MSW 2** in Bun, 3–5× in Node, and about 20× faster than MSW 3 in Node), native `.har` / `.har.gz` / Playwright `.har.zip` replay, declarative consolidation profiles, a spec-driven relational Entity `World`, timed state machines, deterministic `SplitMix64` chaos injection, unified fake data/image/PDF generators, and **`ferrimock check`** — a 100% pure-Rust formal verification suite with zero C++/Z3 dependencies.

- **Documentation:** **[https://ferri-land.github.io/ferrimock/](https://ferri-land.github.io/ferrimock/)**
  - [Quick Start](https://ferri-land.github.io/ferrimock/guide/quickstart) · [Writing Mocks](https://ferri-land.github.io/ferrimock/guide/writing-mocks) · [The Mock File](https://ferri-land.github.io/ferrimock/guide/yaml-grammar) · [Formal Verification](https://ferri-land.github.io/ferrimock/verify/overview) · [Node/Bun SDK](https://ferri-land.github.io/ferrimock/sdk/node) · [Playwright Adapter](https://ferri-land.github.io/ferrimock/sdk/playwright) · [Rust SDK](https://ferri-land.github.io/ferrimock/sdk/rust) · [CLI Reference](https://ferri-land.github.io/ferrimock/cli/reference) · [Benchmarks](https://ferri-land.github.io/ferrimock/comparison/benchmarks)

---

## Highlights

- **One format (`match`, `response`, `serve`) in YAML and JavaScript, across 4 protocols** — Mock HTTP/SSE/WebSockets, GraphQL (AST-parsed + GET/batching/APQ/subscriptions), first-class **MCP `2026-07-28` and earlier** (Streamable HTTP & `stdio`), and **AI/LLM streaming** (OpenAI Chat, OpenAI Responses, Anthropic Messages, Google Gemini).
- **Learn an API from its traffic** — `ferrimock learn https://api.example.com -o mocks` writes the TypeScript that you would have written: records, routes and state machines that remember what a client creates, changes and deletes. Checked by replaying the recording, and a second run keeps your changes. [Guide](https://ferri-land.github.io/ferrimock/concepts/learn).
- **HAR Archive Replay & Declarative Consolidation Profiles** — Load plain `.har`, gzipped `.har.gz`, and Playwright `.har.zip` archives directly into Rust, Node/Bun, or Playwright (`preserveLatency: false`, `urlMatching: "hostScoped"`). Consolidate large recordings in linear `O(N)` time using YAML/JSON declarative profiles (`literal_segments`, `placeholder_rules`, `field_type_overrides`, `redact_fields`).
- **Spec-Driven Live `World`** — Point `world.schemas` at OpenAPI 3.0/3.1, GraphQL SDL, or MCP manifests and serve a shared, seeded relational backend (`serve: rest | graphql | mcp`) with optional `ETag` conditionals, soft delete (`410`), RFC 9457 Problem JSON, `Idempotency-Key`, replica lag, and strict OpenAPI contract validation.
- **In the browser too** — `setupWorker` from `ferrimock/browser` runs the same engine as WebAssembly: handlers, YAML mocks, and whole OpenAPI or GraphQL backends inside the page, 2 to 3 times faster per request than MSW 2. [Guide](https://ferri-land.github.io/ferrimock/guide/browser).
- **Records in a few words** — `world.define({ types: { Order: { id: "integer", status: ["open", "paid"], customer: "Customer" } } })`, or with Zod, ArkType or Valibot, makes linked, repeatable, typed records. `serve(Order, { at: "/orders" })` gives them routes that look like those of your API. [Guide](https://ferri-land.github.io/ferrimock/concepts/records).
- **Uploads** — `serve: uploads` takes files as S3 (presigned URLs, multipart, forms), tus, the IETF draft and Google Cloud Storage do, and breaks them off on request. [Guide](https://ferri-land.github.io/ferrimock/concepts/files#a-place-for-uploads).
- **Timed State Machines & Deterministic Chaos** — `machines` with guards, timers and answers by state, shared by mock files and `machine.*` in JavaScript; `times` for a number of answers; and seeded `SplitMix64` `chaos:` (`fixed`/`uniform`/`normal`/`log_normal` latency + 7 fault kinds).
- **Fake data and files** — 150+ generators, 38 kinds of images, 31 kinds of PDF, and `ferrimock fake file invoice.docx` for 43 formats: Word, Excel, slides, e-books, e-mail, calendars, sound, film and archives. Made of your data if you give it some, and the same again with the same seed. [Guide](https://ferri-land.github.io/ferrimock/concepts/files).
- **Formal verification (`ferrimock check`)**: proves that every mock can be reached and that your workflows keep their rules, checks responses and spec changes against OpenAPI, GraphQL and MCP documents, and tests recordings and live servers. `check conform` runs a complete test suite against your real API, `check learn` works out its state machine. [What each part can and cannot show](https://ferri-land.github.io/ferrimock/verify/overview).
- **Lean & Embeddable** — `ferrimock` (`--no-default-features --features engine`) compiles about 100 crates; `ferrimock-verify` is 100% pure Rust with `unsafe_code = "deny"`. Powers `@ferrimock/playwright`, [`ferridriver`](https://ferri-land.github.io/ferridriver/) (`MockRouter`, `CanaryOverlay`, `ferridriver-gate`), and [`ferricheck`](https://ferricheck.com/docs) (airgapped `EgressMockLayer`, mock-pack upload gate, native MCP/LLM verification).

---

## Performance

### Rust Core (`try_match_sync`, Criterion)

| Scenario | Latency | Throughput |
|---|---:|---:|
| Miss | **27.6 ns** | **36.3M/s** |
| Tier 1 literal template | **101.9 ns** | **9.8M/s** |
| Exact inline static mock | **106.6 ns** | **9.4M/s** |
| Host-scoped exact mock | **114.1 ns** | **8.8M/s** |
| Radix `:id` route | **153.9 ns** | **6.5M/s** |
| Conditional header + query | **261.1 ns** | **3.8M/s** |
| Tier 2 Fast Template | **329.1 ns** | **3.0M/s** |
| Tier 3 Tera template | **669.9 ns** | **1.5M/s** |

### Bun Head-to-Head vs MSW (Isolated Processes)

| Scenario | Ferrimock | MSW 2.15 | Speedup |
|---|---:|---:|---:|
| Static JSON | **3.0 µs** | 18.4 µs | **6.2x faster** |
| Handler with path parameters | **3.9 µs** | 17.0 µs | **4.4x faster** |
| Handler with fake data | **4.0 µs** | 26.2 µs | **6.5x faster** |

Apple M5 Max, December 2026. On Node the same runs are 3.3x to 4.9x faster, and about 20x faster than MSW 3, which goes through Node's own networking code ([details](https://ferri-land.github.io/ferrimock/comparison/benchmarks)).

### Linear `O(N)` HAR Consolidator

`500` entries in **1.59 ms** · `2,000` entries in **4.08 ms** · `5,000` entries in **10.76 ms** (**465k entries/s**).

---

## Quick Start

### CLI

```bash
npm install -g @ferrimock/cli              # Prebuilt native binary
# or: cargo install ferrimock-cli --locked

# Serve YAML/JSON/HAR/TS mocks with hot reload & deterministic fake data
ferrimock serve ./mocks --port 3006 --watch --seed 42

# Learn an API from its traffic, and serve it with a memory
ferrimock learn https://api.example.com -o ./mocks
ferrimock learn session.har -o ./mocks

# Consolidate HAR archives with a declarative YAML/JSON profile
ferrimock consolidate session.har.zip -o mocks/api.yaml --profile profile.yaml

# Formally verify mocks, specs, state machines, HAR traces, or live APIs
ferrimock check ./mocks --openapi api.openapi.yaml
ferrimock check ./mocks --format sarif -o report.sarif --repro repro.test.ts
ferrimock check conform http://127.0.0.1:8080 mocks/orders.yaml
ferrimock check mcp http://127.0.0.1:3006/mcp --pedantic
ferrimock check ai http://127.0.0.1:3006/v1/chat/completions --protocol openai_chat

# Serve MCP over stdio or introspect a live MCP server
ferrimock serve mocks/ops.yaml --stdio
ferrimock mcp introspect http://127.0.0.1:8080/mcp -o ops.mcp.json

# Streaming reverse & forward selective MITM proxy + VCR cassettes
ferrimock proxy --forward --mitm selective --vcr record-new --cassette ./cassettes/api.yaml
```

### Node.js / Bun (MSW Drop-In + MCP + AI + Formal Checks)

```bash
bun add -d ferrimock
```

```ts
import { setupServer } from "ferrimock/node";
import { http, graphql, mcp, ai, HttpResponse, McpResponse, AiResponse, fake } from "ferrimock";

const server = setupServer(
  http.get("https://api.example.com/users/:id", ({ params }) =>
    HttpResponse.json({ id: params.id, name: fake.name() })
  ),
  graphql.query("GetUser", ({ variables }) =>
    HttpResponse.json({ data: { user: { id: variables.id } } })
  ),
  mcp.tool("deploy_service", ({ arguments: args }) =>
    McpResponse.json({ deployed: true, service: args.service })
  ),
  ai.anthropic.messages({ prompt: "summary" }, () =>
    AiResponse.text("All systems operational.")
  )
);

server.listen({ onUnhandledRequest: "error" });

// Runtime call count verification (`number` or `{ exactly, atLeast, atMost, never }`)
server.verify("handler:GET:0", { atLeast: 1 });

// Pure-Rust formal verification of the active mock suite
const report = server.check({ openapi: ["./api.openapi.yaml"], includeText: true });
if (!report.ok) throw new Error(report.text);

server.close();
```

### Browser (`setupWorker`)

```bash
ferrimock init public   # writes ferrimockServiceWorker.js
```

```ts
import { http, HttpResponse, setupWorker } from "ferrimock/browser";

const worker = setupWorker(http.get("/api/user", () => HttpResponse.json({ name: "Ada" })));
await worker.start();
await worker.loadMockFile("/mocks/api.yaml");
```

### Playwright (`@ferrimock/playwright`)

Zero-proxy browser mocking with URL pre-filtering (skipping static assets before `request.allHeaders()`) and dynamic per-test `.har.zip` replay:

```ts
import { test as base, expect } from "@playwright/test";
import { createFixtures } from "@ferrimock/playwright";

export const test = base.extend(
  createFixtures({
    mocksDir: "./mocks",
    mockFiles: (testInfo) => [`./recordings/${testInfo.titlePath.join("-")}.har.zip`],
    harOptions: { preserveLatency: false, urlMatching: "hostScoped" },
    url: "/api/**",
    onUnhandledRequest: "error",
  })
);

test("renders mocked dashboard", async ({ page, mocks }) => {
  await page.goto("http://localhost:3000");
  mocks.verify("get-user", 1);
  expect(mocks.check().ok).toBe(true);
});
```

### Declarative YAML (`match`, `response`, `serve`, `world`, `machines`, `invariants`)

```yaml
world:
  schemas:
    - orders.openapi.yaml
    - orders.graphql
  seed: 42
  states:
    Order.status: order_lifecycle

machines:
  order_lifecycle:
    states:
      - name: draft
        empty: [shipped_at]
        on:
          pay: { target: paid, guard: positive_amount }
      - name: paid
        on:
          ship: shipped
        after:
          "30s": expired
      - name: shipped
      - name: expired
    guards:
      positive_amount: "body_json.amount > 0"

invariants:
  - id: pay-before-ship
    machine: order_lifecycle
    precedes: { before: pay, target: ship }
  - id: terminals
    machine: order_lifecycle
    terminal: [shipped, expired]

mocks:
  - id: orders-rest
    serve: rest
    at: https://api.example.com/v1
    behaviour:
      conditional: true
      idempotency: true
      validate: strict

  - id: ops-mcp
    serve: mcp
    at: /mcp

  - id: claude-mock
    match:
      method: POST
      url: /v1/messages
      ai:
        protocol: anthropic
        prompt: "status"
    response:
      ai:
        content: "Order pipeline healthy."
        cadence: { ttft: "20ms", tokens_per_sec: 120, seed: 42 }
```

### Rust Library

```toml
[dependencies]
ferrimock = { version = "0.15", default-features = false, features = ["engine", "mcp", "graphql"] }
ferrimock-verify = "0.15" # Pure Rust, unsafe_code = "deny", zero C++/Z3
```

---

## Workspace Crates & Packages

| Artifact | Purpose |
|---|---|
| `crates/ferrimock` | Core wait-free mock engine, `.har`/`.har.gz`/`.har.zip` loader, declarative consolidation profiles, 3-tier templates, 150+ `fake` generators + images, PDFs and files, GraphQL, MCP `2026-07-28` and earlier, AI/LLM drivers, Entity `World`, `machines`, `chaos`, streaming proxy & VCR |
| `crates/ferrimock-verify` | Pure-Rust formal verification: minterm SFA/DFA lattice proofs, Attouche schema witnesses, World algebra, timed EFSM model checker + Quint export, HAR trace RV, live differential + Segura metamorphic + WGL linearizability, MCP & AI SSE DFA oracles |
| `crates/ferrimock-cli` | Standalone CLI (`ferrimock serve`, `check`, `mcp`, `proxy`, `world`, `diff`, `fake`) |
| `crates/ferrimock-ops` | The operations of the CLI as a library for other command lines: results as data, no clap, features to switch off |
| `crates/ferrimock-wasm` | The engine as WebAssembly, for `ferrimock/browser` |
| `packages/core` (`ferrimock`) | MSW-compatible SDK for Node.js, Bun and browsers (`setupServer`, `setupWorker`, `http`, `graphql`, `mcp`, `ai`, `ws`, `sse`, `loadMocksDir`, `services.*`) |
| `packages/playwright` (`@ferrimock/playwright`) | Playwright `routePage`, `routeContext`, `routeWebSocketPage`, `routeWebSocketContext`, `createFixtures` / `ferrimockFixtures` |

## Ecosystem

- **[ferridriver](https://ferri-land.github.io/ferridriver/)** ([GitHub](https://github.com/ferri-land/ferridriver)) — Rust browser automation embedding `ferrimock` (`MockRouter`, `page.route_mock`, `CanaryOverlay`, `ferridriver-script`, `ferridriver-mcp`) and `ferrimock-verify` (`ferridriver-gate`).
- **[ferricheck](https://ferricheck.com/docs)** ([Website](https://ferricheck.com) · [GitHub](https://github.com/ferri-land/ferricheck)) — Sandboxed AI agent execution & evaluation embedding `ferrimock` (airgapped `EgressMockLayer`) and `ferrimock-verify` (mock-pack upload gate, native MCP/LLM protocol oracles).

## License

MIT OR Apache-2.0
