/**
 * Mocking inside the browser: the API of MSW's `setupWorker`.
 *
 * ```ts
 * import { setupWorker } from "ferrimock/browser";
 * import { http, HttpResponse } from "ferrimock/http";
 *
 * const worker = setupWorker(
 *   http.get("/api/user", () => HttpResponse.json({ name: "John" }))
 * );
 * await worker.start();
 * ```
 *
 * A service worker passes the page's requests to the page, which answers them.
 */

import type { LifecycleEvents } from "./events.js";
import type { UnhandledFrameStrategy } from "./frames.js";
import { contentOf } from "./http-response.js";
import {
  type AnyHandler,
  type CoverageReport,
  FerrimockInterceptor,
  type ListedHandler,
  toResponse,
  type UnhandledRequestStrategy,
  type UnmatchedReport,
  type VerifyExpectation,
} from "./interceptor.js";
import { BYPASS_HEADER, NETWORK_ERROR_HEADER, STREAM_ID_HEADER } from "./msw-compat.js";
import { provideFile, type WasmSource } from "./web/engine.js";
import { type FerrimockServer, originals } from "./web/native.js";

export type { UnhandledFrameStrategy, UnhandledRequestStrategy, WasmSource };

/** What the worker script has to speak. It is a copy, and copies get old. */
const PROTOCOL = 1;
const PING_EVERY = 5_000;
const START_WITHIN = 10_000;

export interface StartOptions {
  serviceWorker?: {
    /** Where the worker script is. Default: `/ferrimockServiceWorker.js`. */
    url?: string;
    options?: RegistrationOptions;
  };
  onUnhandledRequest?: UnhandledRequestStrategy;
  /** MSW 3's name for it. Wins over `onUnhandledRequest`. */
  onUnhandledFrame?: UnhandledFrameStrategy;
  /** Say nothing in the console when mocking starts. */
  quiet?: boolean;
  /** Where to get the engine, if your bundler does not take care of it. */
  wasm?: WasmSource;
}

/** Files as `import.meta.glob(..., { query: "?raw", import: "default" })` gives them. */
export type MockFiles = Record<string, string | Uint8Array | (() => Promise<unknown>)>;

export interface SetupWorkerApi {
  start(options?: StartOptions): Promise<ServiceWorkerRegistration>;
  stop(): void;
  use(...handlers: AnyHandler[]): void;
  resetHandlers(...nextHandlers: AnyHandler[]): void;
  restoreHandlers(): void;
  listHandlers(): ListedHandler[];
  /** Load a mock file by its URL. Files it names are found beside it. */
  loadMockFile(url: string): Promise<number>;
  /** Load mock files that were bundled with the page, and what they name. */
  loadMocks(files: MockFiles): Promise<number>;
  /** Serve an OpenAPI or GraphQL file as a working backend, from `at`. */
  serve(url: string, at?: string): Promise<number>;
  addMock(config: Record<string, unknown>): Promise<string>;
  verify(id: string, expected: number | VerifyExpectation): number;
  matchCount(id: string): number;
  coverage(): CoverageReport;
  unmatched(): UnmatchedReport;
  events: LifecycleEvents;
}

let requests = 0;

/**
 * The worker can hear of a request before it hears that this page has stopped,
 * and then waits for an answer. It gets one: ask the network.
 */
const decline = (event: MessageEvent) => {
  if (event.data?.ferrimock === "request") event.ports[0]?.postMessage({ kind: "passthrough" });
};

