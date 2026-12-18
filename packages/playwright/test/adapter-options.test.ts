import { describe, it, expect, afterEach } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { FerrimockInterceptor, http, HttpResponse } from "ferrimock";
import {
  routePage,
  routeContext,
  createFixtures,
  ferrimockFixtures,
  type PlaywrightTestInfo,
} from "../src/index.js";

interface SpyRouteCalls {
  continued: boolean;
  abortedWith?: string;
  fulfilledWith?: {
    status: number;
    headers: Record<string, string>;
    body: Buffer;
  };
  allHeadersCalls: number;
  postDataCalls: number;
}

function createSpyRoute(opts: {
  url: string;
  method?: string;
  headers?: Record<string, string>;
  body?: string | Buffer;
}) {
  const calls: SpyRouteCalls = {
    continued: false,
    allHeadersCalls: 0,
    postDataCalls: 0,
  };
  const request = {
    url: () => opts.url,
    method: () => opts.method ?? "GET",
    allHeaders: async () => {
      calls.allHeadersCalls++;
      return opts.headers ?? {};
    },
    postDataBuffer: () => {
      calls.postDataCalls++;
      return opts.body === undefined
        ? null
        : Buffer.isBuffer(opts.body)
          ? opts.body
          : Buffer.from(opts.body);
    },
  };
  const route = {
    request: () => request,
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
  return { route, request, calls };
}

function createSpyTarget() {
  let registeredPattern: unknown = null;
  let handler: ((route: any) => Promise<void>) | null = null;
  return {
    get pattern() {
      return registeredPattern;
    },
    route: async (pattern: unknown, cb: (route: any) => Promise<void>) => {
      registeredPattern = pattern;
      handler = cb;
    },
    dispatch: async (route: any) => {
      if (!handler) throw new Error("No route handler registered");
      await handler(route);
    },
  };
}

function makeSampleHar(path: string, bodyObj: unknown): string {
  return JSON.stringify({
    log: {
      version: "1.2",
      creator: { name: "ferrimock-test", version: "1.0" },
      entries: [
        {
          startedDateTime: "2026-01-01T00:00:00.000Z",
          time: 12,
          request: {
            method: "GET",
            url: `https://app.test${path}`,
            httpVersion: "HTTP/1.1",
            cookies: [],
            headers: [],
            queryString: [],
            headersSize: -1,
            bodySize: 0,
          },
          response: {
            status: 200,
            statusText: "OK",
            httpVersion: "HTTP/1.1",
            cookies: [],
            headers: [{ name: "content-type", value: "application/json" }],
            content: {
              size: JSON.stringify(bodyObj).length,
              mimeType: "application/json",
              text: JSON.stringify(bodyObj),
            },
            redirectURL: "",
            headersSize: -1,
            bodySize: JSON.stringify(bodyObj).length,
          },
          cache: {},
          timings: { send: 1, wait: 10, receive: 1 },
        },
      ],
    },
  });
}

const tempDirs: string[] = [];
function makeTempDir(): string {
  const dir = mkdtempSync(join(tmpdir(), "ferrimock-pw-test-"));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    rmSync(dir, { recursive: true, force: true });
  }
});

