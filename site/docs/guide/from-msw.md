# Migrating from MSW & WireMock

`ferrimock` gives you a drop-in MSW API for Node/Bun tests **and** a declarative YAML + standalone server/proxy workflow comparable to WireMock — backed by one wait-free Rust engine with native formal verification.

## From MSW (Mock Service Worker)

### 1. Swap Imports

Replace `msw` and `msw/node` with `ferrimock` and `ferrimock/node`:

```diff
- import { setupServer } from 'msw/node'
- import { http, graphql, HttpResponse, delay, passthrough, bypass } from 'msw'
+ import { setupServer } from 'ferrimock/node'
+ import { http, graphql, HttpResponse, delay, passthrough, bypass } from 'ferrimock'
```

### 2. Side-by-Side MSW Conversion Table

| MSW API / Concept | Ferrimock Equivalent | Notes |
|---|---|---|
| `setupServer(...handlers)` from `msw/node` | `setupServer(...handlers)` from `ferrimock/node` | Patches `fetch`, `XMLHttpRequest`, and `http.ClientRequest` in-process |
| `http.get/post/put/delete/patch/head/options/all` | Identical (`http.*`) | Supports `:param`, `*`, `RegExp`, and absolute URLs |
| `graphql.query/mutation/operation` & `graphql.link` | Identical (`graphql.*`) | Parsed with `async-graphql-parser` AST |
| `ws.link(url)` & `sse(url, resolver)` | Identical (`ws`, `sse`) | Works in Node/Bun and `@ferrimock/playwright` |
| `HttpResponse.json/text/html/xml/arrayBuffer/formData/redirect` | Identical (`HttpResponse.*`) | Also accepts plain `Response` and live `ReadableStream` bodies |
| `HttpResponse.error()` | Identical in Node/Bun; maps to `route.abort("failed")` in `@ferrimock/playwright` | Declarative YAML equivalent: `network_error: true` |
| `{ once: true }` + `server.restoreHandlers()` | Identical (`once: true` / `times: N` + `server.restoreHandlers()`) | Wait-free CAS counter with automatic fallthrough refund |
| `server.use()`, `server.resetHandlers()`, `server.boundary()`, `server.events` | Identical | Exact MSW lifecycle semantics |
| `setupWorker` (browser Service Worker) | `@ferrimock/playwright` (`routePage` / `routeContext` / `createFixtures`) or `ferrimock proxy` | Native Rust addon — no Service Worker registration script needed |
| Manual `vi.fn()` / `jest.fn()` spies | `server.verify(id, expected)` & `server.coverage()` | Built-in call counting, coverage, and unmatched-request reporting |
| No built-in static analysis | `server.check(options)` | Formal verification (`ferrimock-verify`) with zero naming collision with `server.verify` |
| Static JS-only mocks | `server.loadMocks("./mocks")` & `server.loadMockFile("./session.har.zip", options)` | Mix JS handlers with YAML, JSON, HAR/HAR.zip, and OpenAPI/GraphQL/MCP specs |
| Hand-rolled MCP / LLM mocks | First-class `mcp.*` (`McpResponse`) & `ai.*` (`AiResponse`) | Protocol-accurate MCP `2025-11-25` and OpenAI/Anthropic/Gemini streaming |

### 3. Exact Code Conversions

#### Network Errors (`HttpResponse.error()` → Playwright `route.abort`)

```ts
import { http, HttpResponse } from "ferrimock";

// In Node/Bun (`setupServer`), rejects fetch() with TypeError just like MSW.
// In `@ferrimock/playwright`, automatically calls `await route.abort("failed")`.
const offlineHandler = http.get("https://api.example.com/health", () =>
  HttpResponse.error()
);
```

In declarative YAML, express the same dropped-connection fault with `network_error: true`:

```yaml
- id: health-offline
  match: "GET https://api.example.com/health"
  delay: "50ms"
  network_error: true
```

#### One-Shot Retries & `restoreHandlers()`

```ts
const server = setupServer(
  http.post("https://api.example.com/checkout", () =>
    HttpResponse.json({ error: "retry" }, { status: 503 }),
    { once: true }
  ),
  http.post("https://api.example.com/checkout", () =>
    HttpResponse.json({ status: "paid" })
  )
);

// After test 1 consumes the `{ once: true }` handler:
server.restoreHandlers(); // Refills all once/times CAS budgets for test 2
```

