import { describe, it, expect } from "bun:test";
import { FerrimockInterceptor, http, HttpResponse, passthrough } from "ferrimock";
import { routePage, routeContext } from "../src/index.js";

interface MockRouteCall {
  continued: boolean;
  abortedWith?: string;
  fulfilledWith?: {
    status: number;
    headers: Record<string, string>;
    body: Buffer;
  };
  fetchedWith?: Record<string, unknown> | undefined;
}

function createMockRoute(opts: {
  url: string;
  method?: string;
  headers?: Record<string, string>;
  body?: string | Buffer;
  upstream?: {
    status: number;
    headers: Record<string, string>;
    body: string | Buffer;
  };
}) {
  const calls: MockRouteCall = { continued: false };
  const route = {
    request: () => ({
      url: () => opts.url,
      method: () => opts.method ?? "GET",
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
    fetch: async (fetchOpts?: Record<string, unknown>) => {
      calls.fetchedWith = fetchOpts;
      const up = opts.upstream ?? {
        status: 200,
        headers: { "content-type": "application/json" },
        body: "{}",
      };
      return {
        status: () => up.status,
        headers: () => up.headers,
        body: async () =>
          Buffer.isBuffer(up.body) ? up.body : Buffer.from(up.body),
      };
    },
  };
  return { route, calls };
}

function createMockPageOrContext() {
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

describe("@ferrimock/playwright routePage / routeContext", () => {
  it("handles full mock, network_error, passthrough, and unmatched via routePage", async () => {
    const interceptor = new FerrimockInterceptor();
    interceptor.useHandlers([
      http.get("/api/hello", () =>
        HttpResponse.json({ message: "hi" }, { status: 200 })
      ),
      http.get("/api/fail", () => HttpResponse.error()),
      http.get("/api/pass", () => passthrough()),
    ]);

    const page = createMockPageOrContext();
    await routePage(page, interceptor);

    // Full mock
    const r1 = createMockRoute({ url: "http://app.test/api/hello" });
    await page.dispatch(r1.route);
    expect(r1.calls.fulfilledWith?.status).toBe(200);
    expect(JSON.parse(r1.calls.fulfilledWith!.body.toString())).toEqual({
      message: "hi",
    });

    // Network error
    const r2 = createMockRoute({ url: "http://app.test/api/fail" });
    await page.dispatch(r2.route);
    expect(r2.calls.abortedWith).toBe("failed");

    // Passthrough -> route.continue()
    const r3 = createMockRoute({ url: "http://app.test/api/pass" });
    await page.dispatch(r3.route);
    expect(r3.calls.continued).toBe(true);

    // Unmatched -> route.continue()
    const r4 = createMockRoute({ url: "http://app.test/api/unknown" });
    await page.dispatch(r4.route);
    expect(r4.calls.continued).toBe(true);
  });

  it("executes full PatchUpstream pipeline (request transforms + route.fetch + applyUpstreamPatch + route.fulfill)", async () => {
    const interceptor = new FerrimockInterceptor();

    await interceptor.addMock({
      id: "patch-user-profile",
      match: {
        method: "POST",
        url: "/api/v1/users/:id",
      },
      delay: "15ms",
      request: {
        delay: "15ms",
        timeout: "5s",
        forward_to: "https://staging.example.com",
        rewrite_path: "/api/v2/users/{{ captures.id }}",
        headers: {
          add: { "x-proxied-by": "ferrimock" },
          remove: ["x-drop-me"],
        },
        query: {
          add: { debug: "true" },
          remove: ["secret"],
        },
        body: {
          jsonpath: {
            "$.injected": true,
          },
        },
      },
      patch: {
        jsonpath: {
          "$.role": "admin",
          "$.patchedFor": "{{ captures.id }}",
        },
        headers: {
          add: { "x-patched": "yes" },
          remove: ["x-upstream-secret"],
        },
      },
    });

    const context = createMockPageOrContext();
    await routeContext(context, interceptor);

    const { route, calls } = createMockRoute({
      url: "https://prod.example.com/api/v1/users/42?keep=1&secret=hidden",
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-keep": "yes",
        "x-drop-me": "bye",
      },
      body: JSON.stringify({ name: "Alice" }),
      upstream: {
        status: 200,
        headers: {
          "content-type": "application/json",
          "x-upstream-secret": "should-be-removed",
        },
        body: JSON.stringify({ id: 42, name: "Alice", role: "viewer" }),
      },
    });

    const start = Date.now();
    await context.dispatch(route);
    const elapsed = Date.now() - start;

    // Pre + post delays respected (15ms + 15ms = 30ms; allow timer jitter)
    expect(elapsed).toBeGreaterThanOrEqual(20);

    // route.fetch called with rewritten URL, patched headers, patched body, timeout
    expect(calls.fetchedWith).toBeDefined();
    expect(calls.fetchedWith!.url).toBe(
      "https://staging.example.com/api/v2/users/42?keep=1&debug=true"
    );
    expect(calls.fetchedWith!.timeout).toBe(5000);

    const sentHeaders = calls.fetchedWith!.headers as Record<string, string>;
    expect(sentHeaders["x-proxied-by"]).toBe("ferrimock");
    expect(sentHeaders["x-keep"]).toBe("yes");
    expect(sentHeaders["x-drop-me"]).toBeUndefined();
    expect(sentHeaders["host"]).toBe("staging.example.com");

    const sentBody = JSON.parse(
      (calls.fetchedWith!.postData as Buffer).toString()
    );
    expect(sentBody).toEqual({ name: "Alice", injected: true });

    // route.fulfill called with Rust-patched response
    expect(calls.fulfilledWith).toBeDefined();
    expect(calls.fulfilledWith!.status).toBe(200);
    expect(calls.fulfilledWith!.headers["x-patched"]).toBe("yes");
    expect(calls.fulfilledWith!.headers["x-mock-id"]).toBe("patch-user-profile");
    expect(calls.fulfilledWith!.headers["x-upstream-secret"]).toBeUndefined();

    const finalBody = JSON.parse(calls.fulfilledWith!.body.toString());
    expect(finalBody).toEqual({
      id: 42,
      name: "Alice",
      role: "admin",
      patchedFor: 42,
    });
  });

  it("rejects reusing an already-consumed patchHandleId", async () => {
    const interceptor = new FerrimockInterceptor();
    await interceptor.addMock({
      id: "patch-once",
      match: { method: "GET", url: "/api/item" },
      patch: {
        jsonpath: { "$.patched": true },
      },
    });

    const action = await interceptor.matchRequestAction("GET", "/api/item");
    expect(action?.kind).toBe("patch_upstream");
    if (action?.kind !== "patch_upstream") throw new Error("Expected patch_upstream");

    const first = interceptor.applyUpstreamPatch(
      action.patchHandleId,
      200,
      { "content-type": "application/json" },
      new TextEncoder().encode('{"patched":false}')
    );
    expect(JSON.parse(new TextDecoder().decode(first.body))).toEqual({
      patched: true,
    });

    expect(() =>
      interceptor.applyUpstreamPatch(
        action.patchHandleId,
        200,
        { "content-type": "application/json" },
        new TextEncoder().encode('{"patched":false}')
      )
    ).toThrow(/Unknown or already consumed patch handle/);
  });
});
