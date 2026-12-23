# Node.js & Bun SDK (`ferrimock`)

The `ferrimock` npm package pairs a drop-in MSW-compatible interception layer (`fetch`, `XMLHttpRequest`, `http.ClientRequest`, `WebSocket`, `EventSource`) with native Rust bindings (`@ferrimock/node`) for wait-free routing, 3-tier templating, `fake.*`, `world.*`, HAR archive loading, declarative consolidation profiles, procedural media generation, and `ferrimock-verify`.

## `setupServer` (`ferrimock/node`)

```ts
import { setupServer } from "ferrimock/node";
import {
  http,
  graphql,
  mcp,
  ai,
  ws,
  sse,
  HttpResponse,
  McpResponse,
  AiResponse,
  delay,
  passthrough,
  bypass,
  fake,
  world,
} from "ferrimock";

const server = setupServer(
  http.get("https://api.example.com/users/:id", async ({ params }) => {
    await delay(10);
    return HttpResponse.json({ id: params.id, name: fake.name() });
  }),
  http.get("https://api.example.com/live/*", () => passthrough()),
  graphql.query("GetUser", ({ variables }) =>
    HttpResponse.json({ data: { user: { id: variables.id } } })
  ),
  mcp.tool("lookup_order", ({ arguments: args }) =>
    McpResponse.json({ orderId: args.id, status: "paid" })
  ),
  ai.openai.chat({ prompt: "hello" }, () =>
    AiResponse.text("Hello from ferrimock!")
  )
);

server.listen({ onUnhandledRequest: "error" });
```

### Handler Factories & Response Builders

