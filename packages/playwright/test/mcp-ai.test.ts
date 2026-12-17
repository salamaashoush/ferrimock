import { describe, it, expect } from "bun:test";
import {
  FerrimockInterceptor,
  mcp,
  McpResponse,
  ai,
  AiResponse,
} from "ferrimock";
import { routePage } from "../src/index.js";

interface MockRouteCall {
  continued: boolean;
  abortedWith?: string;
  fulfilledWith?: {
    status: number;
    headers: Record<string, string>;
    body: Buffer;
  };
}

function createMockRoute(opts: {
  url: string;
  method?: string;
  headers?: Record<string, string>;
  body?: string | Buffer;
}) {
  const calls: MockRouteCall = { continued: false };
  const route = {
    request: () => ({
      url: () => opts.url,
      method: () => opts.method ?? "POST",
      allHeaders: async () => opts.headers ?? {},
      postDataBuffer: () =>
        opts.body === undefined
          ? null
          : Buffer.isBuffer(opts.body)
            ? opts.body
            : Buffer.from(opts.body),
    }),
    continue: async () => {
      calls.continued = true;
    },
    abort: async (errorCode?: string) => {
      calls.abortedWith = errorCode ?? "failed";
    },
    fulfill: async (response: {
      status: number;
      headers: Record<string, string>;
      body: Buffer;
    }) => {
      calls.fulfilledWith = response;
    },
  };
  return { route, calls };
}

function createMockPage() {
  let handler: ((route: any) => Promise<void>) | null = null;
  return {
    route: async (_pattern: string, cb: (route: any) => Promise<void>) => {
      handler = cb;
    },
    dispatch: async (route: any) => {
      if (!handler) throw new Error("No route handler registered");
      await handler(route);
    },
  };
}

describe("@ferrimock/playwright MCP & AI first-class DSLs", () => {
  it("routes mcp.tool(...) + auto-lifecycle and ai.anthropic.messages(...) (JSON & SSE) via routePage", async () => {
    const interceptor = new FerrimockInterceptor();
    interceptor.useHandlers([
      mcp.tool(
        "deploy_service",
        ({ arguments: args }) =>
          McpResponse.json({ target: args.target, ok: true }),
        { description: "Deploy service via Playwright" }
      ),
      mcp.tool("deploy_stream", ({ arguments: args }) =>
        McpResponse.stream(async (stream) => {
          stream.log("info", `Playwright deploy ${args.target}`);
          stream.progress(1, 1, "Complete");
          return McpResponse.text("streamed-ok");
        })
      ),
      ai.anthropic.messages(({ prompt }) =>
        AiResponse.thinking("checking", `Playwright Claude: ${prompt}`)
      ),
    ]);

    const page = createMockPage();
    await routePage(page, interceptor);

    // 1. MCP initialize via routePage (auto-lifecycle DynamicStream!)
    const init = createMockRoute({
      url: "https://app.test/mcp",
      headers: {
        "content-type": "application/json",
        accept: "application/json, text/event-stream",
      },
      body: JSON.stringify({
        jsonrpc: "2.0",
        id: 1,
        method: "initialize",
        params: { protocolVersion: "2025-11-25" },
      }),
    });
    await page.dispatch(init.route);
    expect(init.calls.fulfilledWith?.status).toBe(200);
    const sid = init.calls.fulfilledWith?.headers["mcp-session-id"];
    expect(sid).toBeTruthy();

    // 2. MCP tools/list via routePage
    const list = createMockRoute({
      url: "https://app.test/mcp",
      headers: {
        "content-type": "application/json",
        "mcp-session-id": sid!,
      },
      body: JSON.stringify({
        jsonrpc: "2.0",
        id: 2,
        method: "tools/list",
        params: {},
      }),
    });
    await page.dispatch(list.route);
    const listJson = JSON.parse(list.calls.fulfilledWith!.body.toString());
    expect(
      listJson.result.tools.some((t: any) => t.name === "deploy_service")
    ).toBe(true);

    // 3. MCP tools/call via routePage
    const call = createMockRoute({
      url: "https://app.test/mcp",
      headers: {
        "content-type": "application/json",
        "mcp-session-id": sid!,
      },
      body: JSON.stringify({
        jsonrpc: "2.0",
        id: 3,
        method: "tools/call",
        params: { name: "deploy_service", arguments: { target: "prod" } },
      }),
    });
    await page.dispatch(call.route);
    expect(call.calls.fulfilledWith?.status).toBe(200);
    const callJson = JSON.parse(call.calls.fulfilledWith!.body.toString());
    expect(callJson.result.structuredContent).toEqual({
      target: "prod",
      ok: true,
    });

    // 4. MCP streaming tool call collected cleanly for route.fulfill
    const streamCall = createMockRoute({
      url: "https://app.test/mcp",
      headers: {
        "content-type": "application/json",
        "mcp-session-id": sid!,
      },
      body: JSON.stringify({
        jsonrpc: "2.0",
        id: 4,
        method: "tools/call",
        params: {
          name: "deploy_stream",
          arguments: { target: "canary" },
          _meta: { progressToken: "pw-1" },
        },
      }),
    });
    await page.dispatch(streamCall.route);
    expect(streamCall.calls.fulfilledWith?.status).toBe(200);
    expect(streamCall.calls.fulfilledWith?.headers["content-type"]).toContain(
      "text/event-stream"
    );
    const streamWire = streamCall.calls.fulfilledWith!.body.toString();
    expect(streamWire).toContain("notifications/message");
    expect(streamWire).toContain("notifications/progress");
    expect(streamWire).toContain("streamed-ok");

    // 5. Anthropic Messages buffered JSON via routePage
    const anthJson = createMockRoute({
      url: "https://api.anthropic.com/v1/messages",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        model: "claude-sonnet-4-5-20250929",
        stream: false,
        messages: [{ role: "user", content: "status" }],
      }),
    });
    await page.dispatch(anthJson.route);
    expect(anthJson.calls.fulfilledWith?.status).toBe(200);
    const anthBody = JSON.parse(anthJson.calls.fulfilledWith!.body.toString());
    expect(
      anthBody.content.find((b: any) => b.type === "text")?.text
    ).toBe("Playwright Claude: status");

    // 6. Anthropic Messages streaming SSE collected into route.fulfill
    const anthSse = createMockRoute({
      url: "https://api.anthropic.com/v1/messages",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        model: "claude-sonnet-4-5-20250929",
        stream: true,
        messages: [{ role: "user", content: "stream status" }],
      }),
    });
    await page.dispatch(anthSse.route);
    expect(anthSse.calls.fulfilledWith?.status).toBe(200);
    expect(anthSse.calls.fulfilledWith?.headers["content-type"]).toContain(
      "text/event-stream"
    );
    const anthWire = anthSse.calls.fulfilledWith!.body.toString();
    expect(anthWire).toContain("thinking_delta");
    expect(anthWire).toContain("text_delta");
    expect(anthWire).toContain("event: message_stop");
  });
});
