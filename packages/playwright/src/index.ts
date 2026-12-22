/**
 * @ferrimock/playwright -- Playwright adapter for ferrimock.
 *
 * Provides:
 * - routePage(page, interceptor, options) -- wire into page.route()
 * - routeContext(context, interceptor, options) -- wire into context.route()
 * - ferrimockFixtures() / createFixtures() -- Playwright test fixtures for automatic setup
 *
 * Usage:
 * ```ts
 * import { test as base } from '@playwright/test'
 * import { createFixtures } from '@ferrimock/playwright'
 *
 * export const test = base.extend(createFixtures({ mocksDir: './mocks' }))
 *
 * test('user page', async ({ page, mocks }) => {
 *   await page.goto('http://localhost:3000')
 * })
 * ```
 */

import type {
  Fixtures,
  PlaywrightTestArgs,
  PlaywrightTestOptions,
  PlaywrightWorkerArgs,
  PlaywrightWorkerOptions,
} from "@playwright/test";
import { existsSync } from "node:fs";
import { FerrimockInterceptor, type MatchedAction } from "ferrimock";

let playwrightWsCounter = 0;

// ===== Types =====

/**
 * URL filter matching Playwright's `routeFromHAR` / `page.route` semantics:
 * - `string`: glob pattern (e.g. `"/api/**"`, `"https://api.example.com/*"`, or a double-star glob)
 * - `RegExp`: tested against the full request URL string
 * - `(url: URL) => boolean`: predicate receiving the parsed `URL`
 */
export type RouteUrlMatcher = string | RegExp | ((url: URL) => boolean);

/** Helpers passed as the second argument to custom `onUnhandledRequest` callbacks. */
export interface PlaywrightUnhandledRequestPrint {
  warning(): void;
  error(): void;
}

/**
 * Strategy for requests that pass the `url` filter but do not match any mock.
 * Matches MSW and `ferrimock`'s `setupServer` semantics, defaulting to `"bypass"`.
 */
export type PlaywrightUnhandledRequestStrategy =
  | "bypass"
  | "warn"
  | "error"
  | ((
      request: any,
      print: PlaywrightUnhandledRequestPrint
    ) => void | Promise<void>);

/** Options for {@link routePage} and {@link routeContext}. */
export interface RouteOptions {
  /**
   * Only intercept requests whose URL matches this glob, RegExp, or predicate.
   * Non-matching requests immediately call `route.continue()` before calling
   * `request.allHeaders()` or touching the Rust mock engine.
   */
  url?: RouteUrlMatcher;
  /**
   * How to handle requests that pass the `url` filter without matching a mock:
   * - `"bypass"` (default): continue to the real network silently.
   * - `"warn"`: log `[ferrimock/playwright] Unhandled request: METHOD URL` and continue.
   * - `"error"`: abort the route (`route.abort("failed")`) and throw an error.
   * - `(request, print) => void`: custom handler invoked with the Playwright `Request`;
   *   continues unless `print.error()` is called or the callback throws.
   */
  onUnhandledRequest?: PlaywrightUnhandledRequestStrategy;
}

/** Minimal structural type matching Playwright's `TestInfo`. */
export interface PlaywrightTestInfo {
  title: string;
  titlePath: string[];
  file: string;
  [key: string]: unknown;
}

// ===== URL filter helpers =====

function globToRegExp(glob: string): RegExp {
  let regex = "^";
  let inGroup = false;
  for (let i = 0; i < glob.length; i++) {
    const ch = glob[i];
    if (ch === "\\") {
      if (i + 1 < glob.length) {
        regex += `\\${glob[++i]}`;
      } else {
        regex += "\\\\";
      }
      continue;
    }
    if (
      ch === "/" &&
      glob.slice(i, i + 3) === "/**" &&
      (i + 3 === glob.length || glob[i + 3] === "/")
    ) {
      regex += "(?:/.*)?";
      i += 2;
      continue;
    }
    if (ch === "*" && glob[i + 1] === "*") {
      if (glob[i + 2] === "/") {
        regex += "(?:.*/)?";
        i += 2;
      } else {
        regex += ".*";
        i += 1;
      }
      continue;
    }
    if (ch === "*") {
      regex += "[^/]*";
      continue;
    }
    if (ch === "?") {
      regex += ".";
      continue;
    }
    if (ch === "{") {
      inGroup = true;
      regex += "(?:";
      continue;
    }
    if (ch === "}" && inGroup) {
      inGroup = false;
      regex += ")";
      continue;
    }
    if (ch === "," && inGroup) {
      regex += "|";
      continue;
    }
    if ("^$.+()[]|".includes(ch)) {
      regex += `\\${ch}`;
    } else {
      regex += ch;
    }
  }
  regex += "$";
  return new RegExp(regex);
}

