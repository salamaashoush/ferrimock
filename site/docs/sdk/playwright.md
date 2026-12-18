# Playwright Adapter (`@ferrimock/playwright`)

`@ferrimock/playwright` bridges `ferrimock`'s native Rust matching engine straight into Playwright's `page.route()`, `context.route()`, `page.routeWebSocket()`, and `context.routeWebSocket()` — giving browser E2E tests sub-millisecond declarative YAML/JSON/HAR (`.har`, `.har.gz`, `.har.zip`) mocks, `PatchUpstream` response rewriting, network error injection, WebSockets, MCP, and AI SSE streaming with zero separate mock server process.

## Installation

```bash
bun add -d ferrimock @ferrimock/playwright
```

## Quick Start with `createFixtures` (or `ferrimockFixtures`)

Extend `@playwright/test` once to get an isolated `mocks: FerrimockInterceptor` fixture automatically wired into every test's `page` (or `context`).

A powerful pattern for browser E2E suites is **per-test dynamic `.har.zip` replay** keyed by `testInfo.titlePath`, with `preserveLatency: false` so tests run at full speed instead of sleeping through recorded network latency:

```ts
// tests/fixtures.ts
import { test as base } from "@playwright/test";
import { createFixtures } from "@ferrimock/playwright";

export const test = base.extend(
  createFixtures({
    mocksDir: "./mocks",
    // Static string[] or per-test (sync/async) resolver — missing dynamic files are skipped cleanly
    mockFiles: (testInfo) => {
      const slug = testInfo.titlePath
        .join("-")
        .toLowerCase()
        .replace(/[^a-z0-9]+/g, "-");
      return [`./recordings/${slug}.har.zip`];
    },
    // Passed straight to `loadMocks()` / `loadMockFile()`
    harOptions: {
      preserveLatency: false,
      urlMatching: "hostScoped",
      skipStaticAssets: true,
    },
    // Only intercept API routes — skips `request.allHeaders()` on JS/CSS/images!
    url: "/api/**",
    // "bypass" (default) | "warn" | "error" | (request, print) => void
    onUnhandledRequest: "error",
    scope: "page", // "page" (default) or "context"
  })
);

export { expect } from "@playwright/test";
```

> `ferrimockFixtures` is exported as an alias of `createFixtures`.

### Using the `mocks` Fixture (HTTP, MCP, AI SSE, Call Assertions & Formal Checks)

```ts
// tests/dashboard.spec.ts
import { test, expect } from "./fixtures";
import {
  http,
  mcp,
  ai,
  HttpResponse,
  McpResponse,
  AiResponse,
} from "ferrimock";

test("renders dashboard with mocked REST, MCP, and streaming AI", async ({ page, mocks }) => {
  // Override routes for just this test
  mocks.use(
    http.get("https://api.example.com/profile", () =>
      HttpResponse.json({ name: "Ada Lovelace", plan: "pro" })
    ),
    http.get("https://api.example.com/telemetry", () =>
      // Immediately aborts the browser route via `route.abort("failed")`
      HttpResponse.error()
    ),
    mcp.tool("search_docs", ({ arguments: args }) =>
      McpResponse.json({ query: args.q, hits: ["Getting Started"] })
    ),
    ai.openai.chat({ prompt: "summary" }, () =>
      AiResponse.stream(["Systems ", "are ", "healthy."])
    )
  );

  // Dynamically load an additional YAML or HAR scenario file mid-test
  await mocks.loadMockFile("./mocks/scenarios/empty-state.yaml");

  await page.goto("http://localhost:3000/dashboard");
  await expect(page.getByText("Ada Lovelace")).toBeVisible();

  // Runtime call assertions (`number | { exactly, atLeast, atMost, never }`)
  mocks.verify("get-orders", { atLeast: 1 });

  // Pure-Rust formal soundness check of the test's active mocks
  expect(mocks.check().ok).toBe(true);
});
```

## `RouteOptions`: `url` Filter & `onUnhandledRequest`

`routePage`, `routeContext`, and `createFixtures` all accept `RouteOptions`:

