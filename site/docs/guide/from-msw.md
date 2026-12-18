# Migrating from MSW & WireMock

`ferrimock` gives you a drop-in MSW API for Node/Bun tests **and** a declarative YAML + standalone server/proxy workflow comparable to WireMock — backed by a single wait-free Rust engine with native formal verification.

## From MSW (Mock Service Worker)

### 1. Swap Imports

Replace `msw` and `msw/node` with `ferrimock` and `ferrimock/node`:

```diff
- import { setupServer } from 'msw/node'
- import { http, graphql, HttpResponse, delay, passthrough, bypass } from 'msw'
+ import { setupServer } from 'ferrimock/node'
+ import { http, graphql, HttpResponse, delay, passthrough, bypass } from 'ferrimock'
```

Everything you already rely on works identically:
- `http.get/post/put/delete/patch/head/options/all` with `:param`, `*`, `RegExp`, and absolute URLs.
- `graphql.query/mutation/operation` and `graphql.link(url)`.
- `ws.link(url)` and `sse(url, resolver)`.
- `HttpResponse.json/text/html/xml/arrayBuffer/formData/redirect/error`, plain `Response`, and live `ReadableStream` bodies.
- Resolver `{ request, params, cookies, requestId }`, fallthrough on `undefined`, `{ once: true }`, generator resolvers, `delay()`, `passthrough()`, `bypass()`, `server.use()`, `server.resetHandlers()`, `server.restoreHandlers()`, `server.boundary()`, and `server.events`.

> Note: `setupWorker` (browser Service Worker mode) is not provided because `ferrimock` runs as a native Rust addon. For browser testing, use [`@ferrimock/playwright`](/sdk/playwright) or [`ferrimock proxy`](/concepts/proxy-vcr-har).

### 2. What You Gain Immediately

- **4.5×–12× faster in Bun** (and faster in Node too): declarative inline mocks run **8×–12× faster** (`2.5–6.2µs` vs `30–50µs` in MSW), templates with Rust `fake.*` run **9.5×–12× faster**, and JS callback handlers run **4.5×–5× faster** ([full benchmarks](/comparison/benchmarks)).
- **Built-in call assertions without manual spies**:

```ts
// Works for both JS handlers and declarative YAML mocks
server.verify("get-user", 1);
server.verify("create-order", { min: 1, max: 3 });
const cov = server.coverage();
```

- **Built-in formal verification (`server.check()`)** — zero naming collision with `server.verify(id, expected)`:

```ts
const report = server.check({
  openapi: ["./api.openapi.yaml"],
});
expect(report.ok).toBe(true);
```

- **Declarative YAML + HAR + OpenAPI/GraphQL/MCP specs** loaded right into the same `setupServer`:

```ts
await server.loadMocks("./mocks");
```

- **First-class `mcp.*` and `ai.*` handlers** alongside `http.*` and `graphql.*`.

## From WireMock

If you are coming from WireMock's JSON stubs and standalone JVM server, `ferrimock` replaces JVM startup overhead and verbose JSON mappings with compact YAML, a single native binary, and real relational state.

### Side-by-Side Comparison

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

### Feature Mapping

| WireMock Concept | Ferrimock Equivalent |
|---|---|
| `mappings/*.json` | `mocks/*.yaml` (or `.json` / `.har` / `.ts` QuickJS scripts) |
| `scenarios` (`requiredScenarioState` / `newScenarioState`) | First-class [`machines:`](/concepts/state-machines) with `when:`, `states:`, `fire:`, Tera `guards:`, `after:` timers, and model checking (`ferrimock check`) |
| `fixedDelayMilliseconds` / `delayDistribution` | `delay:` and deterministic seeded [`chaos:`](/concepts/chaos-and-times) (`fixed`, `uniform`, `normal`, `log_normal` + 7 fault kinds) |
| `proxyBaseUrl` + `--record-mappings` | [`ferrimock proxy`](/concepts/proxy-vcr-har) (streaming reverse & forward `CONNECT` MITM proxy + VCR modes + `O(N)` consolidator) |
| `__admin/requests` verification | `/__ferrimock/calls`, `/__ferrimock/coverage`, `/__ferrimock/unmatched`, `/__ferrimock/machines` |
| Static stubs for OpenAPI / GraphQL | Spec-driven [`serve: rest \| graphql \| mcp`](/concepts/serve-and-world) backed by a live seeded `World` |
| Standalone JVM process | Single native Rust binary (`ferrimock mock serve ./mocks --watch`), or in-process library in Rust / Node / Bun / Playwright |