type CompiledUrlFilter = (originalUrl: string, parsedUrl: URL) => boolean;

function compileUrlFilter(filter?: RouteUrlMatcher): CompiledUrlFilter | null {
  if (filter === undefined) {
    return null;
  }
  if (typeof filter === "function") {
    return (_originalUrl, parsedUrl) => Boolean(filter(parsedUrl));
  }
  if (filter instanceof RegExp) {
    return (originalUrl) => {
      if (filter.global || filter.sticky) {
        filter.lastIndex = 0;
      }
      return filter.test(originalUrl);
    };
  }
  const re = globToRegExp(filter);
  if (filter.startsWith("/")) {
    return (_originalUrl, parsedUrl) =>
      re.test(parsedUrl.pathname) ||
      re.test(`${parsedUrl.pathname}${parsedUrl.search}`);
  }
  return (originalUrl) => re.test(originalUrl);
}

function resolvePlaywrightRoutePattern(
  filter?: RouteUrlMatcher
): RouteUrlMatcher {
  if (filter === undefined) {
    return "**/*";
  }
  if (typeof filter === "string" && filter.startsWith("/")) {
    return "**/*";
  }
  return filter;
}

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

async function handleUnhandledPlaywrightRoute(
  route: any,
  request: any,
  method: string,
  originalUrl: string,
  strategy: PlaywrightUnhandledRequestStrategy,
  errorCollector?: Error[]
): Promise<void> {
  if (strategy === "bypass") {
    await route.continue();
    return;
  }

  const msg = `[ferrimock/playwright] Unhandled request: ${method} ${originalUrl}`;

  if (strategy === "warn") {
    console.warn(msg);
    await route.continue();
    return;
  }

  if (strategy === "error") {
    const err = new Error(msg);
    errorCollector?.push(err);
    await route.abort("failed");
    throw err;
  }

  if (typeof strategy === "function") {
    try {
      await strategy(request, {
        warning() {
          console.warn(msg);
        },
        error() {
          throw new Error(msg);
        },
      });
    } catch (err) {
      const error = err instanceof Error ? err : new Error(String(err));
      errorCollector?.push(error);
      await route.abort("failed");
      throw error;
    }
    await route.continue();
    return;
  }

  await route.continue();
}

async function handlePlaywrightRoute(
  route: any,
  interceptor: FerrimockInterceptor,
  compiledUrlFilter: CompiledUrlFilter | null,
  onUnhandledRequest: PlaywrightUnhandledRequestStrategy,
  errorCollector?: Error[]
): Promise<void> {
  const request = route.request();
  const originalUrl: string = request.url();
  const url = new URL(originalUrl);

  // Filter non-matching URLs BEFORE reading headers or invoking the Rust engine.
  if (compiledUrlFilter && !compiledUrlFilter(originalUrl, url)) {
    await route.continue();
    return;
  }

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
    await handleUnhandledPlaywrightRoute(
      route,
      request,
      method,
      originalUrl,
      onUnhandledRequest,
      errorCollector
    );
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

async function routeTarget(
  target: any,
  interceptor: FerrimockInterceptor,
  options?: RouteOptions,
  errorCollector?: Error[]
): Promise<void> {
  const routePattern = resolvePlaywrightRoutePattern(options?.url);
  const compiledUrlFilter = compileUrlFilter(options?.url);
  const onUnhandledRequest = options?.onUnhandledRequest ?? "bypass";

  await target.route(routePattern, async (route: any) => {
    await handlePlaywrightRoute(
      route,
      interceptor,
      compiledUrlFilter,
      onUnhandledRequest,
      errorCollector
    );
  });
}

/**
 * Wire ferrimock into a Playwright Page via page.route().
 * All matching requests are mocked at the browser level.
 */
export async function routePage(
  page: any,
  interceptor: FerrimockInterceptor,
  options?: RouteOptions
): Promise<void> {
  await routeTarget(page, interceptor, options);
}

/**
 * Wire ferrimock into a Playwright BrowserContext via context.route().
 * All matching requests for all pages in the context are mocked.
 */
export async function routeContext(
  context: any,
  interceptor: FerrimockInterceptor,
  options?: RouteOptions
): Promise<void> {
  await routeTarget(context, interceptor, options);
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
    const matches = interceptor.matchWebSocket(url);

    if (matches.length === 0) {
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

    for (const { handler, params } of matches) {
      handler.run({ client, server, info: { protocols: undefined } } as any, params);
    }
  });
}