- **HTTP (`http` + `HttpResponse`):** `http.{get, post, put, delete, patch, head, options, all}` + `HttpResponse.{json, text, html, xml, arrayBuffer, redirect, error}` (plus `delay`, `passthrough`, `bypass`).
- **GraphQL (`graphql`):** `graphql.{query, mutation, operation}` with a name, a RegExp or a typed document, and `graphql.link(url)` for endpoint-scoped resolvers and [subscriptions](/protocols/graphql#programmatic-graphql-handlers-jsts--rust).
- **MCP (`mcp` + `McpResponse`):** `mcp.{tool, resource, prompt, method}` and `mcp.link(url)` + `McpResponse.{text, json, content, error, rpcError, resourceText, resourceBlob, prompt, rawResult, stream}`.
- **AI / LLM (`ai` + `AiResponse`):** `ai.openai.{chat, responses}`, `ai.anthropic.messages`, `ai.gemini.generate` + `AiResponse.{text, toolCall, toolCalls, thinking, error, stream}`.
- **Streaming (`ws`, `sse`):** MSW-compatible `ws.link(url)` and `sse(path, resolver)`.

- **Records (`world`):** `world.define(types)` gives typed, seeded and linked collections from Zod, ArkType or Valibot schemas. See [Records](/concepts/records).

Every factory also has an entry of its own, as in MSW 3: `ferrimock/http`, `ferrimock/graphql`, `ferrimock/ws`, `ferrimock/sse`, `ferrimock/utils/delay`. In a page, use [`setupWorker`](/guide/browser).

### Server Lifecycle & Runtime Controls

| Method | Description |
|---|---|
| `server.listen({ onUnhandledRequest })`, or `onUnhandledFrame` | Patches `fetch`, `XMLHttpRequest`, `WebSocket` and, on Node, `http.ClientRequest` (`"warn"` default, `"bypass"`, `"error"`, or callback) |
| `server.close()` | Restores native network primitives |
| `server.use(...handlers)` | Prepend runtime override handlers (priority 200 vs initial 100) |
| `server.addMock(config)` | Add one mock, written as in a mock file. `serve:` works too |
| `server.loadMocks(dir, harOptions?)` | Load YAML, JSON, and HAR archives (`.har`, `.har.gz`, `.har.zip`) from a directory |
| `server.loadMockFile(file, harOptions?)` | Load a single YAML, JSON, `.har`, `.har.gz`, or `.har.zip` file |
| `server.resetHandlers(...next)` | Drop runtime overrides (or replace entire handler set when args are given) |
| `server.restoreHandlers()` | Re-enable consumed `{ once: true }` / `{ times: N }` handler budgets |
| `server.listHandlers()` | List all active handlers with MSW `info.header` and `isUsed` state |
| `server.boundary(cb)` | Run `cb` inside an isolated scoped handler boundary |
| `server.events.on(...)` | MSW lifecycle events (`request:start`, `request:match`, `request:unhandled`, `request:end`, `response:mocked`, `response:bypass`, `websocket:connection`, `unhandledException`) |

## Observability, Call Assertions & Formal Verification

`ferrimock` separates **runtime call assertions** (`server.verify`) from **static formal verification** (`server.check`):

| Method | Kind | What it checks |
|---|---|---|
| `server.verify(id, expected)` | Runtime assertion | Asserts how many requests a mock actually served during the test (`exact`, `atLeast`, `atMost`, `never`). |
| `server.check(options?)` | Formal verification | Analyses the active mocks, specs and state machines: mocks that can never answer, responses that break the spec, workflows that break their rules. |

### Observability & Call Assertions (`server.verify`, `explain`, `calls`, `coverage`, `unmatched`, `suggestions`)

```ts
// Call-count assertions: exact number or VerifyExpectation object
server.verify("get-user", 1);                      // exact count
server.verify("get-user", { exactly: 2 });
server.verify("get-user", { atLeast: 1 });
server.verify("get-user", { atMost: 3 });
server.verify("deleted-route", { never: true });

// Match counters & coverage
server.matchCount("get-user");                     // number
server.matchCounts();                              // Array<{ mockId, count }>
server.resetMatchCounts();
server.coverage();                                 // { served, unused, totalMatches, unreachedStates, untakenEdges }

// Detailed per-call inspection
server.enableCallTracking("get-user", 50);
server.calls("get-user");                          // Array<{ timestamp, method, path, query?, headers, bodyHash? }>
server.clearCalls("get-user");

// Near-miss diagnostics & widening suggestions
const trace = server.explain({ method: "GET", url: "https://api.example.com/users/42" });
server.setTrackUnmatched(true);
server.unmatched();                                // { requests, total, dropped }
server.suggestions();                              // parameterizeUrl / relaxQuery / dropRecordedQuery
```

### In-Test Formal Verification (`server.check`)

Call `server.check(options?)` in unit or integration tests to verify your active mock suite against specs and routing invariants before a single flaky test runs:

```ts
const report = server.check({
  openapi: ["./api.openapi.yaml"],
  mcpManifest: ["./ops.mcp.json"],
  graphql: ["./schema.graphql"],
  rules: ["routing", "contract", "world", "machine", "invariant", "mcp"],
  accept: ["dead-mock", "priority-tie"], // accepts aliases & rule codes (e.g. "V002")
  lenient: false,
  exportRepro: "vitest",
  includeSarif: true,
  includeJunit: true,
  includeText: true,
  exportQuint: true,
});

expect(report.ok).toBe(true);
```

Supported `CheckOptions` fields:

| Option | Type | Description |
|---|---|---|
| `rules` | `CheckCategory[]` | Filter categories (`"routing"`, `"contract"`, `"world"`, `"machine"`, `"invariant"`, `"mcp"`, `"ai"`, `"trace"`, `"differential"`, `"linearizability"`, `"conformance"`, `"all"`). |
| `accept` | `string[]` | Suppress known rule names, diagnostic codes, or friendly aliases (`"dead-mock"` → `shadowed-mock`/`V002`, `"unsat-matcher"` → `unsatisfiable-matcher`/`V001`, `"priority-tie"` → `equal-priority-ambiguity`/`V004`). |
| `lenient` | `boolean` | When `true`, warnings do not cause `report.ok` to become `false`. |
| `denyUnchecked` | `boolean` | When `true`, anything that could not be decided makes `report.ok` `false`. |
| `openapi` / `mcpManifest` / `graphql` | `string[]` | Inline spec strings or file paths for contract & completeness checks. |
| `maxDepth` / `maxStates` | `number` | Exploration bounds for EFSM and automaton checks (defaults `12` / `16384`). |
| `exportRepro` / `baseUrl` | `"curl" \| "vitest" \| "rust" \| "har"` / `string` | Populate `report.repro` with runnable counterexample code. |
| `includeText` / `includeSarif` / `includeJunit` | `boolean` | Populate `report.text`, `report.sarif` (SARIF 2.1.0), or `report.junit` (JUnit XML). |
| `exportQuint` | `boolean` | Populate `report.quint` with a generated Quint (`.qnt`) module for declared machines. |

## Loading HAR Archives (`.har`, `.har.gz`, Playwright `.har.zip`)

`server.loadMockFile(path, harOptions?)`, `server.loadMocks(dir, harOptions?)`, and `loadMocksDir(target, dir, harOptions?)`, which also imports `.ts`/`.js` handler files and whose target is a `FerrimockInterceptor` or `FerrimockServer`, natively read plain `.har`, gzipped `.har.gz`, and Playwright `.har.zip` archives:

```ts
import { FerrimockInterceptor, loadMocksDir } from "ferrimock";

await server.loadMockFile("./recordings/checkout.har.zip", {
  preserveLatency: false,        // instant deterministic replay in tests
  urlMatchingMode: "hostScoped", // preserve multi-origin hosts
  skipStaticAssets: true,        // ignore .js, .css, .png, fonts
  domainFilter: ["api.example.com"],
});

// Load both declarative YAML/JSON/HAR files and .ts/.js handler files from one folder
const mocks = new FerrimockInterceptor();
await loadMocksDir(mocks, "./mocks", { preserveLatency: false });
mocks.apply(); // `mocks.dispose()` undoes it
```

### `HarLoadOptions` Reference

| Option | Alias(es) | Type | Default | Description |
|---|---|---|---|---|
| `preserveLatency` | — | `boolean` | `true` | Replay recorded HAR timing as mock `delay`. Set `false` for fast test suites. |
| `excludeStaticAssets` | `skipStaticAssets` | `boolean` | `true` | Skip static assets (`.js`, `.css`, images, fonts, media, archives). |
| `urlMatching` | `urlMatchingMode` | `"pathOnly" \| "hostScoped" \| "fullOrigin"` | — | Explicit multi-origin matching mode. Supersedes `normalizeUrls`. |
| `normalizeUrls` | — | `boolean` | `true` | Strip origin to relative path when `urlMatching` is omitted. |
| `domainFilter` | `allowedDomains` | `string[]` | — | Keep only entries matching these hostnames (exact host or subdomains). |
| `stripHeaders` | — | `boolean` | — | Shorthand toggle for `stripBrowserHeaders`, `stripSensitiveHeaders`, and `stripInfrastructureHeaders`. |
| `stripBrowserHeaders` | — | `boolean` | `true` | Remove browser-specific headers (`sec-ch-*`, `sec-fetch-*`, etc.). |
| `stripSensitiveHeaders` | — | `boolean` | `true` | Remove `Authorization`, `Cookie`, and `Set-Cookie`. |
| `stripInfrastructureHeaders` | — | `boolean` | `true` | Remove `date`, `server`, `x-envoy-*`, `alt-svc`, etc. |
| `extraInfrastructureHeaders` | — | `string[]` | — | Extra header names or trailing-`*` prefixes to strip. |
| `stripSensitiveQueryParams` | — | `boolean` | `true` | Strip `access_token`, `api_key`, `secret`, `password`, `session_id` from queries. |
| `excludePreflight` | — | `boolean` | `true` | Exclude `OPTIONS` CORS preflight entries. |
| `excludeRedirects` | — | `boolean` | `true` | Exclude `3xx` redirect responses. |
| `sequenceRepeatedRequests` | `sequenceDuplicates` | `boolean` | `true` | Chain repeated identical requests with differing responses via `once: true` in recorded order. |
| `bodyOutputDir` | — | `string` | — | Extract large/binary response bodies to separate files under this directory. |
| `bodySizeThreshold` | — | `number` | `102400` | Byte size threshold for body extraction (`100 KB`). |

### State Machines, World & Chaos Controls

```ts
// State machine inspection & control
server.machineState("order", "ord_1");
server.machineCan("order", "pay", "ord_1");
server.machineFire("order", "pay", "ord_1");
server.machineSet("order", "ord_1", "shipped");
server.machineCoverage();
server.resetMachines();
server.resetChaos();

// Reproducible fake seeding & World resets between tests
fake.setSeed(42);
fake.resetSeedStreams();
world.reset();
```

## Standalone `services` Namespace

Import `services` from `ferrimock` for offline/live formal verification, declarative-profile consolidation, unified fake data/image/PDF generation, validation, formatting, and HAR conversion.

### Formal Verification Services

```ts
import { services } from "ferrimock";

// 1. Offline static proofs & HAR trace RV
const checkReport = await services.check({
  dir: "./mocks",                 // or `file: "./mocks/orders.yaml"`
  openapi: ["./api.openapi.yaml"],
  trace: "./session.har",         // optional offline HAR trace RV (V060..V065)
  includeSarif: true,
  includeJunit: true,
});

// 2. Live MCP audit (Streamable HTTP or stdio)
const mcpReport = await services.checkMcp({
  url: "http://127.0.0.1:3006/mcp", // or `stdio: "ferrimock serve mocks/ops.yaml --stdio"`
  manifest: "./ops.mcp.json",
  safe: true,
  strict: true,
});

// 3. Live LLM streaming SSE DFA audit
const aiReport = await services.checkAi({
  url: "http://127.0.0.1:3006/v1/messages",
  protocol: "anthropic",          // "openai_chat" | "openai_responses" | "anthropic" | "gemini"
  headers: { "x-api-key": "test" },
  timeoutMs: 30_000,
});

// 4. Live differential refinement & concurrent linearizability
const diffReport = await services.checkAgainst({
  targetUrl: "http://127.0.0.1:8080",
  dir: "./mocks",
  openapi: ["./api.openapi.yaml"],
  mode: "safe",                   // or "sandbox" with concurrency: 8, authA, authB
  shrink: true,
});

// 5. Does a running API follow the `machines:` of a file?
const conformance = await services.checkConformance({
  targetUrl: "http://127.0.0.1:8080",
  file: "./mocks/orders.yaml",
});

// 6. Which state machine does it implement?
const learned = await services.learnMachine({
  targetUrl: "http://127.0.0.1:8080",
  machine: "order",
  openapi: ["./api.openapi.yaml"],
});
console.log(learned.yaml);
```

### Consolidation with `DeclarativeProfile` (`services.consolidate`)

```ts
import { services, type DeclarativeProfile } from "ferrimock";

const profile: DeclarativeProfile = {
  name: "orders-api",
  literalSegments: ["2.0", "v2"],
  placeholderRules: [
    { afterSegment: "orders", placeholderName: "order_id", idPattern: "^[0-9]{5,}$" },
  ],
  fieldTypeOverrides: {
    doc_ref: "uuid",
    "user.email": "email",
  },
  downloadHosts: ["dl.example.com"],
  paginationFields: ["next:continuation", "total:total_items"],
  redactFields: ["api_secret", "auth.token"],
  redactReplacement: "[REDACTED]",
};

const result = await services.consolidate({
  input: "./recordings/session.har",
  format: "yaml",       // "json" (default) | "yaml"
  minPattern: 3,
  enableTemplates: true,
  generalize: false,    // true to also parameterize lone recordings
  profile,              // object, JSON/YAML string, or use `profilePath: "./profile.yaml"`
});

// result: { content, mocksBefore, mocksAfter, inputSize, outputSize }
```

Full `DeclarativeProfile` interface:

```ts
export interface PlaceholderRule {
  afterSegment: string;
  placeholderName: string;
  idPattern?: string;
}

export interface DeclarativeProfile {
  name?: string;
  literalSegments?: string[];
  placeholderRules?: PlaceholderRule[];
  fieldTypeOverrides?: Record<string, string>;
  downloadHosts?: string[];
  paginationFields?: string[];
  redactFields?: string[];
  redactReplacement?: string;
}
```

### Unified Fake Data, Images (21 Kinds) & PDFs (20 Presets)

```ts
import { services } from "ferrimock";

// Scalar fake data & canonical generator catalogue
const emails = services.fakeData({ generator: "email", count: 5 });
const allGenerators = services.listGenerators();             // includes params, image & pdf entries
const pdfPresets = services.listGenerators("pdf");

// Procedural images — all 21 kinds, PNG or JPEG, single or batch (`count`)
const img = services.fakeImage({
  imageType: "screenshot", // placeholder | avatar | gradient | mesh | checkerboard | noise | stripes
                           // | text | solid | plasma | photo | scan | chart | qr | barcode
                           // | identicon | screenshot | heatmap | waveform | map | blueprint
  width: 1280,
  height: 720,
  dark: true,
  imageFormat: "png",      // "png" | "jpeg" | "jpg"
  quality: 85,
  count: 2,
});
// img: { base64, mimeType, items: Array<{ base64, mimeType }> }
const batchImages = services.fakeImages({ type: "chart", kind: "bar", points: 8, count: 3 });

// Procedural multi-page PDFs — all 20 presets + charts/tables/layout composition
const pdf = services.fakePdf({
  preset: "invoice",       // plain | invoice | contract | report | letter | resume | payslip
                           // | statement | receipt | purchase-order | form | memo | newsletter
                           // | manual | certificate | timesheet | packing-slip | lab-report
                           // | nda | slides
  pages: 2,
  title: "Q4 Statement",
  tables: ["6x4"],
  charts: ["bar:8", "line:12"],
  images: ["320x180"],
  lists: [4],
  keyValues: [3],
  callouts: 1,
  pageSize: "a4",          // a4 | letter | legal | a3 | a5 | tabloid
  orientation: "portrait",
  font: "helvetica",       // helvetica | times | courier
  accent: "#2563EB",
  watermark: "DRAFT",
  header: "Acme Corp",
  footer: "Confidential",
  count: 1,
});
// pdf: { base64, pages, overflowedPages, items: Array<{ base64, pages, overflowedPages }> }
const batchPdfs = services.fakePdfs({ preset: "report", repeat: true, pages: 3, count: 2 });
```

Additional offline services on `services`: `validate`, `validateContent`, `format`, `formatContent`, `convert`, `exportHar`, `create`, `list`, `show`, `testMatch`, `renderTemplate`, `serve`, and `stopAllServers`.

## Standalone Embedded HTTP Server (`FerrimockServer`)

When tests need a real localhost TCP URL (for child processes, external SDK clients, or webhook callbacks):

```ts
import { FerrimockServer, http, HttpResponse } from "ferrimock";

const server = new FerrimockServer();
server.useHandlers([
  http.get("/health", () => HttpResponse.json({ ok: true })),
]);
const url = await server.listen(0); // ephemeral port
// ... fetch(`${url}/health`)
await server.close();
```
