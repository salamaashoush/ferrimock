/**
 * @ferrimock/playwright -- Playwright adapter for ferrimock.
 *
 * Provides:
 * - routePage(page, interceptor) -- wire into page.route()
 * - routeContext(context, interceptor) -- wire into context.route()
 * - ferrimockFixtures() -- Playwright test fixtures for automatic setup
 *
 * Usage:
 * ```ts
 * import { test as base } from '@playwright/test'
 * import { ferrimockFixtures } from '@ferrimock/playwright'
 *
 * export const test = base.extend(ferrimockFixtures({ mocksDir: './mocks' }))
 *
 * test('user page', async ({ page, mocks }) => {
 *   await page.goto('http://localhost:3000')
 * })
 * ```
 */

import { FerrimockInterceptor, type MatchedAction } from "ferrimock";

let playwrightWsCounter = 0;

// ===== Route helpers =====

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function computeUpstreamUrl(
  originalUrl: string,
  action: Extract<MatchedAction, { kind: "patch_upstream" }>
): string {
  const url = new URL(originalUrl);
  if (action.forwardTo) {
    const forward = new URL(action.forwardTo);
    url.protocol = forward.protocol;
    url.username = forward.username;
    url.password = forward.password;
    url.hostname = forward.hostname;
    url.port = forward.port;
    if (!action.rewritePath && forward.pathname && forward.pathname !== "/") {
      const base = forward.pathname.endsWith("/")
        ? forward.pathname.slice(0, -1)
        : forward.pathname;
      url.pathname = `${base}${url.pathname}`;
    }
  }
  if (action.rewritePath !== undefined) {
    url.pathname = action.rewritePath;
  }
  if (action.patchedRequestQuery !== undefined) {
    url.search = action.patchedRequestQuery
      ? `?${action.patchedRequestQuery}`
      : "";
  }
  return url.toString();
}

async function handlePlaywrightRoute(
  route: any,
  interceptor: FerrimockInterceptor
): Promise<void> {
  const request = route.request();
  const originalUrl: string = request.url();
  const url = new URL(originalUrl);
  const method: string = request.method();
  const path = url.pathname;
  const query = url.search ? url.search.slice(1) : undefined;

  const allHeaders = await request.allHeaders();
  const headers: Record<string, string> = {};
  for (const [k, v] of Object.entries(allHeaders)) {
    headers[k.toLowerCase()] = String(v);
  }
  if (!headers.host) {
    headers.host = url.host;
  }

  let body: Uint8Array | undefined;
  try {
    body = request.postDataBuffer() ?? undefined;
  } catch {}

  const action = await interceptor.matchRequestAction(
    method,
    path,
    query,
    headers,
    body,
    undefined,
    url.host
  );

  if (!action) {
    await route.continue();
    return;
  }

  if (action.kind === "network_error") {
    await route.abort("failed");
    return;
  }

  if (action.kind === "full") {
    await route.fulfill({
      status: action.status,
      headers: action.headers,
      body: Buffer.from(action.body),
    });
    return;
  }

  // action.kind === "patch_upstream"
  if (action.preDelayMs && action.preDelayMs > 0) {
    await sleep(action.preDelayMs);
  }

  const targetUrl = computeUpstreamUrl(originalUrl, action);
  const fetchOptions: Record<string, unknown> = {};
  if (targetUrl !== originalUrl) {
    fetchOptions.url = targetUrl;
  }
  if (action.patchedRequestHeaders !== undefined) {
    const reqHeaders = { ...action.patchedRequestHeaders };
    if (action.forwardTo) {
      reqHeaders.host = new URL(targetUrl).host;
    }
    fetchOptions.headers = reqHeaders;
  }
  if (action.patchedRequestBody !== undefined) {
    fetchOptions.postData = Buffer.from(action.patchedRequestBody);
  }
  if (action.timeoutMs !== undefined) {
    fetchOptions.timeout = action.timeoutMs;
  }

  const upstream = await route.fetch(
    Object.keys(fetchOptions).length > 0 ? fetchOptions : undefined
  );
  const upstreamBody = new Uint8Array(await upstream.body());
  const upstreamHeaders: Record<string, string> = {};
  for (const [k, v] of Object.entries(
    (upstream.headers() as Record<string, string>) ?? {}
  )) {
    upstreamHeaders[k.toLowerCase()] = String(v);
  }

  const patched = interceptor.applyUpstreamPatch(
    action.patchHandleId,
    upstream.status(),
    upstreamHeaders,
    upstreamBody
  );

  if (action.postDelayMs && action.postDelayMs > 0) {
    await sleep(action.postDelayMs);
  }

  await route.fulfill({
    status: patched.status,
    headers: patched.headers,
    body: Buffer.from(patched.body),
  });
}

/**
 * Wire ferrimock into a Playwright Page via page.route().
 * All matching requests are mocked at the browser level.
 */
export async function routePage(
  page: any,
  interceptor: FerrimockInterceptor
): Promise<void> {
  await page.route("**/*", async (route: any) => {
    await handlePlaywrightRoute(route, interceptor);
  });
}

/**
 * Wire ferrimock into a Playwright BrowserContext via context.route().
 * All matching requests for all pages in the context are mocked.
 */
export async function routeContext(
  context: any,
  interceptor: FerrimockInterceptor
): Promise<void> {
  await context.route("**/*", async (route: any) => {
    await handlePlaywrightRoute(route, interceptor);
  });
}

/**
 * Wire ferrimock's `ws.link` handlers into a Playwright BrowserContext via
 * context.routeWebSocket() (supported in Playwright >= 1.48).
 */
export async function routeWebSocketContext(
  context: any,
  interceptor: FerrimockInterceptor
): Promise<void> {
  if (typeof context.routeWebSocket === "function") {
    await routeWebSocketPage(context, interceptor);
  }
}

