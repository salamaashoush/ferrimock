# Node.js & Bun SDK (`ferrimock`)

The `ferrimock` npm package pairs an MSW-compatible interception layer (`fetch`, `XMLHttpRequest`, `http.ClientRequest`, `WebSocket`, `EventSource`) with native Rust bindings (`@ferrimock/node`) for routing, templating, `fake.*`, `world`, and `ferrimock-verify`.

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
  http.get("https://api.example.com/users/:id", ({ params }) =>
    HttpResponse.json({ id: params.id, name: fake.name() })
  ),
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

### Server Lifecycle & Runtime Controls

| Method | Description |
|---|---|
| `server.listen({ onUnhandledRequest })` | Patches `fetch`, `XHR`, and `http.ClientRequest` (`"warn"` default, `"bypass"`, `"error"`, or callback) |
| `server.close()` | Restores native network primitives |
| `server.use(...handlers)` | Prepend runtime override handlers (higher priority) |
| `server.addMock(config)` | Register a declarative mock object dynamically |
| `server.loadMocks(dir)` / `server.loadMockFile(file)` | Load YAML/JSON/HAR/TS mock collections into the live server |
| `server.resetHandlers(...next)` | Drop runtime overrides (or replace entire handler set) |
| `server.restoreHandlers()` | Refill consumed `{ once: true }` / `{ times: N }` handler budgets |
| `server.listHandlers()` | List all active handlers |
| `server.boundary(cb)` | Run `cb` inside an isolated scoped handler boundary |
| `server.events.on(...)` | MSW lifecycle events (`request:start`, `request:match`, `request:unhandled`, `request:end`, `response:mocked`, `response:bypass`, `unhandledException`) |

### Runtime Verification vs Formal Verification

`ferrimock` keeps runtime call assertions and formal verification cleanly separated:

- **Runtime Call Verification (`server.verify`):**

```ts
server.verify("get-user", 1);                      // exact hit count
server.verify("get-user", { min: 1, max: 3 });     // range assertion
server.matchCount("get-user");                     // number
server.coverage();                                 // hit/missed mock breakdown
server.unmatched();                                // unhandled request diagnostics
server.explain({ method: "GET", url: "/api/x" });  // per-criterion match trace
server.enableCallTracking("get-user");
server.calls("get-user");                          // captured call arguments
```

- **Formal Verification (`server.check`):**

```ts
const report = server.check({
  openapi: ["./api.openapi.yaml"],
  rules: ["routing", "contract", "world", "machine", "invariant"],
  includeSarif: true,
  includeText: true,
  exportRepro: "vitest",
});

expect(report.ok).toBe(true);
```

### State Machines & Chaos Controls

```ts
server.machineState("order", "ord_1");
server.machineCan("order", "pay", "ord_1");
server.machineFire("order", "pay", "ord_1");
server.machineSet("order", "ord_1", "shipped");
server.machineCoverage();
server.resetMachines();
server.resetChaos();
```

## Standalone `services` Namespace

Import `services` from `ferrimock` for offline file-based verification, live protocol audits, HAR conversion, consolidation, validation, formatting, and media generation:

```ts
import { services } from "ferrimock";

// 1. Offline formal verification (directory, single file, or HAR trace)
const checkReport = await services.check({
  dir: "./mocks",
  openapi: ["./api.openapi.yaml"],
  trace: "./session.har",
  includeSarif: true,
  includeJunit: true,
});

// 2. Live MCP 2025-11-25 audit (Streamable HTTP or stdio)
const mcpReport = await services.checkMcp({
  url: "http://127.0.0.1:3006/mcp",
  manifest: "./ops.mcp.json",
  strict: true,
});

// 3. Live LLM streaming SSE oracle
const aiReport = await services.checkAi({
  url: "http://127.0.0.1:3006/v1/messages",
  protocol: "anthropic",
  headers: { "x-api-key": "test" },
});

// 4. Live differential & concurrent linearizability check
const diffReport = await services.checkAgainst({
  targetUrl: "http://127.0.0.1:8080",
  dir: "./mocks",
  openapi: ["./api.openapi.yaml"],
  mode: "safe", // or "sandbox" with concurrency: 8
});

// 5. Offline tooling services
await services.validate({ path: "./mocks" });
await services.consolidate({ input: "./session.har", output: "./mocks/api.yaml" });
services.fakeData({ generator: "email", count: 5 });
services.fakeImage({ imageType: "placeholder", width: 400, height: 200 });
services.fakePdf({ pages: 2, text: "Invoice #42" });
```

## Standalone Embedded HTTP Server (`FerrimockServer`)

When tests need a real localhost TCP URL (e.g., for subprocesses, external clients, or webhooks):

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