describe("@ferrimock/playwright url filter option", () => {
  it("string glob skips request.allHeaders() for static assets and routes matching API requests", async () => {
    const interceptor = new FerrimockInterceptor();
    interceptor.useHandlers([
      http.get("/api/users", () => HttpResponse.json({ users: ["alice"] })),
    ]);

    const page = createSpyTarget();
    await routePage(page, interceptor, { url: "**/api/**" });

    // Passed straight to Playwright's native route pattern as well
    expect(page.pattern).toBe("**/api/**");

    // Static assets must bypass BEFORE request.allHeaders()
    for (const assetUrl of [
      "https://app.test/assets/logo.png",
      "https://app.test/static/bundle.js",
      "https://app.test/styles/main.css",
      "https://app.test/fonts/inter.woff2",
    ]) {
      const asset = createSpyRoute({ url: assetUrl });
      await page.dispatch(asset.route);
      expect(asset.calls.continued).toBe(true);
      expect(asset.calls.allHeadersCalls).toBe(0);
      expect(asset.calls.postDataCalls).toBe(0);
      expect(asset.calls.fulfilledWith).toBeUndefined();
    }

    // Matching API URL enters the engine and returns mocked response
    const api = createSpyRoute({ url: "https://app.test/api/users" });
    await page.dispatch(api.route);
    expect(api.calls.allHeadersCalls).toBe(1);
    expect(api.calls.fulfilledWith?.status).toBe(200);
    expect(JSON.parse(api.calls.fulfilledWith!.body.toString())).toEqual({
      users: ["alice"],
    });
  });

  it("supports leading-slash glob paths like '/api/**'", async () => {
    const interceptor = new FerrimockInterceptor();
    interceptor.useHandlers([
      http.get("/api/ping", () => HttpResponse.json({ pong: true })),
    ]);

    const page = createSpyTarget();
    await routePage(page, interceptor, { url: "/api/**" });

    const asset = createSpyRoute({ url: "https://app.test/favicon.ico" });
    await page.dispatch(asset.route);
    expect(asset.calls.continued).toBe(true);
    expect(asset.calls.allHeadersCalls).toBe(0);

    const api = createSpyRoute({ url: "https://app.test/api/ping?verbose=1" });
    await page.dispatch(api.route);
    expect(api.calls.allHeadersCalls).toBe(1);
    expect(JSON.parse(api.calls.fulfilledWith!.body.toString())).toEqual({
      pong: true,
    });
  });

  it("RegExp url filter (including stateful /g flag) skips request.allHeaders() on misses", async () => {
    const interceptor = new FerrimockInterceptor();
    interceptor.useHandlers([
      http.get("/v2/items", () => HttpResponse.json({ count: 3 })),
    ]);

    const context = createSpyTarget();
    const re = /\/v2\//g;
    await routeContext(context, interceptor, { url: re });
    expect(context.pattern).toBe(re);

    const css = createSpyRoute({ url: "https://app.test/app.css" });
    await context.dispatch(css.route);
    expect(css.calls.continued).toBe(true);
    expect(css.calls.allHeadersCalls).toBe(0);

    // Dispatch twice to verify stateful /g lastIndex does not flake
    for (let i = 0; i < 2; i++) {
      const hit = createSpyRoute({ url: "https://app.test/v2/items" });
      await context.dispatch(hit.route);
      expect(hit.calls.allHeadersCalls).toBe(1);
      expect(JSON.parse(hit.calls.fulfilledWith!.body.toString())).toEqual({
        count: 3,
      });
    }
  });

  it("predicate (url: URL) => boolean skips request.allHeaders() on misses", async () => {
    const interceptor = new FerrimockInterceptor();
    interceptor.useHandlers([
      http.get("/graphql", () => HttpResponse.json({ data: { ok: true } })),
    ]);

    const seenUrls: URL[] = [];
    const predicate = (url: URL) => {
      seenUrls.push(url);
      return url.pathname === "/graphql";
    };

    const page = createSpyTarget();
    await routePage(page, interceptor, { url: predicate });
    expect(page.pattern).toBe(predicate);

    const img = createSpyRoute({ url: "https://app.test/hero.png" });
    await page.dispatch(img.route);
    expect(img.calls.continued).toBe(true);
    expect(img.calls.allHeadersCalls).toBe(0);

    const gql = createSpyRoute({ url: "https://app.test/graphql" });
    await page.dispatch(gql.route);
    expect(gql.calls.allHeadersCalls).toBe(1);
    expect(JSON.parse(gql.calls.fulfilledWith!.body.toString())).toEqual({
      data: { ok: true },
    });

    expect(seenUrls).toHaveLength(2);
    expect(seenUrls[0]).toBeInstanceOf(URL);
    expect(seenUrls[1].pathname).toBe("/graphql");
  });
});