| Option | Type | Default | Behavior |
|---|---|---|---|
| `url` | `string \| RegExp \| ((url: URL) => boolean)` | All URLs (`**/*`) | Filters requests **before** calling `request.allHeaders()` or touching the Rust engine. Non-matching requests immediately call `route.continue()` — eliminating IPC overhead on static assets (`.js`, `.css`, images, fonts). Supports Playwright-style globs (`"/api/**"`, `"https://api.example.com/*"`), `RegExp`, or a `(url: URL) => boolean` predicate. |
| `onUnhandledRequest` | `"bypass" \| "warn" \| "error" \| ((request, print) => void \| Promise<void>)` | `"bypass"` | Controls what happens when a request passes `url` without matching any mock: `"bypass"` continues silently; `"warn"` logs `[ferrimock/playwright] Unhandled request: METHOD URL` and continues; `"error"` aborts via `route.abort("failed")` and fails the test at fixture teardown; a custom callback receives `{ warning(), error() }` and continues unless `print.error()` is called or it throws. |

### `FerrimockFixtureOptions` Reference

| Option | Type | Default | Description |
|---|---|---|---|
| `mocksDir` | `string` | — | Directory of declarative YAML/JSON/HAR files to load before every test (skipped if absent). |
| `mockFiles` | `string[] \| ((testInfo) => string[] \| Promise<string[]>)` | `[]` | Additional mock files to load. Dynamic resolvers receive Playwright's `TestInfo` (`title`, `titlePath`, `file`) and non-existent paths are skipped cleanly. |
| `harOptions` | `HarLoadOptions` | — | Forwarded to `loadMocks` and `loadMockFile` for `.har`, `.har.gz`, and `.har.zip` files (e.g. `{ preserveLatency: false }`). |
| `scope` | `"page" \| "context"` | `"page"` | Attach routes and WebSocket handlers to each `page` or to the entire `BrowserContext` (multi-tab / popup coverage). |
| `url` | `RouteUrlMatcher` | `**/*` | Fast pre-filter (see `RouteOptions` above). |
| `onUnhandledRequest` | `PlaywrightUnhandledRequestStrategy` | `"bypass"` | Unhandled request behavior (see `RouteOptions` above). |

## Manual Wiring (`routePage` & `routeContext`)

If you manage `FerrimockInterceptor` manually instead of using Playwright fixtures:

```ts
import { test } from "@playwright/test";
import { FerrimockInterceptor } from "ferrimock";
import {
  routePage,
  routeContext,
  routeWebSocketPage,
  routeWebSocketContext,
} from "@ferrimock/playwright";

test("manual page routing", async ({ page }) => {
  const mocks = new FerrimockInterceptor();
  await mocks.loadMocks("./mocks", { preserveLatency: false });

  await routePage(page, mocks, {
    url: "/api/**",
    onUnhandledRequest: "warn",
  });
  await routeWebSocketPage(page, mocks);

  await page.goto("http://localhost:3000");
});

test("multi-tab context routing", async ({ context }) => {
  const mocks = new FerrimockInterceptor();
  await mocks.loadMocks("./mocks", { preserveLatency: false });

  await routeContext(context, mocks, {
    url: (u) => u.hostname === "api.example.com" || u.pathname.startsWith("/v1/"),
    onUnhandledRequest: (req, print) => {
      if (req.url().includes("/analytics")) return;
      print.error();
    },
  });
  await routeWebSocketContext(context, mocks);

  const page = await context.newPage();
  await page.goto("http://localhost:3000");
});
```

## How Browser Routing Works

Every intercepted request is evaluated by `interceptor.matchRequestAction(...)` into a discriminated action:

- **Full Mocks (`kind: "full"`):** Fulfilled immediately via `route.fulfill()` without touching the network. Supports HTTP, GraphQL, MCP Streamable HTTP (`POST /mcp`), and AI/LLM JSON & SSE wire streams (`text/event-stream` payloads rendered natively by Rust protocol drivers).
- **Network Errors (`kind: "network_error"`):** Triggered by `HttpResponse.error()` or declarative network-fault mocks; immediately aborts the browser request via `route.abort("failed")`.
- **Upstream Patching (`kind: "patch_upstream"`):** Honors `preDelayMs`, rewrites `forwardTo`, `rewritePath`, request headers, query string, and request body, fetches the real backend via Playwright's `route.fetch()`, applies RFC 6902 JSON Patch / JSONPath / regex / header mutations in Rust via `interceptor.applyUpstreamPatch()`, sleeps `postDelayMs`, and fulfills the browser with the patched response.
- **Unmatched Requests:** Handled by `onUnhandledRequest` (`"bypass"` calls `route.continue()` to the real network).
- **WebSockets (`ws.link`):** Matched connections receive MSW-shaped `{ client, server, params }` handlers over Playwright's `WebSocketRoute` (Playwright `>= 1.48`), including `server.connect()` passthrough forwarding and `event.preventDefault()` interception; unmatched sockets connect directly to the real server.
