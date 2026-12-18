# Quick Start

Get a fast, declarative, formally verified mock suite running in 60 seconds — via CLI, Node/Bun, Playwright, or Rust.

## 1. Serve Declarative YAML Mocks (CLI)

Install the prebuilt CLI binary (or build with Cargo):

```bash
npm install -g @ferrimock/cli
# or: cargo install ferrimock-cli --locked
```

Create `mocks/users.yaml`:

```yaml
# mocks/users.yaml
mocks:
  - id: get-user
    match: "GET /api/users/:id"
    response:
      status: 200
      headers:
        content-type: application/json
      template: |
        {
          "id": "{{ captures.id }}",
          "name": "{{ fake_name() }}",
          "email": "{{ fake_email() }}"
        }

  - id: mcp-deploy
    match:
      url: /mcp
      mcp:
        tool: deploy_service
    response:
      mcp:
        structuredContent:
          status: deployed
          service: "{{ mcp.arguments.service }}"
```

Start the standalone mock server with hot reload and deterministic fake data:

```bash
ferrimock mock serve ./mocks --port 3006 --watch --seed 42
```

Send a test request immediately:

```bash
curl http://127.0.0.1:3006/api/users/42
```

Unmatched requests automatically return a `404` naming the closest mock and the exact criterion that failed.

## 2. Intercept `fetch`, `XHR`, and `http` in Node or Bun

Install `ferrimock` (drop-in MSW-compatible API powered by the native Rust engine):

```bash
bun add -d ferrimock
# or: npm install -D ferrimock
```

Write a test using `setupServer`, `http`, `mcp`, `ai`, or declarative YAML / HAR files:

```ts
import { setupServer } from "ferrimock/node";
import { http, mcp, ai, HttpResponse, McpResponse, AiResponse } from "ferrimock";

const server = setupServer(
  http.get("https://api.example.com/users/:id", ({ params }) =>
    HttpResponse.json({ id: params.id, name: "Ada Lovelace" })
  ),
  mcp.tool("lookup_order", ({ arguments: args }) =>
    McpResponse.json({ orderId: args.id, status: "shipped" })
  ),
  ai.anthropic.messages({ prompt: "summarize" }, () =>
    AiResponse.text("Order #42 shipped via express courier.")
  )
);

server.listen({ onUnhandledRequest: "error" });

// Real fetch() is intercepted in-process (zero TCP sockets)
const res = await fetch("https://api.example.com/users/42");
const user = await res.json(); // { id: "42", name: "Ada Lovelace" }

// Assert runtime call counts (JS handlers receive `handler:<METHOD>:<index>` IDs;
// YAML mocks loaded via `server.loadMocks("./mocks")` use their declared `id`)
const [{ id }] = server.listHandlers();
server.verify(id, 1);

// Formally verify the active mock suite (shadowing, UNSAT, contracts)
const report = server.check();
if (!report.ok) {
  throw new Error(report.text);
}

server.close();
```

## 3. Wire Into Playwright

Install `@ferrimock/playwright` to route browser HTTP, WebSocket, MCP, and AI traffic directly through `ferrimock`:

```bash
bun add -d @ferrimock/playwright
```

```ts
import { test as base, expect } from "@playwright/test";
import { createFixtures } from "@ferrimock/playwright";

export const test = base.extend(
  createFixtures({
    mocksDir: "./mocks",
    url: "/api/**",
    onUnhandledRequest: "error",
  })
);

test("renders mocked user profile", async ({ page, mocks }) => {
  await page.goto("http://localhost:3000/users/42");
  await expect(page.getByText("42")).toBeVisible();
  mocks.verify("get-user", 1);
});
```

## 4. Formally Verify Your Mocks & Live APIs (`ferrimock check`)

Zero extra YAML is required to prove routing soundness, detect shadowed or unsatisfiable mocks, check OpenAPI / MCP / GraphQL contract drift, and model-check state machines:

```bash
# Static formal proofs on your mocks directory (pure Rust, zero C++/Z3)
ferrimock check ./mocks --openapi api.openapi.yaml

# Export SARIF 2.1.0 for GitHub Code Scanning or runnable reproducers
ferrimock check ./mocks --format sarif -o ferrimock.sarif
ferrimock check ./mocks --export-repro vitest --repro-out repro.test.ts

# Audit a live MCP server (MCP-01..09) or LLM streaming endpoint (AI-01..04)
ferrimock check mcp http://127.0.0.1:3006/mcp --strict
ferrimock check ai http://127.0.0.1:3006/v1/chat/completions --protocol openai_chat

# Offline HAR trace verification or live differential checking
ferrimock check ./mocks --trace session.har --openapi api.openapi.yaml
ferrimock check ./mocks --against http://127.0.0.1:8080 --safe
```

## Next Steps

- [Installation & Cargo Features](/guide/installation) — Pick the exact crate features or JS packages for your stack.
- [Unified YAML Grammar](/guide/yaml-grammar) — Learn the 3-verb grammar (`match`, `response`, `serve`) across all protocols.
- [Migrating from MSW & WireMock](/guide/from-msw) — Swap imports from MSW or convert WireMock JSON stubs.
- [Formal Verification Overview](/verify/overview) — Understand how `ferrimock-verify` proves soundness with zero false positives.