describe("@ferrimock/playwright onUnhandledRequest option", () => {
  it("defaults to 'bypass' and continues silently", async () => {
    const interceptor = new FerrimockInterceptor();
    const page = createSpyTarget();
    await routePage(page, interceptor);

    const warnings: unknown[][] = [];
    const origWarn = console.warn;
    console.warn = (...args: unknown[]) => warnings.push(args);
    try {
      const r = createSpyRoute({ url: "https://app.test/api/missing" });
      await page.dispatch(r.route);
      expect(r.calls.continued).toBe(true);
      expect(r.calls.abortedWith).toBeUndefined();
      expect(warnings).toHaveLength(0);
    } finally {
      console.warn = origWarn;
    }
  });

  it("'bypass' continues silently", async () => {
    const interceptor = new FerrimockInterceptor();
    const page = createSpyTarget();
    await routePage(page, interceptor, { onUnhandledRequest: "bypass" });

    const r = createSpyRoute({ url: "https://app.test/api/missing" });
    await page.dispatch(r.route);
    expect(r.calls.continued).toBe(true);
    expect(r.calls.abortedWith).toBeUndefined();
  });

  it("'warn' logs [ferrimock/playwright] Unhandled request and continues", async () => {
    const interceptor = new FerrimockInterceptor();
    const page = createSpyTarget();
    await routePage(page, interceptor, { onUnhandledRequest: "warn" });

    const warnings: string[] = [];
    const origWarn = console.warn;
    console.warn = (...args: unknown[]) => warnings.push(args.map(String).join(" "));
    try {
      const r = createSpyRoute({
        method: "POST",
        url: "https://app.test/api/orders",
      });
      await page.dispatch(r.route);
      expect(r.calls.continued).toBe(true);
      expect(warnings).toEqual([
        "[ferrimock/playwright] Unhandled request: POST https://app.test/api/orders",
      ]);
    } finally {
      console.warn = origWarn;
    }
  });

  it("'error' aborts with 'failed' and throws explicit unhandled-request error", async () => {
    const interceptor = new FerrimockInterceptor();
    const page = createSpyTarget();
    await routePage(page, interceptor, {
      url: "**/api/**",
      onUnhandledRequest: "error",
    });

    // Non-matching static asset bypasses cleanly without error
    const asset = createSpyRoute({ url: "https://app.test/logo.svg" });
    await page.dispatch(asset.route);
    expect(asset.calls.continued).toBe(true);
    expect(asset.calls.allHeadersCalls).toBe(0);

    // Matching API URL without a mock aborts and throws
    const missing = createSpyRoute({
      method: "DELETE",
      url: "https://app.test/api/items/99",
    });
    await expect(page.dispatch(missing.route)).rejects.toThrow(
      "[ferrimock/playwright] Unhandled request: DELETE https://app.test/api/items/99"
    );
    expect(missing.calls.abortedWith).toBe("failed");
    expect(missing.calls.continued).toBe(false);
  });

  it("custom function callback receives Playwright Request and continues by default", async () => {
    const interceptor = new FerrimockInterceptor();
    const captured: Array<{ method: string; url: string }> = [];

    const page = createSpyTarget();
    await routePage(page, interceptor, {
      onUnhandledRequest: (req) => {
        captured.push({ method: req.method(), url: req.url() });
      },
    });

    const r = createSpyRoute({
      method: "PUT",
      url: "https://app.test/api/profile",
    });
    await page.dispatch(r.route);
    expect(r.calls.continued).toBe(true);
    expect(captured).toEqual([
      { method: "PUT", url: "https://app.test/api/profile" },
    ]);
  });

  it("custom function callback supports print.warning() and print.error()", async () => {
    const interceptor = new FerrimockInterceptor();
    const warnings: string[] = [];
    const origWarn = console.warn;
    console.warn = (...args: unknown[]) => warnings.push(args.map(String).join(" "));

    try {
      const page = createSpyTarget();
      await routePage(page, interceptor, {
        onUnhandledRequest: (req, print) => {
          if (req.url().includes("/strict")) {
            print.error();
          } else {
            print.warning();
          }
        },
      });

      const soft = createSpyRoute({ url: "https://app.test/api/soft" });
      await page.dispatch(soft.route);
      expect(soft.calls.continued).toBe(true);
      expect(warnings).toEqual([
        "[ferrimock/playwright] Unhandled request: GET https://app.test/api/soft",
      ]);

      const strict = createSpyRoute({ url: "https://app.test/api/strict" });
      await expect(page.dispatch(strict.route)).rejects.toThrow(
        "[ferrimock/playwright] Unhandled request: GET https://app.test/api/strict"
      );
      expect(strict.calls.abortedWith).toBe("failed");
    } finally {
      console.warn = origWarn;
    }
  });
});