#### Runtime Assertions (`server.verify`) vs Formal Verification (`server.check`)

`server.verify` asserts runtime call counts on a mock ID; `server.check` runs static formal proofs (shadowing, UNSAT, contract drift, state-machine model checking) across the active suite:

```ts
// Runtime call assertions (exact count or { min, max })
server.verify("get-user", 1);
server.verify("create-order", { min: 1, max: 3 });
const cov = server.coverage();

// Formal verification (zero naming collision with server.verify)
const report = server.check({
  openapi: ["./api.openapi.yaml"],
});
if (!report.ok) {
  throw new Error(report.text);
}
```

#### Mixing Declarative YAML & HAR Recordings into `setupServer`

```ts
// Load an entire mocks directory (YAML, JSON, HAR, OpenAPI/GraphQL/MCP specs)
await server.loadMocks("./mocks");

// Or replay a Playwright .har.zip recording with zero recorded latency
await server.loadMockFile("./recordings/checkout.har.zip", {
  preserveLatency: false,
  urlMatchingMode: "hostScoped",
  skipStaticAssets: true,
});
```

### 4. Performance Gains

In Bun benchmarks, declarative inline mocks run **8×–12× faster** (`2.5–6.2µs` vs `30–50µs` in MSW), templates with Rust `fake.*` run **9.5×–12× faster**, and JS callback handlers run **4.5×–5× faster** ([full benchmarks](/comparison/benchmarks)).

## From WireMock

If you are coming from WireMock's JSON stubs and standalone JVM server, `ferrimock` replaces JVM startup overhead and verbose JSON mappings with compact YAML, a single native binary, and a live relational `World`.

### Side-by-Side Stub Conversion

**WireMock JSON stub:**

```json
{
  "request": {
    "method": "GET",
    "urlPathPattern": "/api/users/([0-9]+)",
    "headers": {
      "Authorization": { "matches": "^Bearer .+" }
    }
  },
  "response": {
    "status": 200,
    "headers": { "Content-Type": "application/json" },
    "jsonBody": { "id": "{{request.pathSegments.[2]}}", "name": "Ada" },
    "transformers": ["response-template"]
  }
}
```

**Ferrimock YAML:**

```yaml
mocks:
  - id: get-user
    match:
      GET: "/api/users/:id"
      headers:
        authorization: "~^Bearer .+"
    response:
      status: 200
      headers:
        content-type: application/json
      template: |
        { "id": "{{ captures.id }}", "name": "{{ fake_name() }}" }
```

### WireMock Feature Mapping

| WireMock Concept | Ferrimock Equivalent |
|---|---|
| `mappings/*.json` | `mocks/*.yaml` (or `.json` / `.har` / `.har.zip` / `.ts` QuickJS scripts) |
| `scenarios` (`requiredScenarioState` / `newScenarioState`) | First-class [`machines:`](/concepts/state-machines) with `when:`, `states:`, `fire:`, Tera `guards:`, `after:` timers, and model checking (`ferrimock check`) |
| `fixedDelayMilliseconds` / `delayDistribution` | `delay:` and deterministic seeded [`chaos:`](/concepts/chaos-and-times) (`fixed`, `uniform`, `normal`, `log_normal` + 7 fault kinds) |
| `proxyBaseUrl` + `--record-mappings` | [`ferrimock proxy`](/concepts/proxy-vcr-har) (streaming reverse & forward `CONNECT` MITM proxy + VCR modes + `O(N)` consolidator) |
| `__admin/requests` verification | `/__ferrimock/calls`, `/__ferrimock/coverage`, `/__ferrimock/unmatched`, `/__ferrimock/suggestions`, `/__ferrimock/machines` |
| Static stubs for OpenAPI / GraphQL | Spec-driven [`serve: rest \| graphql \| mcp`](/concepts/serve-and-world) backed by a live seeded `World` |
| Standalone JVM process | Single native Rust binary (`ferrimock mock serve ./mocks --watch`), or in-process library in Rust / Node / Bun / Playwright |
