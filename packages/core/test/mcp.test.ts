import { describe, it, expect, afterEach } from "bun:test";
import { mcp, McpResponse } from "../src/index.js";
import { setupServer, type SetupServerApi } from "../src/node.js";

let activeServer: SetupServerApi | null = null;

afterEach(() => {
  activeServer?.close();
  activeServer = null;
});

async function rpcPost(
  url: string,
  body: Record<string, unknown>,
  headers: Record<string, string> = {}
) {
  return fetch(url, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
      ...headers,
    },
    body: JSON.stringify({ jsonrpc: "2.0", ...body }),
  });
}

function parseSseFrames(text: string): Array<Record<string, unknown>> {
  const frames: Array<Record<string, unknown>> = [];
  for (const block of text.split("\n\n")) {
    const dataLine = block
      .split("\n")
      .find((line) => line.startsWith("data:"));
    if (!dataLine) continue;
    const raw = dataLine.slice(5).trim();
    if (!raw) continue;
    frames.push(JSON.parse(raw));
  }
  return frames;
}

describe("First-class MCP DSL (mcp.* & McpResponse)", () => {
  it("supports zero-config lifecycle (initialize, Mcp-Session-Id, ping, notifications, */list, tools/call, resources/read, prompts/get, DELETE)", async () => {
    const deployTool = mcp.tool(
      "deploy_service",
      ({ arguments: args }) =>
        McpResponse.json({ target: args.target, status: "deployed" }),
      {
        id: "mcp-deploy",
        description: "Deploy a service to an environment",
        inputSchema: {
          type: "object",
          required: ["target"],
          properties: { target: { type: "string" } },
        },
      }
    );

    const streamTool = mcp.tool("stream_deploy", ({ arguments: args }) =>
      McpResponse.stream(async (stream) => {
        stream.log("info", `Starting deploy for ${args.target}`, "ops");
        stream.progress(1, 2, "Building container");
        stream.progress(2, 2, "Rolling out");
        return McpResponse.json({ target: args.target, done: true });
      })
    );

    const logResource = mcp.resource(
      "logs://service/{name}",
      ({ params }) =>
        McpResponse.resourceText(
          `logs://service/${params.name}`,
          `service=${params.name} healthy\n`,
          "text/plain"
        ),
      {
        name: "service-logs",
        description: "Live service logs",
        mimeType: "text/plain",
      }
    );

    const blobResource = mcp.resource("assets://logo.png", () =>
      McpResponse.resourceBlob("assets://logo.png", "iVBORw0KGgo=", "image/png")
    );

    const briefPrompt = mcp.prompt(
      "incident_brief",
      ({ arguments: args }) =>
        McpResponse.prompt(
          [
            {
              role: "user",
              content: { type: "text", text: `Triage ${args.service}` },
            },
          ],
          "Incident triage prompt"
        ),
      {
        description: "Generate an incident brief",
        arguments: [{ name: "service", required: true }],
      }
    );

    const server = setupServer(
      deployTool,
      streamTool,
      logResource,
      blobResource,
      briefPrompt
    );
    activeServer = server;
    server.listen({ onUnhandledRequest: "error" });

    const endpoint = "https://standalone.mcp.test/mcp";

    // 1. initialize -> issues Mcp-Session-Id & MCP-Protocol-Version
    const initRes = await rpcPost(endpoint, {
      id: 1,
      method: "initialize",
      params: { protocolVersion: "2025-11-25" },
    });
    expect(initRes.status).toBe(200);
    const sessionId = initRes.headers.get("mcp-session-id");
    expect(sessionId).toBeTruthy();
    expect(initRes.headers.get("mcp-protocol-version")).toBe("2025-11-25");
    const initJson = (await initRes.json()) as any;
    expect(initJson.result.protocolVersion).toBe("2025-11-25");
    expect(initJson.result.capabilities.tools).toBeDefined();

    const sessionHeaders = {
      "mcp-session-id": sessionId!,
      "mcp-protocol-version": "2025-11-25",
    };

    // 2. notifications/initialized -> 202 Accepted
    const notifRes = await rpcPost(
      endpoint,
      { method: "notifications/initialized" },
      sessionHeaders
    );
    expect(notifRes.status).toBe(202);

    // 3. ping
    const pingRes = await rpcPost(endpoint, { id: 2, method: "ping" }, sessionHeaders);
    expect(((await pingRes.json()) as any).result).toEqual({});

    // 4. tools/list automatically discovers registered mcp.tool handlers
    const listToolsRes = await rpcPost(
      endpoint,
      { id: 3, method: "tools/list", params: {} },
      sessionHeaders
    );
    const toolsJson = (await listToolsRes.json()) as any;
    const toolNames = toolsJson.result.tools.map((t: any) => t.name);
    expect(toolNames).toContain("deploy_service");
    expect(toolNames).toContain("stream_deploy");
    const deployMeta = toolsJson.result.tools.find(
      (t: any) => t.name === "deploy_service"
    );
    expect(deployMeta.description).toBe("Deploy a service to an environment");

    // 5. resources/list & resources/templates/list
    const listResRes = await rpcPost(
      endpoint,
      { id: 4, method: "resources/list", params: {} },
      sessionHeaders
    );
    const resJson = (await listResRes.json()) as any;
    expect(resJson.result.resources.some((r: any) => r.uri === "assets://logo.png")).toBe(
      true
    );

    const listTmplRes = await rpcPost(
      endpoint,
      { id: 5, method: "resources/templates/list", params: {} },
      sessionHeaders
    );
    const tmplJson = (await listTmplRes.json()) as any;
    expect(
      tmplJson.result.resourceTemplates.some(
        (t: any) => t.uriTemplate === "logs://service/{name}"
      )
    ).toBe(true);

    // 6. prompts/list
    const listPromptsRes = await rpcPost(
      endpoint,
      { id: 6, method: "prompts/list", params: {} },
      sessionHeaders
    );
    const promptsJson = (await listPromptsRes.json()) as any;
    expect(promptsJson.result.prompts[0].name).toBe("incident_brief");

    // 7. tools/call (structured JSON)
    const callRes = await rpcPost(
      endpoint,
      {
        id: 7,
        method: "tools/call",
        params: { name: "deploy_service", arguments: { target: "prod" } },
      },
      sessionHeaders
    );
    expect(callRes.status).toBe(200);
    expect(callRes.headers.get("mcp-session-id")).toBe(sessionId);
    const callJson = (await callRes.json()) as any;
    expect(callJson.id).toBe(7);
    expect(callJson.result.structuredContent).toEqual({
      target: "prod",
      status: "deployed",
    });

    // 8. tools/call with McpResponse.stream (log + progress + final result)
    const streamRes = await rpcPost(
      endpoint,
      {
        id: 8,
        method: "tools/call",
        params: {
          name: "stream_deploy",
          arguments: { target: "staging" },
          _meta: { progressToken: "pt-42" },
        },
      },
      sessionHeaders
    );
    expect(streamRes.status).toBe(200);
    expect(streamRes.headers.get("content-type")).toContain("text/event-stream");
    const streamText = await streamRes.text();
    const frames = parseSseFrames(streamText);
    expect(frames.length).toBe(4);
    expect(frames[0].method).toBe("notifications/message");
    expect((frames[0].params as any).logger).toBe("ops");
    expect(frames[1].method).toBe("notifications/progress");
    expect((frames[1].params as any).progressToken).toBe("pt-42");
    expect((frames[1].params as any).progress).toBe(1);
    expect((frames[2].params as any).progress).toBe(2);
    expect(frames[3].id).toBe(8);
    expect((frames[3].result as any).structuredContent).toEqual({
      target: "staging",
      done: true,
    });

    // 9. resources/read with URI template capture
    const readRes = await rpcPost(
      endpoint,
      {
        id: 9,
        method: "resources/read",
        params: { uri: "logs://service/billing" },
      },
      sessionHeaders
    );
    const readJson = (await readRes.json()) as any;
    expect(readJson.result.contents[0]).toEqual({
      uri: "logs://service/billing",
      mimeType: "text/plain",
      text: "service=billing healthy\n",
    });

    // 10. resources/read binary blob
    const blobRes = await rpcPost(
      endpoint,
      {
        id: 10,
        method: "resources/read",
        params: { uri: "assets://logo.png" },
      },
      sessionHeaders
    );
    const blobJson = (await blobRes.json()) as any;
    expect(blobJson.result.contents[0].blob).toBe("iVBORw0KGgo=");

    // 11. prompts/get
    const promptRes = await rpcPost(
      endpoint,
      {
        id: 11,
        method: "prompts/get",
        params: { name: "incident_brief", arguments: { service: "payments" } },
      },
      sessionHeaders
    );
    const promptJson = (await promptRes.json()) as any;
    expect(promptJson.result.description).toBe("Incident triage prompt");
    expect(promptJson.result.messages[0].content.text).toBe("Triage payments");

    // 12. verify()
    expect(server.verify("mcp-deploy", 1)).toBe(1);
    expect(server.verify("mcp-deploy", { exactly: 1 })).toBe(1);

    // 13. DELETE session teardown -> subsequent call with dead session returns 404
    const delRes = await fetch(endpoint, {
      method: "DELETE",
      headers: sessionHeaders,
    });
    expect(delRes.status).toBe(200);

    const deadRes = await rpcPost(
      endpoint,
      {
        id: 12,
        method: "tools/call",
        params: { name: "deploy_service", arguments: { target: "prod" } },
      },
      sessionHeaders
    );
    expect(deadRes.status).toBe(404);
  });

  it("supports mcp.link() endpoint isolation, fall-through, once, times, and error/rpcError", async () => {
    const ops = mcp.link("https://mcp.ops.test/mcp");
    const analytics = mcp.link("https://mcp.analytics.test/mcp");

    const server = setupServer(
      ops.tool("status", () => McpResponse.text("ops-ok")),
      analytics.tool("status", () => McpResponse.text("analytics-ok")),
      ops.tool(
        "flaky",
        ({ arguments: args }) => {
          if (args.skip) return undefined; // fall through!
          return McpResponse.error("transient lock");
        },
        { once: true }
      ),
      ops.tool(
        "flaky",
        () => McpResponse.text("fallback-ok"),
        { times: 2, id: "flaky-fallback" }
      ),
      ops.method("custom/fail", () =>
        McpResponse.rpcError(-32099, "Custom RPC failure", { retry: false })
      )
    );
    activeServer = server;
    server.listen({ onUnhandledRequest: "error" });

    // Endpoint isolation
    const r1 = await rpcPost("https://mcp.ops.test/mcp", {
      id: 1,
      method: "tools/call",
      params: { name: "status", arguments: {} },
    });
    expect(((await r1.json()) as any).result.content[0].text).toBe("ops-ok");

    const r2 = await rpcPost("https://mcp.analytics.test/mcp", {
      id: 2,
      method: "tools/call",
      params: { name: "status", arguments: {} },
    });
    expect(((await r2.json()) as any).result.content[0].text).toBe(
      "analytics-ok"
    );

    // Fall-through (once handler skipped -> does NOT consume once!)
    const f1 = await rpcPost("https://mcp.ops.test/mcp", {
      id: 3,
      method: "tools/call",
      params: { name: "flaky", arguments: { skip: true } },
    });
    expect(((await f1.json()) as any).result.content[0].text).toBe("fallback-ok");

    // Now trigger the once handler -> returns isError: true and consumes once
    const f2 = await rpcPost("https://mcp.ops.test/mcp", {
      id: 4,
      method: "tools/call",
      params: { name: "flaky", arguments: {} },
    });
    const f2Json = (await f2.json()) as any;
    expect(f2Json.result.isError).toBe(true);
    expect(f2Json.result.content[0].text).toBe("transient lock");

    // Next call hits fallback (2nd of times: 2)
    const f3 = await rpcPost("https://mcp.ops.test/mcp", {
      id: 5,
      method: "tools/call",
      params: { name: "flaky", arguments: {} },
    });
    expect(((await f3.json()) as any).result.content[0].text).toBe("fallback-ok");
    expect(server.verify("flaky-fallback", 2)).toBe(2);

    // After times: 2 is exhausted, lifecycle catch-all returns -32602 Unknown tool
    const f4 = await rpcPost("https://mcp.ops.test/mcp", {
      id: 6,
      method: "tools/call",
      params: { name: "flaky", arguments: {} },
    });
    const f4Json = (await f4.json()) as any;
    expect(f4Json.error.code).toBe(-32602);

    // Custom JSON-RPC error
    const errRes = await rpcPost("https://mcp.ops.test/mcp", {
      id: 7,
      method: "custom/fail",
      params: {},
    });
    const errJson = (await errRes.json()) as any;
    expect(errJson.error).toEqual({
      code: -32099,
      message: "Custom RPC failure",
      data: { retry: false },
    });
  });
});