export function setupWorker(...handlers: AnyHandler[]): SetupWorkerApi {
  const interceptor = new FerrimockInterceptor();
  const server = interceptor.server as unknown as FerrimockServer;
  if (handlers.length > 0) interceptor.useHandlers(handlers);
  let running: { registration: ServiceWorkerRegistration; stop(): void } | undefined;

  const api: SetupWorkerApi = {
    async start(options = {}) {
      if (running) return running.registration;
      if (!("serviceWorker" in navigator)) {
        throw new Error("service workers need a page served over HTTPS or from localhost");
      }
      const { url = "/ferrimockServiceWorker.js", options: registering } = options.serviceWorker ?? {};
      const [registration] = await Promise.all([register(url, registering), server.load(options.wasm)]);
      const post = (message: unknown) => navigator.serviceWorker.controller?.postMessage(message);

      const listen = (event: MessageEvent) => {
        const port = event.ports[0];
        if (event.data?.ferrimock === "request" && port) {
          // Whatever happens, the page must not wait for ever.
          answer(interceptor, event.data, port).catch((error) => {
            console.error(error);
            port.postMessage({ kind: "error" });
          });
        }
      };
      navigator.serviceWorker.removeEventListener("message", decline);
      navigator.serviceWorker.addEventListener("message", listen);
      const protocol = await handshake(post);
      if (protocol !== PROTOCOL) {
        console.warn(`[ferrimock] ${url} is from another version. Run \`ferrimock init\` again.`);
      }
      // A worker that was stopped while idle has forgotten this page.
      const pings = setInterval(() => post({ ferrimock: "alive" }), PING_EVERY);
      const leave = () => post({ ferrimock: "stop" });
      addEventListener("pagehide", leave);
      // Back from the back/forward cache.
      const back = (event: PageTransitionEvent) => event.persisted && post({ ferrimock: "alive" });
      addEventListener("pageshow", back);

      interceptor.activate({
        onUnhandledRequest: options.onUnhandledRequest ?? "warn",
        onUnhandledFrame: options.onUnhandledFrame,
      });
      running = {
        registration,
        stop() {
          clearInterval(pings);
          leave();
          removeEventListener("pagehide", leave);
          removeEventListener("pageshow", back);
          navigator.serviceWorker.removeEventListener("message", listen);
          navigator.serviceWorker.addEventListener("message", decline);
          interceptor.dispose();
        },
      };
      if (!options.quiet) console.info("[ferrimock] Mocking enabled.");
      return registration;
    },
    stop() {
      running?.stop();
      running = undefined;
    },
    use: (...added) => interceptor.use(...added),
    resetHandlers: (...next) => interceptor.resetHandlers(...next),
    restoreHandlers: () => interceptor.restoreHandlers(),
    listHandlers: () => interceptor.listHandlers(),
    loadMockFile: (url) => interceptor.loadMockFile(url),
    async loadMocks(files) {
      const paths = Object.keys(files);
      for (const path of paths) provideFile(path, files[path] as Parameters<typeof provideFile>[1]);
      let count = 0;
      for (const path of paths.filter(isCollection)) count += await interceptor.loadMockFile(path);
      return count;
    },
    async serve(url, at = "/") {
      const isGraphql = /\.(graphql|gql)$/.test(new URL(url, document.baseURI).pathname);
      const id = `serve:${url}`;
      const mock = isGraphql
        ? { id, match: { POST: at === "/" ? "/graphql" : at }, serve: "graphql" }
        : { id, match: { url: at }, serve: "rest" };
      const file = `ferrimock-serve-${++requests}.json`;
      provideFile(file, JSON.stringify({ world: { schemas: [new URL(url, document.baseURI).href] }, mocks: [mock] }));
      return interceptor.loadMockFile(file);
    },
    addMock: (config) => interceptor.addMock(config),
    verify: (id, expected) => interceptor.verify(id, expected),
    matchCount: (id) => interceptor.matchCount(id),
    coverage: () => interceptor.coverage(),
    unmatched: () => interceptor.unmatched(),
    events: interceptor.events,
  };
  return api;
}

/** Mock files, as opposed to what they name: bodies, templates and schemas. */
const isCollection = (path: string) =>
  /\.(ya?ml|json)$/.test(path) && !/(\.(openapi|mcp|schema)\.(ya?ml|json)|\/(responses|schemas|templates|files)\/)/.test(path);

async function register(url: string, options?: RegistrationOptions): Promise<ServiceWorkerRegistration> {
  let registration: ServiceWorkerRegistration;
  try {
    registration = await navigator.serviceWorker.register(url, options);
  } catch (cause) {
    throw new Error(
      `the worker script could not be loaded from ${url}. Run \`ferrimock init <the folder your site is served from>\`.`,
      { cause }
    );
  }
  // Until it controls the page, requests go past it.
  if (!navigator.serviceWorker.controller) {
    await within(
      new Promise((resolve) =>
        navigator.serviceWorker.addEventListener("controllerchange", resolve, { once: true })
      ),
      `${url} does not control this page. Is the page below its scope, ${registration.scope}?`
    );
  }
  return registration;
}