describe("@ferrimock/playwright createFixtures / ferrimockFixtures", () => {
  it("exports createFixtures as an alias for ferrimockFixtures", () => {
    expect(createFixtures).toBe(ferrimockFixtures);
  });

  it("supports sync dynamic mockFiles(testInfo) loading per-test HAR files", async () => {
    const dir = makeTempDir();
    const harPath = join(dir, "checkout-loads-cart.har");
    writeFileSync(harPath, makeSampleHar("/api/cart", { items: ["book"], total: 25 }));

    const fixtures = createFixtures({
      mockFiles: (testInfo) => [
        join(dir, `${testInfo.titlePath.join("-")}.har`),
      ],
      url: "**/api/**",
    });

    const testInfo: PlaywrightTestInfo = {
      title: "loads-cart",
      titlePath: ["checkout", "loads-cart"],
      file: "checkout.spec.ts",
    };

    const [mocksFn] = fixtures.mocks;
    const [pageFn] = fixtures.page;

    await mocksFn(
      {},
      async (mocks: FerrimockInterceptor) => {
        const page = createSpyTarget();
        await pageFn({ page, mocks }, async () => {
          const cart = createSpyRoute({ url: "https://app.test/api/cart" });
          await page.dispatch(cart.route);
          expect(cart.calls.fulfilledWith?.status).toBe(200);
          expect(JSON.parse(cart.calls.fulfilledWith!.body.toString())).toEqual({
            items: ["book"],
            total: 25,
          });
        });
      },
      testInfo
    );
  });

  it("supports async dynamic mockFiles(testInfo) combined with mocksDir", async () => {
    const dir = makeTempDir();
    const sharedDir = join(dir, "shared");
    const harsDir = join(dir, "hars");
    const { mkdirSync } = await import("node:fs");
    mkdirSync(sharedDir, { recursive: true });
    mkdirSync(harsDir, { recursive: true });

    // Shared declarative mock in mocksDir
    writeFileSync(
      join(sharedDir, "health.json"),
      JSON.stringify({
        mocks: [
          {
            id: "shared-health",
            match: { method: "GET", url: "/api/health" },
            response: {
              status: 200,
              headers: { "content-type": "application/json" },
              body: JSON.stringify({ status: "ok" }),
            },
          },
        ],
      })
    );
    // Per-test HAR mock
    writeFileSync(
      join(harsDir, "dashboard-shows-metrics.har"),
      makeSampleHar("/api/metrics", { activeUsers: 42 })
    );

    const fixtures = createFixtures({
      mocksDir: sharedDir,
      mockFiles: async (testInfo) => {
        await Promise.resolve();
        return [join(harsDir, `${testInfo.titlePath.join("-")}.har`)];
      },
    });

    const testInfo: PlaywrightTestInfo = {
      title: "shows-metrics",
      titlePath: ["dashboard", "shows-metrics"],
      file: "dashboard.spec.ts",
    };

    const [mocksFn] = fixtures.mocks;
    const [pageFn] = fixtures.page;

    await mocksFn(
      {},
      async (mocks: FerrimockInterceptor) => {
        const page = createSpyTarget();
        await pageFn({ page, mocks }, async () => {
          const health = createSpyRoute({ url: "https://app.test/api/health" });
          await page.dispatch(health.route);
          expect(
            JSON.parse(health.calls.fulfilledWith!.body.toString())
          ).toEqual({ status: "ok" });

          const metrics = createSpyRoute({ url: "https://app.test/api/metrics" });
          await page.dispatch(metrics.route);
          expect(
            JSON.parse(metrics.calls.fulfilledWith!.body.toString())
          ).toEqual({ activeUsers: 42 });
        });
      },
      testInfo
    );
  });

  it("does not crash when a test has no HAR yet (missing dynamic file or omitted mocksDir)", async () => {
    const dir = makeTempDir();
    const fixtures = createFixtures({
      mockFiles: (testInfo) => [
        join(dir, `${testInfo.titlePath.join("-")}.har`),
      ],
    });

    const testInfo: PlaywrightTestInfo = {
      title: "brand-new-test",
      titlePath: ["suite", "brand-new-test"],
      file: "suite.spec.ts",
    };

    const [mocksFn] = fixtures.mocks;
    let ran = false;
    await mocksFn(
      {},
      async (mocks: FerrimockInterceptor) => {
        ran = true;
        expect(mocks.listHandlers()).toEqual([]);
      },
      testInfo
    );
    expect(ran).toBe(true);
  });

  it("surfaces unhandled request errors on fixture teardown when onUnhandledRequest is 'error'", async () => {
    const fixtures = createFixtures({
      scope: "context",
      url: "**/api/**",
      onUnhandledRequest: "error",
    });

    const [mocksFn] = fixtures.mocks;
    const [contextFn] = fixtures.context;

    await expect(
      mocksFn(
        {},
        async (mocks: FerrimockInterceptor) => {
          const context = createSpyTarget();
          await contextFn({ context, mocks }, async () => {
            // Static asset filtered out -> no error
            const img = createSpyRoute({ url: "https://app.test/pic.png" });
            await context.dispatch(img.route);
            expect(img.calls.allHeadersCalls).toBe(0);

            // Unhandled API request -> aborted + collected for teardown
            const missing = createSpyRoute({
              url: "https://app.test/api/unmocked",
            });
            try {
              await context.dispatch(missing.route);
            } catch {
              // Simulate Playwright swallowing route handler rejection
            }
            expect(missing.calls.abortedWith).toBe("failed");
          });
        },
        { title: "strict", titlePath: ["strict"], file: "strict.spec.ts" }
      )
    ).rejects.toThrow(
      "[ferrimock/playwright] Unhandled request: GET https://app.test/api/unmocked"
    );
  });
});