describe("MCP 2026-07-28", () => {
  const url = "https://mcp.example.com/mcp";

  function call(name: string, params: Record<string, unknown> = {}, meta = {}, headers = {}) {
    return rpcPost(
      url,
      {
        id: 1,
        method: "tools/call",
        params: {
          name,
          arguments: {},
          ...params,
          _meta: {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": { elicitation: {} },
            ...meta,
          },
        },
      },
      {
        "mcp-protocol-version": "2026-07-28",
        "mcp-method": "tools/call",
        "mcp-name": name,
        ...headers,
      }
    );
  }

  function start(...handlers: Parameters<typeof setupServer>) {
    activeServer = setupServer(...handlers);
    activeServer.listen();
  }

  it("answers without a session and says the result is complete", async () => {
    start(mcp.link(url).tool("status", () => McpResponse.text("fine")));
    const response = await call("status");
    expect(response.headers.get("mcp-session-id")).toBeNull();
    const { result } = await response.json();
    expect(result).toMatchObject({ resultType: "complete", content: [{ text: "fine" }] });
  });

  it("refuses a request whose headers contradict its body", async () => {
    start(mcp.link(url).tool("status", () => McpResponse.text("fine")));
    const response = await call("status", {}, {}, { "mcp-name": "other" });
    expect(response.status).toBe(400);
    expect((await response.json()).error.code).toBe(-32020);
  });

  it("discovers the tools that handlers provide", async () => {
    start(mcp.link(url).tool("status", () => McpResponse.text("fine")));
    const ask = async (method: string) => {
      const response = await rpcPost(
        url,
        {
          id: 1,
          method,
          params: {
            _meta: {
              "io.modelcontextprotocol/protocolVersion": "2026-07-28",
              "io.modelcontextprotocol/clientCapabilities": {},
            },
          },
        },
        { "mcp-protocol-version": "2026-07-28", "mcp-method": method }
      );
      return (await response.json()).result;
    };
    expect((await ask("server/discover")).supportedVersions).toContain("2026-07-28");
    expect((await ask("tools/list")).tools.map((t: { name: string }) => t.name)).toEqual(["status"]);
  });

  it("asks the client and is called again with the answer", async () => {
    start(
      mcp.link(url).tool("wipe", ({ rpcParams }) => {
        const answer = rpcParams.inputResponses?.sure;
        if (!answer) {
          return McpResponse.inputRequired(
            { sure: { method: "elicitation/create", params: { message: "Sure?" } } },
            "step-1"
          );
        }
        return McpResponse.text(`${rpcParams.requestState} ${answer.action}`);
      })
    );
    const first = (await (await call("wipe")).json()).result;
    expect(first.resultType).toBe("input_required");
    expect(first.inputRequests.sure.params.message).toBe("Sure?");
    const second = await call("wipe", {
      requestState: first.requestState,
      inputResponses: { sure: { action: "accept" } },
    });
    expect((await second.json()).result.content[0].text).toBe("step-1 accept");
  });

  it("streams logs only to a request that asks for them", async () => {
    start(
      mcp.link(url).tool("slow", () =>
        McpResponse.stream(async (stream) => {
          stream.log("debug", "detail");
          stream.log("error", "trouble");
          return McpResponse.text("done");
        })
      )
    );
    const quiet = parseSseFrames(await (await call("slow")).text());
    expect(quiet).toHaveLength(1);
    const meta = { "io.modelcontextprotocol/logLevel": "warning" };
    const asked = parseSseFrames(await (await call("slow", {}, meta)).text());
    expect(asked.map((f) => (f.params as { data?: string })?.data)).toEqual(["trouble", undefined]);
  });
});