function handshake(post: (message: unknown) => void): Promise<number> {
  const started = new Promise<number>((resolve) => {
    const listen = (event: MessageEvent) => {
      if (event.data?.ferrimock !== "started") return;
      navigator.serviceWorker.removeEventListener("message", listen);
      resolve(event.data.protocol);
    };
    navigator.serviceWorker.addEventListener("message", listen);
    post({ ferrimock: "start" });
  });
  return within(started, "the worker did not answer. Is another service worker in charge of this page?");
}

function within<T>(promise: Promise<T>, complaint: string): Promise<T> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(complaint)), START_WITHIN);
    promise.then(resolve, reject).finally(() => clearTimeout(timer));
  });
}

interface Asked {
  url: string;
  method: string;
  headers: Array<[string, string]>;
  mode: RequestMode;
  credentials: RequestCredentials;
  redirect: RequestRedirect;
  body?: ArrayBuffer;
}

async function answer(interceptor: FerrimockInterceptor, asked: Asked, port: MessagePort): Promise<void> {
  const { events } = interceptor;
  const url = new URL(asked.url);
  const request = new Request(asked.url, {
    method: asked.method,
    headers: asked.headers,
    credentials: asked.credentials,
    redirect: asked.redirect,
    body: asked.body?.byteLength ? asked.body : undefined,
  });
  if (request.headers.has(BYPASS_HEADER)) {
    port.postMessage({ kind: "passthrough" });
    return;
  }
  const requestId = `req:${(++requests).toString(16)}`;
  originals.set(requestId, request);
  events.emit("request:start", { request, requestId });
  try {
    const headers: Record<string, string> = { ...Object.fromEntries(asked.headers), host: url.host };
    // A worker is not shown cookies.
    const sendsCookies =
      asked.credentials === "include" || (asked.credentials === "same-origin" && url.origin === location.origin);
    if (sendsCookies && document.cookie) headers.cookie = document.cookie;
    const outcome = await interceptor.resolveRequest(
      asked.method,
      url.pathname,
      url.search ? url.search.slice(1) : undefined,
      headers,
      asked.body?.byteLength ? new Uint8Array(asked.body) : undefined,
      requestId,
      url.host
    );
    if (outcome.kind === "unhandled") {
      events.emit("request:unhandled", { request, requestId });
      try {
        interceptor.handleUnhandled(request);
      } catch (error) {
        console.error(error);
        port.postMessage({ kind: "error" });
        return;
      }
    }
    if (outcome.kind !== "match") {
      port.postMessage({ kind: "passthrough" });
      return;
    }
    events.emit("request:match", { request, requestId });
    const match = outcome.response;
    if (match.headers[NETWORK_ERROR_HEADER] === "1") {
      port.postMessage({ kind: "error" });
      return;
    }
    for (const cookie of match.headers["set-cookie"]?.split("\n") ?? []) document.cookie = cookie;
    const response = toResponse(match, interceptor.server);
    if (events.hasListeners && !isEventStream(response)) {
      events.emit("response:mocked", { request, requestId, response: response.clone() });
    }
    const streams = match.sseStreamId !== undefined || match.headers[STREAM_ID_HEADER] !== undefined;
    send(response, port, response.body === null || streams ? contentOf(response) : match.body);
  } catch (error) {
    events.emit("unhandledException", { request, requestId, error: error as Error });
    console.error(error);
    const { name, message, stack } = error instanceof Error ? error : new Error(String(error));
    send(Response.json({ name, message, stack }, { status: 500, statusText: "Unhandled Exception" }), port);
  } finally {
    events.emit("request:end", { request, requestId });
    originals.delete(requestId);
  }
}

const isEventStream = (response: Response) =>
  response.headers.get("content-type")?.startsWith("text/event-stream") === true;

type Content = string | ArrayBuffer | ArrayBufferView;

/** Send the head, and the body with it or, as a stream, once the worker is there to take it. */
function send(response: Response, port: MessagePort, content?: Content): void {
  const head = {
    kind: "response",
    status: response.status,
    statusText: response.statusText,
    headers: [...response.headers],
  };
  if (content !== undefined || response.body === null) {
    port.postMessage({ ...head, body: content ?? null });
    return;
  }
  const reader = response.body.getReader();
  port.onmessage = async ({ data }) => {
    if (data === "cancel") {
      await reader.cancel();
      port.close();
      return;
    }
    try {
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        port.postMessage({ chunk: value });
      }
      port.postMessage({ done: true });
    } catch {
      port.postMessage({ failed: true });
    }
  };
  port.postMessage({ ...head, streams: true });
}