/**
 * Wire ferrimock's `ws.link` handlers into Playwright via
 * page.routeWebSocket(). Matched connections get MSW-shaped
 * `{ client, server, params }` objects built over Playwright's
 * WebSocketRoute; unmatched connections pass through to the real
 * server.
 *
 * Forwarding mirrors the Node lane: after `server.connect()`, client
 * frames flow to the real server and server frames to the page unless a
 * `message` listener calls `event.preventDefault()`.
 */
export async function routeWebSocketPage(
  page: any,
  interceptor: FerrimockInterceptor
): Promise<void> {
  await page.routeWebSocket("**/*", (wsRoute: any) => {
    const url = new URL(wsRoute.url());
    const handlers = interceptor.wsRegistry
      .all()
      .filter((handler) => handler.parse(url).matches);

    if (handlers.length === 0) {
      wsRoute.connectToServer();
      return;
    }

    type Listener = (event: any) => void;
    const clientListeners = new Map<string, Listener[]>();
    const serverListeners = new Map<string, Listener[]>();
    let serverRoute: any = null;

    const makeEvent = (type: string, data?: unknown) => {
      const event: any = {
        type,
        data,
        defaultPrevented: false,
        preventDefault() {
          event.defaultPrevented = true;
        },
        stopPropagation() {},
        stopImmediatePropagation() {},
      };
      return event;
    };

    const dispatch = (
      listeners: Map<string, Listener[]>,
      type: string,
      data?: unknown
    ) => {
      const event = makeEvent(type, data);
      for (const listener of listeners.get(type) ?? []) {
        listener(event);
      }
      return event.defaultPrevented;
    };

    wsRoute.onMessage((message: unknown) => {
      const prevented = dispatch(clientListeners, "message", message);
      if (!prevented && serverRoute) {
        serverRoute.send(message);
      }
    });
    wsRoute.onClose((code?: number, reason?: string) => {
      const event = makeEvent("close");
      event.code = code;
      event.reason = reason;
      for (const listener of clientListeners.get("close") ?? []) {
        listener(event);
      }
    });

    const client = {
      id: `pw-ws:${(playwrightWsCounter++).toString(16)}`,
      url,
      send(data: unknown) {
        wsRoute.send(data);
      },
      close(code?: number, reason?: string) {
        wsRoute.close({ code, reason });
      },
      addEventListener(type: string, listener: Listener) {
        const list = clientListeners.get(type) ?? [];
        list.push(listener);
        clientListeners.set(type, list);
      },
      removeEventListener(type: string, listener: Listener) {
        const list = clientListeners.get(type) ?? [];
        clientListeners.set(
          type,
          list.filter((entry) => entry !== listener)
        );
      },
    };

    const server = {
      connect() {
        if (serverRoute) return;
        serverRoute = wsRoute.connectToServer();
        serverRoute.onMessage((message: unknown) => {
          const prevented = dispatch(serverListeners, "message", message);
          if (!prevented) {
            wsRoute.send(message);
          }
        });
        serverRoute.onClose((code?: number, reason?: string) => {
          const prevented = dispatch(serverListeners, "close");
          if (!prevented) {
            wsRoute.close({ code, reason });
          }
        });
        dispatch(serverListeners, "open");
      },
      send(data: unknown) {
        serverRoute?.send(data);
      },
      close() {
        serverRoute?.close();
      },
      addEventListener(type: string, listener: Listener) {
        const list = serverListeners.get(type) ?? [];
        list.push(listener);
        serverListeners.set(type, list);
      },
      removeEventListener(type: string, listener: Listener) {
        const list = serverListeners.get(type) ?? [];
        serverListeners.set(
          type,
          list.filter((entry) => entry !== listener)
        );
      },
    };

    for (const handler of handlers) {
      handler.run({ client, server, info: { protocols: undefined } } as any);
    }
  });
}

// ===== Fixtures =====

export type FerrimockFixtureOptions = {
  /** Directory containing mock files (YAML/JSON/HAR/TS) */
  mocksDir?: string;
  /** Additional mock files to load */
  mockFiles?: string[];
  /** Where to intercept: 'page' (default) or 'context' */
  scope?: "page" | "context";
};

export type FerrimockFixtures = {
  mocks: FerrimockInterceptor;
};

/**
 * Create Playwright fixtures that wire ferrimock into every test.
 *
 * ```ts
 * import { test as base } from '@playwright/test'
 * import { ferrimockFixtures } from '@ferrimock/playwright'
 *
 * export const test = base.extend(ferrimockFixtures({ mocksDir: './mocks' }))
 * ```
 */
export function ferrimockFixtures(options: FerrimockFixtureOptions = {}) {
  const { mocksDir, mockFiles = [], scope = "page" } = options;

  return {
    mocks: [
      async ({}, use: any) => {
        const interceptor = new FerrimockInterceptor();

        if (mocksDir) {
          await interceptor.loadMocks(mocksDir);
        }

        for (const file of mockFiles) {
          await interceptor.loadMockFile(file);
        }

        await use(interceptor);
      },
      { scope: "test" as const },
    ],

    page: [
      async (
        { page, mocks }: { page: any; mocks: FerrimockInterceptor },
        use: any
      ) => {
        if (scope === "page") {
          await routePage(page, mocks);
          await routeWebSocketPage(page, mocks);
        }
        await use(page);
      },
      { auto: true },
    ],

    context: [
      async (
        { context, mocks }: { context: any; mocks: FerrimockInterceptor },
        use: any
      ) => {
        if (scope === "context") {
          await routeContext(context, mocks);
          await routeWebSocketContext(context, mocks);
        }
        await use(context);
      },
      { auto: true },
    ],
  } as any;
}
