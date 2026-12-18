# Playwright Adapter (`@ferrimock/playwright`)

`@ferrimock/playwright` bridges `ferrimock`'s native Rust matching engine straight into Playwright's `page.route()`, `context.route()`, `page.routeWebSocket()`, and `context.routeWebSocket()` — giving browser E2E tests sub-millisecond declarative YAML/HAR mocks, `PatchUpstream` response rewriting, WebSockets, MCP, and AI streaming with zero separate mock server process.

## Installation

```bash
bun add -d ferrimock @ferrimock/playwright
```

## Quick Start with `createFixtures` (or `ferrimockFixtures`)

Extend `@playwright/test` once to get an isolated `mocks: FerrimockInterceptor` fixture automatically wired into every test's `page` (or `context`):

```ts
// tests/fixtures.ts
import { test as base } from "@playwright/test";
import { createFixtures } from "@ferrimock/playwright";

export const test = base.extend(
  createFixtures({
    mocksDir: "./mocks",
    // Static array or per-test dynamic resolver (missing files skipped cleanly)
    mockFiles: (testInfo) => [`./hars/${testInfo.titlePath.join("-")}.har`],
    // Only intercept matching URLs (glob, RegExp, or (url: URL) => boolean)
    url: "/api/**",
    // "bypass" (default) | "warn" | "error" | (request, print) => void
    onUnhandledRequest: "error",
    // Optional HAR loading options passed through to loadMocks / loadMockFile
    harOptions: { urlMatching: "host_scoped" },
    scope: "page", // "page" (default) or "context"
  })
);

export { expect } from "@playwright/test";
```

> `ferrimockFixtures` is exported as an alias of `createFixtures`.

Use the `mocks` fixture inside any test to add runtime overrides, assert call counts, or run formal checks:

```ts
// tests/dashboard.spec.ts
import { test, expect } from "./fixtures";
import { http, mcp, ai, HttpResponse, McpResponse, AiResponse } from "ferrimock";

test("loads user dashboard and handles MCP + AI calls", async ({ page, mocks }) => {
  // Override a route just for this test
  mocks.use(
    http.get("https://api.example.com/profile", () =>
      HttpResponse.json({ name: "Ada Lovelace", plan: "pro" })
    ),
    mcp.tool("search_docs", () =>
      McpResponse.json({ hits: ["Getting Started"] })
    ),
    ai.openai.chat({ prompt: "summary" }, () =>
      AiResponse.text("Everything is healthy.")
    )
  );

  // Or load an additional YAML/HAR file dynamically per test
  await mocks.loadMockFile("./mocks/scenarios/empty-state.yaml");

  await page.goto("http://localhost:3000/dashboard");
  await expect(page.getByText("Ada Lovelace")).toBeVisible();

  // Verify mock hits & formal soundness
  mocks.verify("get-orders", { min: 1 });
  expect(mocks.check().ok).toBe(true);
});
```

## `RouteOptions`: `url` Filter & `onUnhandledRequest`

Both `routePage`, `routeContext`, and `createFixtures` accept `RouteOptions`:

| Option | Type | Default | Behavior |
|---|---|---|---|
| `url` | `string \| RegExp \| ((url: URL) => boolean)` | All URLs (`**/*`) | Filters requests **before** reading headers or calling the Rust matcher. Supports Playwright-style globs (`"/api/**"`, `"https://api.example.com/*"`), `RegExp`, or a `URL` predicate. |
| `onUnhandledRequest` | `"bypass" \| "warn" \| "error" \| ((request, print) => void)` | `"bypass"` | Handles requests that pass `url` without matching any mock. `"error"` aborts the route and fails the test after teardown; custom callbacks receive `{ warning(), error() }`. |

## Manual Wiring (`routePage` & `routeContext`)

If you prefer managing `FerrimockInterceptor` yourself without Playwright fixtures:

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
  await mocks.loadMocks("./mocks");

  await routePage(page, mocks, {
    url: "/api/**",
    onUnhandledRequest: "warn",
  });
  await routeWebSocketPage(page, mocks);

  await page.goto("http://localhost:3000");
});

test("multi-tab context routing", async ({ context }) => {
  const mocks = new FerrimockInterceptor();
  await mocks.loadMocks("./mocks");

  await routeContext(context, mocks, {
    url: (u) => u.hostname === "api.example.com",
    onUnhandledRequest: "error",
  });
  await routeWebSocketContext(context, mocks);

  const page = await context.newPage();
  await page.goto("http://localhost:3000");
});
```

## How Browser Routing Works

- **Full Mocks (`kind: "full"`):** Fulfilled immediately via `route.fulfill()` without touching the network. Supports HTTP, GraphQL, MCP Streamable HTTP, and AI JSON/SSE payloads.
- **Network Errors (`kind: "network_error"`):** Aborted immediately via `route.abort("failed")`.
- **Upstream Patching (`kind: "patch_upstream"`):** Honors `preDelayMs`, rewrites `forwardTo` / `rewritePath` / request headers / query / body, fetches the real upstream via `route.fetch()`, runs Rust `applyUpstreamPatch()` (RFC 6902 JSON Patch, JSONPath, regex, header mutations), applies `postDelayMs`, and fulfills the browser with the patched response.
- **Unmatched Requests:** Handled according to `onUnhandledRequest` (`"bypass"` continues to the real network).
- **WebSockets (`ws.link`):** Matched connections receive MSW-shaped `{ client, server, params }` handlers bridged over Playwright's `WebSocketRoute` (Playwright `>= 1.48`); unmatched sockets connect directly to the real server.