// ===== Fixtures =====

export type FerrimockFixtureOptions = RouteOptions & {
  /** Directory containing mock files (YAML/JSON/HAR/TS) */
  mocksDir?: string;
  /**
   * Additional mock files to load, or a per-test resolver receiving
   * Playwright's `TestInfo` (sync or async) returning file paths to load.
   * Non-existent files returned by a dynamic resolver are skipped cleanly.
   */
  mockFiles?:
    | string[]
    | ((testInfo: PlaywrightTestInfo) => string[] | Promise<string[]>);
  /** Optional HAR loading options passed through to `loadMocks` / `loadMockFile`. */
  harOptions?: Record<string, unknown>;
  /** Where to intercept: 'page' (default) or 'context' */
  scope?: "page" | "context";
};

export type CreateFixturesOptions = FerrimockFixtureOptions;

export type FerrimockFixtures = {
  mocks: FerrimockInterceptor;
};

function formatUnhandledErrors(errors: Error[]): Error {
  if (errors.length === 1) {
    return errors[0];
  }
  return new Error(
    `[ferrimock/playwright] ${errors.length} unhandled requests:\n` +
      errors.map((err) => `  - ${err.message}`).join("\n")
  );
}

/**
 * Create Playwright fixtures that wire ferrimock into every test.
 *
 * ```ts
 * import { test as base } from '@playwright/test'
 * import { createFixtures } from '@ferrimock/playwright'
 *
 * export const test = base.extend(createFixtures({
 *   mocksDir: './mocks',
 *   mockFiles: (testInfo) => [`./hars/${testInfo.titlePath.join('-')}.har`],
 *   url: '/api/**',
 *   onUnhandledRequest: 'error',
 * }))
 * ```
 */
export function ferrimockFixtures(options: FerrimockFixtureOptions = {}): Fixtures<
  FerrimockFixtures,
  {},
  PlaywrightTestArgs & PlaywrightTestOptions,
  PlaywrightWorkerArgs & PlaywrightWorkerOptions
> {
  const {
    mocksDir,
    mockFiles = [],
    harOptions,
    scope = "page",
    url,
    onUnhandledRequest,
  } = options;

  const routeOptions: RouteOptions = {};
  if (url !== undefined) {
    routeOptions.url = url;
  }
  if (onUnhandledRequest !== undefined) {
    routeOptions.onUnhandledRequest = onUnhandledRequest;
  }

  return {
    mocks: [
      async ({}, use: any, testInfo?: PlaywrightTestInfo) => {
        const interceptor = new FerrimockInterceptor();

        if (mocksDir && existsSync(mocksDir)) {
          if (harOptions !== undefined) {
            await (
              interceptor.loadMocks as (
                dir: string,
                opts?: Record<string, unknown>
              ) => Promise<number>
            )(mocksDir, harOptions);
          } else {
            await interceptor.loadMocks(mocksDir);
          }
        }

        const isDynamic = typeof mockFiles === "function";
        const resolvedFiles = isDynamic
          ? (await mockFiles(testInfo as PlaywrightTestInfo)) ?? []
          : mockFiles;

        for (const file of resolvedFiles) {
          if (!file) continue;
          if (isDynamic && !existsSync(file)) continue;
          if (harOptions !== undefined) {
            await (
              interceptor.loadMockFile as (
                filePath: string,
                opts?: Record<string, unknown>
              ) => Promise<number>
            )(file, harOptions);
          } else {
            await interceptor.loadMockFile(file);
          }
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
        const unhandledErrors: Error[] = [];
        if (scope === "page") {
          await routeTarget(page, mocks, routeOptions, unhandledErrors);
          if (typeof page.routeWebSocket === "function") {
            await routeWebSocketPage(page, mocks);
          }
        }
        await use(page);
        if (unhandledErrors.length > 0) {
          throw formatUnhandledErrors(unhandledErrors);
        }
      },
      { auto: true },
    ],

    context: [
      async (
        { context, mocks }: { context: any; mocks: FerrimockInterceptor },
        use: any
      ) => {
        const unhandledErrors: Error[] = [];
        if (scope === "context") {
          await routeTarget(context, mocks, routeOptions, unhandledErrors);
          await routeWebSocketContext(context, mocks);
        }
        await use(context);
        if (unhandledErrors.length > 0) {
          throw formatUnhandledErrors(unhandledErrors);
        }
      },
      { auto: true },
    ],
  } as any;
}

/** Alias for {@link ferrimockFixtures}. */
export const createFixtures = ferrimockFixtures;
