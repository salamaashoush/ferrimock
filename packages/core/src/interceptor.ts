/**
 * FerrimockInterceptor -- core mock engine wired into fetch/XHR interception.
 *
 * Patches globalThis.fetch and XMLHttpRequest to route requests through
 * the Rust mock engine via matchRequest() NAPI call.
 *
 * Framework-specific adapters (Playwright, WDIO, etc.) use matchRequest()
 * or createHandler() to wire into their own interception systems.
 */

import {
  HttpNetworkFrame,
  type NetworkFrame,
  type UnhandledFrameStrategy,
  WebSocketNetworkFrame,
} from "./frames.js";
import { FerrimockServer } from "@ferrimock/node";
import type { RequestHandler } from "@ferrimock/node";
import { ClientRequestInterceptor } from "@mswjs/interceptors/ClientRequest";
import { WebSocketInterceptor } from "@mswjs/interceptors/WebSocket";
import {
  WebSocketHandler,
  type WebSocketConnectionData,
  getWsHandler,
  isWsHandler,
  pruneWsHandlers,
} from "./ws.js";
import {
  BYPASS_HEADER,
  NETWORK_ERROR_HEADER,
  PASSTHROUGH_HEADER,
  type PathParams,
  STREAM_ID_HEADER,
} from "./msw-compat.js";
import { setInterceptorActive, takeResponse } from "./stream-stash.js";
import {
  hasStoredCookies,
  mergeStoredCookies,
  storeResponseCookies,
} from "./cookie-store.js";
import { LifecycleEvents } from "./events.js";
import type { CheckOptions, CheckReport } from "./check.js";

export type UrlMatchingMode = "pathOnly" | "hostScoped" | "fullOrigin";

/**
 * Options controlling how HAR files (`.har`, `.har.gz`, `.har.zip`) are
 * converted into mock definitions by `loadMockFile()` and `loadMocks()`.
 */
export interface HarLoadOptions {
  /** Exclude OPTIONS preflight requests (default: `true`). */
  excludePreflight?: boolean;
  /** Exclude redirect responses (3xx) (default: `true`). */
  excludeRedirects?: boolean;
  /** Strip browser-specific headers (default: `true`). */
  stripBrowserHeaders?: boolean;
  /** Convert absolute URLs to relative paths (default: `true`). Superseded by `urlMatching` / `urlMatchingMode`. */
  normalizeUrls?: boolean;
  /** Explicit multi-origin URL matching strategy. */
  urlMatching?: UrlMatchingMode;
  /** Alias for `urlMatching`. */
  urlMatchingMode?: UrlMatchingMode;
  /** Restrict loaded entries to matching hostnames (exact host or subdomain match). */
  domainFilter?: string[];
  /** Alias for `domainFilter`. */
  allowedDomains?: string[];
  /** Skip static asset entries like `.js`, `.css`, `.png` (default: `true`). */
  excludeStaticAssets?: boolean;
  /** Alias for `excludeStaticAssets` (default: `true`). */
  skipStaticAssets?: boolean;
  /** Shorthand toggle controlling browser, sensitive, and infrastructure header stripping. */
  stripHeaders?: boolean;
  /** Remove `Authorization`, `Cookie`, `Set-Cookie` headers (default: `true`). */
  stripSensitiveHeaders?: boolean;
  /** Remove `date`, `server`, `x-envoy-*`, `alt-svc`, etc. (default: `true`). */
  stripInfrastructureHeaders?: boolean;
  /** Additional infrastructure header names or trailing-`*` prefixes to strip. */
  extraInfrastructureHeaders?: string[];
  /** Remove `access_token`, `api_key`, etc. from query strings (default: `true`). */
  stripSensitiveQueryParams?: boolean;
  /** Replay repeated requests with differing answers in recorded order (default: `true`). */
  sequenceRepeatedRequests?: boolean;
  /** Alias for `sequenceRepeatedRequests` (default: `true`). */
  sequenceDuplicates?: boolean;
  /** Directory for extracted large response body files (default: inline all bodies). */
  bodyOutputDir?: string;
  /** Size threshold in bytes for body extraction (default: `102400`). */
  bodySizeThreshold?: number;
  /** Keep each entry's recorded latency as a response delay (default: `true`). Set `false` for fast deterministic test replay. */
  preserveLatency?: boolean;
}

export interface MatchedResult {
  status: number;
  statusText?: string;
  headers: Record<string, string>;
  body: Uint8Array;
  mockId: string;
  /** Live SSE stream handle ID for `StreamingResponse::DynamicStream` SSE outcomes. */
  sseStreamId?: string;
}

/** One mock's entry in a {@link CoverageReport}. */
export interface MockCoverage {
  mockId: string;
  count: number;
  priority: number;
  enabled: boolean;
  sourceFile?: string;
}

/** Coverage report across all registered mocks. */
export interface CoverageReport {
  served: MockCoverage[];
  unused: MockCoverage[];
  totalMatches: number;
  unreachedStates: string[];
  untakenEdges: string[];
}

/** Result of firing a state machine event. */
export type MachineFireResult =
  | { ok: true; status: "moved"; from: string; to: string }
  | { ok: false; status: "no_edge"; from: string; allowed: string[] }
  | { ok: false; status: "refused"; from: string; guard: string };

/** State and transition coverage report across all declared machines. */
export interface MachineCoverageReport {
  reachedStates: string[];
  unreachedStates: string[];
  takenEdges: string[];
  untakenEdges: string[];
}

/** One distinct unmatched request line recorded by the engine. */
export interface UnmatchedRequest {
  method: string;
  path: string;
  query?: string;
  count: number;
  firstSeen: string;
  lastSeen: string;
}

/** Unmatched requests report recorded by the engine. */
export interface UnmatchedReport {
  requests: UnmatchedRequest[];
  total: number;
  dropped: number;
}

/** One recorded call to a mock when call tracking is enabled. */
export interface MockCallInfo {
  timestamp: string;
  method: string;
  path: string;
  query?: string;
  headers: Record<string, string>;
  bodyHash?: string;
}

/** Single criterion verdict inside an {@link ExplainAttempt}. */
export interface ExplainCriterionOutcome {
  criterion: string;
  passed: boolean;
  expected: string;
  actual: string;
}

/** One mock evaluated during {@link FerrimockInterceptor.explain}. */
export interface ExplainAttempt {
  mockId: string;
  priority: number;
  enabled: boolean;
  matched: boolean;
  outcomes: ExplainCriterionOutcome[];
  captures: Record<string, string>;
  sharedPathSegments: number;
}

/** Diagnostic report explaining why a request matched or missed every mock. */
export interface ExplainReport {
  request: string;
  summary: string;
  matchedMockId: string | null;
  attempts: ExplainAttempt[];
  nearMisses: ExplainAttempt[];
}

/** Input to {@link FerrimockInterceptor.explain}. */
export interface ExplainRequest {
  method: string;
  /** Request path (e.g. `"/api/users"`) or full URL. */
  path?: string;
  /** Full URL (alternative to `path` + `query`; also populates `host` header). */
  url?: string;
  query?: string;
  headers?: Record<string, string>;
  body?: string | Uint8Array;
}

/** Call-count expectation for `verify(id, expected)`. */
export interface VerifyExpectation {
  exactly?: number;
  atLeast?: number;
  atMost?: number;
  never?: boolean;
}

/** Kind of widening suggested by {@link FerrimockInterceptor.suggestions}. */
export type SuggestionKind =
  | "parameterizeUrl"
  | "relaxQuery"
  | "dropRecordedQuery";

/** One widening suggestion for an existing mock based on unmatched requests. */
export interface Suggestion {
  mockId: string;
  sourceFile?: string;
  kind: SuggestionKind;
  current: string;
  proposed: string;
  covers: string[];
  requestCount: number;
}

/** Host scope of currently enabled mocks. */
export interface InterceptScope {
  mode: "empty" | "all" | "hosts";
  hosts: string[];
}

/** Discriminated action returned by {@link FerrimockInterceptor.matchRequestAction}. */
export type MatchedAction =
  | {
      kind: "full";
      mockId: string;
      status: number;
      statusText?: string;
      headers: Record<string, string>;
      body: Uint8Array;
    }
  | {
      kind: "network_error";
      mockId: string;
    }
  | {
      kind: "patch_upstream";
      mockId: string;
      preDelayMs?: number;
      postDelayMs?: number;
      statusOverride?: number;
      forwardTo?: string;
      rewritePath?: string;
      timeoutMs?: number;
      patchedRequestHeaders?: Record<string, string>;
      patchedRequestQuery?: string;
      patchedRequestBody?: Uint8Array;
      patchHandleId: string;
    };

/** One entry of `listHandlers()`: ferrimock's registry fields plus MSW's
 * `RequestHandler` surface (`info.header`, `isUsed`). */
export interface ListedHandler {
  id: string;
  methods: string[];
  enabled: boolean;
  kind?: "websocket";
  /** Whether this handler has served a request (MSW's `isUsed`). */
  isUsed: boolean;
  /** MSW's `handler.info` display fields. */
  info: {
    header?: string;
    path?: string;
    method?: string;
    operationType?: string;
    operationName?: string;
  };
}

type MatchOutcome =
  | { kind: "match"; response: MatchedResult }
  | { kind: "passthrough" }
  | { kind: "unhandled" };

/** Fast zero-URL-allocation parser for standard http(s) URL strings. */
function splitHttpUrlFast(
  url: string
): { host: string; path: string; query: string | undefined } | null {
  let start: number;
  if (url.startsWith("https://")) {
    start = 8;
  } else if (url.startsWith("http://")) {
    start = 7;
  } else {
    return null;
  }
  // Bail out to full URL parser for auth, backslashes, or dot-segments.
  if (url.includes("@", start) || url.includes("\\", start) || url.includes("/..", start)) {
    return null;
  }
  const hashIdx = url.indexOf("#", start);
  const end = hashIdx === -1 ? url.length : hashIdx;
  const qIdx = url.indexOf("?", start);
  const pathEnd = qIdx !== -1 && qIdx < end ? qIdx : end;
  const slashIdx = url.indexOf("/", start);
  let host: string;
  let path: string;
  if (slashIdx === -1 || slashIdx >= pathEnd) {
    host = url.slice(start, pathEnd).toLowerCase();
    path = "/";
  } else {
    host = url.slice(start, slashIdx).toLowerCase();
    path = url.slice(slashIdx, pathEnd);
  }
  const query =
    qIdx !== -1 && qIdx + 1 < end ? url.slice(qIdx + 1, end) : undefined;
  return { host, path, query };
}

function isThenable(v: unknown): v is PromiseLike<unknown> {
  return (
    v !== null &&
    v !== undefined &&
    typeof (v as PromiseLike<unknown>).then === "function"
  );
}

/**
 * Build a Response from an engine match: applies statusText and splits
 * newline-joined Set-Cookie values back into separate headers.
 * @internal
 */
export function toResponse(
  match: MatchedResult,
  server?: FerrimockServer
): Response {
  // Interceptor lane: the handler's original Response was stashed whole
  // (live streams included) — deliver it instead of a byte-copy rebuild.
  const stashed = takeResponse(match.headers[STREAM_ID_HEADER]);
  if (stashed) {
    return stashed;
  }
  const headers = new Headers();
  for (const [key, value] of Object.entries(match.headers)) {
    if (key === STREAM_ID_HEADER) continue;
    if (key === "set-cookie" && value.includes("\n")) {
      for (const cookie of value.split("\n")) {
        if (cookie) headers.append("set-cookie", cookie);
      }
    } else {
      headers.set(key, value);
    }
  }
  if (match.sseStreamId && server) {
    const streamId = match.sseStreamId;
    const stream = new ReadableStream<Uint8Array>({
      async pull(controller) {
        try {
          const chunk = await server.readSseChunk(streamId);
          if (chunk === null) {
            controller.close();
          } else {
            controller.enqueue(chunk);
          }
        } catch (err) {
          controller.error(err);
        }
      },
      cancel() {
        server.closeSseStream(streamId);
      },
    });
    return new Response(stream, {
      status: match.status,
      statusText: match.statusText ?? "",
      headers,
    });
  }
  const nullBodyStatus =
    match.status === 204 || match.status === 205 || match.status === 304;
  return new Response(nullBodyStatus ? null : (match.body as BodyInit), {
    status: match.status,
    statusText: match.statusText ?? "",
    headers,
  });
}

const originalFetch = globalThis.fetch;
const OriginalXHR = typeof XMLHttpRequest !== "undefined" ? XMLHttpRequest : null;
let activeInterceptor: FerrimockInterceptor | null = null;

let requestCounter = 0;
function nextRequestId(): string {
  return `req:${(requestCounter++).toString(16)}`;
}

const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308]);
const MAX_REDIRECTS = 20;

const STATUS_TEXT: Record<number, string> = {
  200: "OK", 201: "Created", 202: "Accepted", 204: "No Content",
  301: "Moved Permanently", 302: "Found", 303: "See Other",
  304: "Not Modified", 307: "Temporary Redirect", 308: "Permanent Redirect",
  400: "Bad Request", 401: "Unauthorized", 403: "Forbidden", 404: "Not Found",
  405: "Method Not Allowed", 409: "Conflict", 422: "Unprocessable Entity",
  429: "Too Many Requests", 500: "Internal Server Error", 502: "Bad Gateway",
  503: "Service Unavailable", 504: "Gateway Timeout",
};

/** A promise that rejects with an AbortError when the signal aborts. */
function abortRejection(signal: AbortSignal): Promise<never> {
  return new Promise((_, reject) => {
    signal.addEventListener(
      "abort",
      () =>
        reject(
          new DOMException("The operation was aborted.", "AbortError")
        ),
      { once: true }
    );
  });
}

/** Everything setupServer-style APIs accept: engine handlers plus the
 * `ws.link` wrapper (whose engine mock rides in `.native`). */
export type AnyHandler = RequestHandler | WebSocketHandler;

/** Unwrap ws handlers to their engine mocks; everything registers
 * through the engine's scopes identically.
 * @internal */
export function toEngineHandlers(handlers: AnyHandler[]): RequestHandler[] {
  return handlers.map((handler) =>
    isWsHandler(handler) ? handler.native : (handler as RequestHandler)
  );
}

export type UnhandledRequestStrategy =
  | "bypass"
  | "warn"
  | "error"
  | ((request: Request, print: { warning(): void; error(): void }) => void);

export interface ApplyOptions {
  onUnhandledRequest?: UnhandledRequestStrategy;
  /** The same for requests and WebSocket connections alike (MSW 3). Wins over `onUnhandledRequest`. */
  onUnhandledFrame?: UnhandledFrameStrategy;
}

export class FerrimockInterceptor {
  /** @internal */
  readonly server: FerrimockServer;
  private applied = false;
  private onUnhandledRequest: UnhandledRequestStrategy = "bypass";
  private onUnhandledFrame: UnhandledFrameStrategy | undefined;
  // Intercepts Node http/https ClientRequest (axios default adapter, got,
  // node-fetch v2, etc.). global fetch (undici) + XHR use the patches below.
  private clientRequest: ClientRequestInterceptor | null = null;
  // Patches globalThis.WebSocket (applied unconditionally, MSW parity:
  // unhandled connections must hit the onUnhandledRequest strategy even
  // with zero ws handlers registered).
  private webSocket: WebSocketInterceptor | null = null;

  // Hot-path state cached on the JS side, refreshed only when mocks change.
  // Avoids a NAPI getter crossing on every intercepted request.
  private cachedMockCount = 0;
  private cachedNeedsBody = false;
  private cachedNeedsHeaders = false;

  /** MSW-compatible lifecycle events. */
  readonly events = new LifecycleEvents();

  /** Mock ids that have served a request (listHandlers' `isUsed`). */
  private usedMockIds = new Set<string>();

  constructor() {
    this.server = new FerrimockServer();
  }

  /** Refresh hot-path state after any mock mutation. */
  private syncState(): void {
    this.cachedMockCount = this.server.mockCount;
    this.cachedNeedsBody = this.server.needsRequestBody;
    this.cachedNeedsHeaders = this.server.needsRequestHeaders;
  }

  // ===== Mock registration =====

  async loadMocks(dir: string, options?: HarLoadOptions): Promise<number> {
    const n = await this.server.loadMocks(dir, options);
    this.syncState();
    return n;
  }

  async loadMockFile(file: string, options?: HarLoadOptions): Promise<number> {
    const n = await this.server.loadMockFile(file, options);
    this.syncState();
    return n;
  }

  useHandlers(handlers: AnyHandler[]): void {
    if (handlers.length > 0) {
      this.server.useHandlers(toEngineHandlers(handlers));
    }
    this.syncState();
  }

  /**
   * MSW's `server.resetHandlers()`: remove runtime handlers added via
   * `use()` and restore initial handlers. With arguments, replaces the
   * entire handler set with the given handlers.
   */
  resetHandlers(...nextHandlers: AnyHandler[]): void {
    if (nextHandlers.length > 0) {
      this.server.resetHandlers();
      this.server.useHandlers(toEngineHandlers(nextHandlers));
    } else {
      this.server.resetRuntimeHandlers();
    }
    // MSW re-instantiates handlers on reset, clearing their isUsed flag.
    this.usedMockIds.clear();
    this.pruneWsDispatch();
    this.syncState();
  }

  /** Drop ws dispatch entries whose engine mocks are gone. */
  private pruneWsDispatch(): void {
    pruneWsHandlers(new Set(this.server.listHandlers().map((h) => h.id)));
  }

  async addMock(config: any): Promise<string> {
    const id = await this.server.addMock(config);
    this.syncState();
    return id;
  }

  get mockCount(): number {
    return this.server.mockCount;
  }

  /** Whether any registered mock matches on the request body. */
  get needsRequestBody(): boolean {
    return this.server.needsRequestBody;
  }

  // ===== Core: match a request against the engine =====

  /**
   * Match a request against the mock engine. Returns the response or null.
   * This is the primitive that all interception modes and adapters use.
   *
   * A handler returning undefined falls through: matching retries with
   * that mock excluded until a candidate responds or none are left (MSW
   * semantics). `passthrough()` resolves to null — perform the real request.
   */
  async matchRequest(
    method: string,
    path: string,
    query?: string,
    headers?: Record<string, string>,
    body?: string | Uint8Array,
    requestId?: string
  ): Promise<MatchedResult | null> {
    const outcome = await this.resolveRequest(
      method,
      path,
      query,
      headers,
      body,
      requestId
    );
    if (outcome.kind !== "match") {
      return null;
    }
    return this.bufferMatch(outcome.response);
  }

  /**
   * Adapters (XHR, Playwright) consume plain bytes: buffer a stashed
   * Response. The fetch/ClientRequest patches keep the live stream via
   * toResponse instead.
   * @internal
   */
  async bufferMatch(match: MatchedResult): Promise<MatchedResult> {
    const stashed = takeResponse(match.headers[STREAM_ID_HEADER]);
    if (stashed) {
      delete match.headers[STREAM_ID_HEADER];
      // Hydrate headers from the stashed Response (skipped on the fetch fast path).
      stashed.headers.forEach((value, key) => {
        if (key !== "set-cookie" && match.headers[key] === undefined) {
          match.headers[key] = value;
        }
      });
      match.body = new Uint8Array(await stashed.arrayBuffer());
      match.statusText ??= stashed.statusText || undefined;
    } else if (match.sseStreamId) {
      const streamId = match.sseStreamId;
      delete match.sseStreamId;
      const chunks: Uint8Array[] = [];
      let total = 0;
      while (true) {
        const chunk = await this.server.readSseChunk(streamId);
        if (chunk === null) break;
        chunks.push(chunk);
        total += chunk.byteLength;
      }
      const merged = new Uint8Array(total);
      let offset = 0;
      for (const c of chunks) {
        merged.set(c, offset);
        offset += c.byteLength;
      }
      match.body = merged;
    }
    return match;
  }

  private finalizeMatch(
    match: MatchedResult | null,
    cookieHost?: string
  ): MatchOutcome {
    if (!match) {
      return { kind: "unhandled" };
    }
    this.usedMockIds.add(match.mockId);
    if (match.headers[PASSTHROUGH_HEADER] === "1") {
      return { kind: "passthrough" };
    }
    if (cookieHost) {
      const setCookie = match.headers["set-cookie"];
      if (setCookie) {
        storeResponseCookies(cookieHost, setCookie.split("\n"));
      }
    }
    return { kind: "match", response: match };
  }

  /**
   * Match a request and return a discriminated action (`"full"`,
   * `"network_error"`, or `"patch_upstream"`) for adapters that can execute
   * upstream fetches and apply response patches (e.g. `@ferrimock/playwright`).
   */
  async matchRequestAction(
    method: string,
    path: string,
    query?: string,
    headers?: Record<string, string>,
    body?: string | Uint8Array,
    requestId?: string,
    host?: string
  ): Promise<MatchedAction | null> {
    const cookieHost = host ?? headers?.host;
    if (cookieHost && hasStoredCookies()) {
      const cookie = mergeStoredCookies(cookieHost, headers?.cookie);
      if (cookie !== undefined && cookie !== headers?.cookie) {
        headers = { ...(headers ?? { host: cookieHost }), cookie };
      }
    }

    const rawOrPromise = this.server.matchRequestAction(
      method,
      path,
      query ?? null,
      headers ?? null,
      body ?? null,
      requestId ?? null,
      cookieHost ?? null
    );
    const raw = isThenable(rawOrPromise) ? await rawOrPromise : rawOrPromise;
    if (!raw) {
      return null;
    }

    this.usedMockIds.add(raw.mockId);

    if (raw.kind === "network_error") {
      return { kind: "network_error", mockId: raw.mockId };
    }

    if (raw.kind === "patch_upstream") {
      return {
        kind: "patch_upstream",
        mockId: raw.mockId,
        preDelayMs: raw.preDelayMs,
        postDelayMs: raw.postDelayMs,
        statusOverride: raw.statusOverride,
        forwardTo: raw.forwardTo,
        rewritePath: raw.rewritePath,
        timeoutMs: raw.timeoutMs,
        patchedRequestHeaders: raw.patchedRequestHeaders,
        patchedRequestQuery: raw.patchedRequestQuery,
        patchedRequestBody: raw.patchedRequestBody,
        patchHandleId: raw.patchHandleId ?? "",
      };
    }

    const rawHeaders = raw.headers ?? {};
    if (rawHeaders[PASSTHROUGH_HEADER] === "1") {
      return null;
    }
    if (rawHeaders[NETWORK_ERROR_HEADER] === "1") {
      return { kind: "network_error", mockId: raw.mockId };
    }

    const buffered = await this.bufferMatch({
      status: raw.status ?? 200,
      statusText: raw.statusText,
      headers: rawHeaders,
      body: raw.body ?? new Uint8Array(),
      mockId: raw.mockId,
    });

    if (cookieHost) {
      const setCookie = buffered.headers["set-cookie"];
      if (setCookie) {
        storeResponseCookies(cookieHost, setCookie.split("\n"));
      }
    }

    return {
      kind: "full",
      mockId: buffered.mockId,
      status: buffered.status,
      statusText: buffered.statusText,
      headers: buffered.headers,
      body: buffered.body,
    };
  }

  /**
   * Consume a pending patch handle returned by `matchRequestAction()` and apply
   * response patches in Rust via `MockMatcher::apply_patches`.
   */
  applyUpstreamPatch(
    patchHandleId: string,
    status: number,
    headers: Record<string, string>,
    body: Uint8Array
  ): MatchedResult {
    return this.server.applyUpstreamPatch(patchHandleId, status, headers, body);
  }

  /**
   * Sync-first variant of `resolveRequest`: returns a `MatchOutcome` directly
   * (zero Promise / Tokio hop) when the match and handler complete synchronously.
   * @internal
   */
  resolveRequestFast(
    method: string,
    path: string,
    query?: string,
    headers?: Record<string, string>,
    body?: string | Uint8Array,
    requestId?: string,
    host?: string
  ): MatchOutcome | Promise<MatchOutcome> {
    const cookieHost = host ?? headers?.host;
    if (cookieHost && hasStoredCookies()) {
      const cookie = mergeStoredCookies(cookieHost, headers?.cookie);
      if (cookie !== undefined && cookie !== headers?.cookie) {
        headers = { ...(headers ?? { host: cookieHost }), cookie };
      }
    }

    const raw = this.server.matchRequestFast(
      method,
      path,
      query ?? null,
      headers ?? null,
      body ?? null,
      requestId ?? null,
      cookieHost ?? null
    );

    if (isThenable(raw)) {
      return Promise.resolve(raw).then((m) => this.finalizeMatch(m, cookieHost));
    }
    return this.finalizeMatch(raw, cookieHost);
  }

  /**
   * matchRequest plus the distinction the fetch/XHR patches need:
   * passthrough (real request, no unhandled warning) vs unhandled.
   * @internal
   */
  async resolveRequest(
    method: string,
    path: string,
    query?: string,
    headers?: Record<string, string>,
    body?: string | Uint8Array,
    requestId?: string,
    host?: string
  ): Promise<MatchOutcome> {
    const res = this.resolveRequestFast(
      method,
      path,
      query,
      headers,
      body,
      requestId,
      host
    );
    return isThenable(res) ? await res : res;
  }

  // ===== Patch fetch + XHR =====

  /**
   * Patch globalThis.fetch and XMLHttpRequest to intercept requests.
   * For Node.js unit tests (jest, vitest, bun test).
   *
   * @param options - Optional configuration (e.g., `onUnhandledRequest`).
   */
  apply(options?: ApplyOptions): void {
    if (this.applied) return;
    if (activeInterceptor) {
      throw new Error("Another FerrimockInterceptor is already active.");
    }

    this.onUnhandledFrame = options?.onUnhandledFrame;
    if (options?.onUnhandledRequest) {
      this.onUnhandledRequest = options.onUnhandledRequest;
    }

    const self = this;

    // -- Patch fetch --
    globalThis.fetch = async function ferrimockFetch(
      input: RequestInfo | URL,
      init?: RequestInit
    ): Promise<Response> {
      const requestId = nextRequestId();

      let currentRequest: Request | null = null;
      let startHop = 0;

      // Ultra-fast path for plain `fetch("https://...")` with no lifecycle
      // listeners and no custom init: avoids constructing `new Request(...)`,
      // `new URL(...)`, or `AbortSignal` listeners on synchronous hits.
      if (
        typeof input === "string" &&
        init === undefined &&
        !self.events.hasListeners &&
        self.cachedMockCount > 0
      ) {
        const parsed = splitHttpUrlFast(input);
        if (parsed) {
          const headers = self.cachedNeedsHeaders
            ? { host: parsed.host }
            : undefined;
          try {
            const fastRes = self.resolveRequestFast(
              "GET",
              parsed.path,
              parsed.query,
              headers,
              undefined,
              requestId,
              parsed.host
            );
            const outcome = isThenable(fastRes) ? await fastRes : fastRes;
            if (outcome.kind === "match") {
              const match = outcome.response;
              if (match.headers[NETWORK_ERROR_HEADER] === "1") {
                throw new TypeError("Failed to fetch");
              }
              const response = toResponse(match, self.server);
              const location = REDIRECT_STATUSES.has(match.status)
                ? response.headers.get("location")
                : null;
              if (!location) {
                return response;
              }
              // Follow redirect from hop 1 without double-matching hop 0.
              const nextUrl = new URL(location, input).toString();
              currentRequest = new Request(nextUrl, { method: "GET" });
              startHop = 1;
            } else if (outcome.kind === "passthrough") {
              return originalFetch(input);
            } else {
              // Unhandled: build Request only when needed by strategy.
              const req = new Request(input);
              self.handleUnhandled(req);
              return originalFetch(req);
            }
          } catch (error) {
            if (
              error instanceof TypeError &&
              error.message === "Failed to fetch"
            ) {
              throw error;
            }
            if (
              error instanceof Error &&
              error.message.startsWith("[ferrimock] Unhandled ")
            ) {
              throw error;
            }
            const err = error as Error;
            return new Response(
              JSON.stringify({
                name: err.name ?? "Error",
                message: err.message ?? String(error),
                stack: err.stack,
              }),
              {
                status: 500,
                statusText: "Unhandled Exception",
                headers: { "content-type": "application/json" },
              }
            );
          }
        }
      }

      const request = currentRequest ?? new Request(input, init);
      const userSignal =
        init?.signal ?? (input instanceof Request ? input.signal : undefined);

      // Bypass: requests marked with bypass header skip interception
      if (startHop === 0 && request.headers.has(BYPASS_HEADER)) {
        request.headers.delete(BYPASS_HEADER);
        return originalFetch(request);
      }

      if (startHop === 0) {
        self.events.emit("request:start", { request, requestId });

        // Honor an already-aborted signal before doing any work.
        if (request.signal?.aborted) {
          self.events.emit("request:end", { request, requestId });
          throw new DOMException("The operation was aborted.", "AbortError");
        }
      }

      const redirectMode = request.redirect ?? "follow";
      currentRequest = request;

      // Redirect-following loop: a mocked 3xx with `redirect: 'follow'` (the
      // default) re-enters matching against the Location target.
      for (let hop = startHop; ; hop++) {
        // Skip all match work when nothing is registered — the request is
        // guaranteed unhandled. Reads cached state (no per-request NAPI getter).
        let outcome: MatchOutcome = { kind: "unhandled" };
        if (self.cachedMockCount > 0) {
          const url = new URL(currentRequest.url);
          const method = currentRequest.method;
          const path = url.pathname;
          const query = url.search ? url.search.slice(1) : undefined;

          // Buffer the request body only when a mock could match on it.
          // Bytes, not text: binary bodies must survive the NAPI crossing.
          let body: Uint8Array | undefined;
          if (
            method !== "GET" &&
            method !== "HEAD" &&
            method !== "OPTIONS" &&
            self.cachedNeedsBody
          ) {
            try {
              body = new Uint8Array(await currentRequest.clone().arrayBuffer());
            } catch {}
          }

          // Marshal headers only when a mock could use them. The Host
          // header is not on Request.headers — inject it from the URL so
          // absolute-URL predicates (host matchers) work.
          let headers: Record<string, string> | undefined;
          if (self.cachedNeedsHeaders) {
            headers = { host: url.host };
            currentRequest.headers.forEach((v, k) => {
              headers![k] = v;
            });
          }

          try {
            const fastRes = self.resolveRequestFast(
              method,
              path,
              query,
              headers,
              body,
              requestId,
              url.host
            );
            if (isThenable(fastRes)) {
              // Reject as soon as the caller aborts, even mid-flight (delayed mocks).
              outcome = userSignal
                ? await Promise.race([
                    fastRes,
                    abortRejection(userSignal),
                  ])
                : await fastRes;
            } else {
              outcome = fastRes;
            }
          } catch (error) {
            if (error instanceof DOMException && error.name === "AbortError") {
              self.events.emit("request:end", { request, requestId });
              throw error;
            }
            // Handler threw: emit unhandledException and respond 500
            // (MSW's default unhandled-exception strategy).
            self.events.emit("unhandledException", {
              request,
              requestId,
              error: error as Error,
            });
            self.events.emit("request:end", { request, requestId });
            const err = error as Error;
            return new Response(
              JSON.stringify({
                name: err.name ?? "Error",
                message: err.message ?? String(error),
                stack: err.stack,
              }),
              {
                status: 500,
                statusText: "Unhandled Exception",
                headers: { "content-type": "application/json" },
              }
            );
          }
        }

        if (outcome.kind === "passthrough") {
          const response = await originalFetch(currentRequest);
          self.events.emit("response:bypass", { request, requestId, response });
          self.events.emit("request:end", { request, requestId });
          return response;
        }

        if (outcome.kind === "unhandled") {
          // Unhandled — pass through the already-built request (preserves body).
          self.events.emit("request:unhandled", { request, requestId });
          self.handleUnhandled(currentRequest);
          const response = await originalFetch(currentRequest);
          self.events.emit("response:bypass", { request, requestId, response });
          self.events.emit("request:end", { request, requestId });
          return response;
        }

        const match = outcome.response;
        self.events.emit("request:match", { request, requestId });

        // Network error simulation
        if (match.headers[NETWORK_ERROR_HEADER] === "1") {
          self.events.emit("request:end", { request, requestId });
          throw new TypeError("Failed to fetch");
        }

        const response = toResponse(match, self.server);

        const location = response.headers.get("location");
        if (REDIRECT_STATUSES.has(match.status) && location) {
          if (redirectMode === "error") {
            self.events.emit("request:end", { request, requestId });
            throw new TypeError("Failed to fetch: unexpected redirect");
          }
          if (redirectMode === "follow") {
            if (hop >= MAX_REDIRECTS) {
              self.events.emit("request:end", { request, requestId });
              throw new TypeError("Failed to fetch: too many redirects");
            }
            const nextUrl = new URL(location, currentRequest.url).toString();
            // 307/308 preserve method+body; 301/302/303 become GET.
            const keepMethod = match.status === 307 || match.status === 308;
            const nextMethod = keepMethod ? currentRequest.method : "GET";
            const nextInit: RequestInit = {
              method: nextMethod,
              headers: currentRequest.headers,
              redirect: redirectMode,
              signal: currentRequest.signal,
            };
            if (keepMethod && nextMethod !== "GET" && nextMethod !== "HEAD") {
              try {
                nextInit.body = await currentRequest.clone().text();
              } catch {}
            }
            currentRequest = new Request(nextUrl, nextInit);
            continue; // re-match the redirect target
          }
          // redirectMode === "manual": return the 3xx response as-is.
        }

        self.events.emit("response:mocked", { request, requestId, response });
        self.events.emit("request:end", { request, requestId });
        return response;
      }
    };

    // -- Patch XMLHttpRequest --
    if (OriginalXHR) {
      patchXHR(self);
    }

    // -- Intercept Node http/https ClientRequest --
    // The http client follows redirects itself (re-entering this interceptor),
    // so this handler only needs match → respond / passthrough.
    const clientRequest = new ClientRequestInterceptor();
    clientRequest.on("request", async ({ request, controller, requestId }) => {
      if (request.headers.has(BYPASS_HEADER)) {
        request.headers.delete(BYPASS_HEADER);
        return; // passthrough to the real network
      }

      self.events.emit("request:start", { request, requestId });

      const url = new URL(request.url);
      const method = request.method;

      const unhandled = () => {
        self.events.emit("request:unhandled", { request, requestId });
        try {
          self.handleUnhandled(request);
        } catch (error) {
          self.events.emit("request:end", { request, requestId });
          controller.errorWith(error as Error);
        }
      };

      if (self.cachedMockCount === 0) {
        unhandled();
        return;
      }

      let body: Uint8Array | undefined;
      if (
        method !== "GET" &&
        method !== "HEAD" &&
        method !== "OPTIONS" &&
        self.cachedNeedsBody
      ) {
        try {
          body = new Uint8Array(await request.clone().arrayBuffer());
        } catch {}
      }
      let headers: Record<string, string> | undefined;
      if (self.cachedNeedsHeaders) {
        headers = { host: url.host };
        request.headers.forEach((v, k) => {
          headers![k] = v;
        });
      }

      let outcome: MatchOutcome;
      try {
        outcome = await self.resolveRequest(
          method,
          url.pathname,
          url.search ? url.search.slice(1) : undefined,
          headers,
          body,
          requestId,
          url.host
        );
      } catch (error) {
        self.events.emit("unhandledException", {
          request,
          requestId,
          error: error as Error,
        });
        self.events.emit("request:end", { request, requestId });
        controller.respondWith(
          new Response(
            JSON.stringify({
              name: (error as Error).name ?? "Error",
              message: (error as Error).message ?? String(error),
              stack: (error as Error).stack,
            }),
            {
              status: 500,
              statusText: "Unhandled Exception",
              headers: { "content-type": "application/json" },
            }
          )
        );
        return;
      }

      if (outcome.kind === "passthrough") {
        return; // real network; the "response" hook emits response:bypass
      }
      if (outcome.kind === "unhandled") {
        unhandled();
        return;
      }

      const match = outcome.response;
      self.events.emit("request:match", { request, requestId });

      if (match.headers[NETWORK_ERROR_HEADER] === "1") {
        self.events.emit("request:end", { request, requestId });
        controller.errorWith(new TypeError("Failed to fetch"));
        return;
      }
      controller.respondWith(toResponse(match, self.server));
    });
    // Response hook fires for both mocked and passthrough responses —
    // the single place response:mocked/response:bypass + request:end can
    // cover every ClientRequest outcome.
    clientRequest.on(
      "response",
      ({ response, responseType, request, requestId }) => {
        self.events.emit(
          responseType === "mock" ? "response:mocked" : "response:bypass",
          { request, requestId, response }
        );
        self.events.emit("request:end", { request, requestId });
      }
    );
    clientRequest.apply();
    this.clientRequest = clientRequest;

    this.activate();
  }

  /**
   * Take WebSocket connections and answer for this process or page. Requests
   * come from `apply()`, or in a browser from the service worker.
   * @internal
   */
  activate(options?: ApplyOptions): void {
    if (activeInterceptor) {
      throw new Error("Another FerrimockInterceptor is already active.");
    }
    if (options) {
      this.onUnhandledFrame = options.onUnhandledFrame;
      this.onUnhandledRequest = options.onUnhandledRequest ?? this.onUnhandledRequest;
    }
    const webSocket = new WebSocketInterceptor();
    webSocket.on("connection", (connection) => {
      this.handleWsConnection(connection);
    });
    webSocket.apply();
    this.webSocket = webSocket;

    activeInterceptor = this;
    this.applied = true;
    setInterceptorActive(true);
  }

  /**
   * The `ws.link` handlers for a connection to `url`, for adapters that bring
   * their own sockets.
   * @internal
   */
  matchWebSocket(url: URL): Array<{ handler: WebSocketHandler; params: PathParams }> {
    // MSW's socket.io compatibility rewrite.
    const target = new URL(url.href);
    target.pathname = target.pathname.replace(/^\/socket\.io\//, "/");
    return this.server.matchWsConnections(target.href).flatMap((match) => {
      const handler = getWsHandler(match.mockId);
      return handler ? [{ handler, params: match.params }] : [];
    });
  }

  private handleWsConnection(connection: WebSocketConnectionData): void {
    const clientUrl =
      connection.client.url instanceof URL
        ? new URL(connection.client.url.href)
        : new URL(String(connection.client.url));
    this.events.emit("websocket:connection", { url: clientUrl, connection });
    // Every match's listeners run against the same connection (MSW semantics).
    const matches = this.matchWebSocket(clientUrl);
    for (const { handler, params } of matches) {
      handler.run(connection, params);
    }
    if (matches.length > 0) {
      return;
    }

    // Unhandled connection: run the strategy against a synthetic
    // upgrade request (MSW shape), then auto-passthrough.
    const request = new Request(connection.client.url, {
      headers: { connection: "upgrade", upgrade: "websocket" },
    });
    try {
      this.handleUnhandled(request, new WebSocketNetworkFrame({ connection }));
    } catch (error) {
      const errorEvent = new Event("error");
      Object.defineProperty(errorEvent, "cause", {
        enumerable: true,
        configurable: false,
        value: error,
      });
      connection.client.socket.dispatchEvent(errorEvent);
      return; // "error" strategy: no passthrough
    }
    connection.server.connect();
  }

  // ===== MSW-compatible server methods =====

  /**
   * Add runtime handlers (MSW's `server.use()`).
   * Runtime handlers take priority over initial handlers.
   */
  use(...handlers: AnyHandler[]): void {
    if (handlers.length > 0) {
      this.server.use(toEngineHandlers(handlers));
    }
    this.syncState();
  }

  /**
   * Re-enable consumed one-time handlers (MSW's `server.restoreHandlers()`).
   */
  restoreHandlers(): void {
    this.server.restoreHandlers();
    this.syncState();
  }

  /**
   * List all registered handlers (MSW's `server.listHandlers()`).
   * Entries carry MSW's handler surface: `info.header` ("GET /users/:id",
   * "query GetUser (origin: *)") and `isUsed`.
   */
  listHandlers(): ListedHandler[] {
    return this.server.listHandlers().map((h) => {
      const info: ListedHandler["info"] = {};
      if (h.header !== undefined) {
        info.header = h.header;
        if (h.header === h.pattern) {
          // GraphQL patterns arrive as MSW's full header display.
          const parsed = /^(query|mutation|all)(?: (.+?))? \(origin: .+\)$/.exec(
            h.header
          );
          if (parsed) {
            info.operationType = parsed[1];
            if (parsed[2]) info.operationName = parsed[2];
          }
        } else if (h.pattern !== undefined) {
          info.path = h.pattern;
          info.method = h.methods[0] ?? "/.+/";
        }
      }
      return {
        id: h.id,
        methods: h.methods,
        enabled: h.enabled,
        kind: h.kind as "websocket" | undefined,
        isUsed: this.usedMockIds.has(h.id),
        info,
      };
    });
  }

  /**
   * Create an isolated handler scope (MSW's `server.boundary()`).
   *
   * Handlers added inside the boundary callback are automatically removed
   * when the callback settles (async callbacks clean up after the
   * returned promise resolves or rejects, not when it is created).
   */
  boundary<Args extends any[], R>(
    callback: (...args: Args) => R
  ): (...args: Args) => R {
    return (...args: Args): R => {
      // Snapshot current handler IDs
      const before = new Set(this.server.listHandlers().map((h) => h.id));

      const cleanup = () => {
        // Remove handlers that were added during the callback
        for (const handler of this.server.listHandlers()) {
          if (!before.has(handler.id)) {
            this.server.removeMock(handler.id);
          }
        }
        this.pruneWsDispatch();
        this.syncState();
      };

      let result: R;
      try {
        result = callback(...args);
      } catch (error) {
        cleanup();
        throw error;
      }

      if (
        result !== null &&
        typeof result === "object" &&
        typeof (result as { then?: unknown }).then === "function"
      ) {
        return (result as unknown as Promise<unknown>).finally(
          cleanup
        ) as unknown as R;
      }
      cleanup();
      return result;
    };
  }

  /** Requests a mock has served since the last reset. */
  matchCount(id: string): number {
    return this.server.matchCount(id);
  }

  /** Match counts for every mock that served at least one request. */
  matchCounts(): Array<{ mockId: string; count: number }> {
    return this.server.matchCounts();
  }

  /** Reset every match count — call between tests. */
  resetMatchCounts(): void {
    this.server.resetMatchCounts();
  }

  /** Coverage report across all registered mocks. */
  coverage(): CoverageReport {
    return this.server.coverage() as CoverageReport;
  }

  /** Unmatched requests recorded so far. */
  unmatched(): UnmatchedReport {
    return this.server.unmatched() as UnmatchedReport;
  }

  /** Toggle recording of unmatched requests. */
  setTrackUnmatched(enabled: boolean): void {
    this.server.setTrackUnmatched(enabled);
  }

  /** Clear recorded unmatched requests. */
  resetUnmatched(): void {
    this.server.resetUnmatched();
  }

  /** Assert that `id` satisfied an exact count or expectation. Throws on mismatch. */
  verify(id: string, expected: number | VerifyExpectation): number {
    if (typeof expected === "number") {
      return this.server.verify(id, expected);
    }
    return this.server.verifyExpectation(id, expected);
  }

  /**
   * Run formal verification over all registered mocks, specs, and state machines.
   *
   * Distinct from `verify(id, expected)`, which asserts runtime call counts.
   */
  check(options?: CheckOptions): CheckReport {
    const json = this.server.check(options ? JSON.stringify(options) : null);
    return JSON.parse(json) as CheckReport;
  }

  /** Enable per-request call tracking for a specific mock ID. */
  enableCallTracking(id: string, maxCalls?: number): void {
    this.server.enableCallTracking(id, maxCalls ?? null);
  }

  /** Disable per-request call tracking for a specific mock ID. */
  disableCallTracking(id: string): void {
    this.server.disableCallTracking(id);
  }

  /** Return recorded calls for a specific mock ID. */
  calls(id: string): MockCallInfo[] {
    return this.server.getCalls(id);
  }

  /** Clear recorded calls for a specific mock ID, or all tracked mocks if omitted. */
  clearCalls(id?: string): void {
    this.server.clearCalls(id ?? null);
  }

  /** Explain why a request matched or failed to match every registered mock. */
  explain(req: ExplainRequest): ExplainReport {
    let path = req.path ?? "/";
    let query = req.query;
    let headers = req.headers;

    const rawUrl =
      req.url ??
      (path.startsWith("http://") || path.startsWith("https://")
        ? path
        : undefined);
    if (rawUrl) {
      const parsed = new URL(rawUrl);
      path = parsed.pathname;
      if (query === undefined && parsed.search) {
        query = parsed.search.slice(1);
      }
      if (!headers?.host) {
        headers = { host: parsed.host, ...headers };
      }
    } else if (query === undefined) {
      const qIdx = path.indexOf("?");
      if (qIdx !== -1) {
        query = path.slice(qIdx + 1) || undefined;
        path = path.slice(0, qIdx) || "/";
      }
    }

    return this.server.explain(
      req.method,
      path,
      query ?? null,
      headers ?? null,
      req.body ?? null
    ) as ExplainReport;
  }

  /** Suggest safe widenings for existing mocks based on recorded unmatched requests. */
  suggestions(): Suggestion[] {
    return this.server.suggestions() as Suggestion[];
  }

  /** Host scope of currently enabled mocks. */
  interceptScope(): InterceptScope {
    const scope = this.server.interceptScope();
    return {
      mode: scope.mode as InterceptScope["mode"],
      hosts: scope.hosts,
    };
  }

  /** Reset all state machine instances and transition coverage. */
  resetMachines(): void {
    this.server.resetMachines();
  }

  /** Reset all per-mock chaos sequence counters so seeded faults replay identically. */
  resetChaos(): void {
    this.server.resetChaos();
  }

  /** Current state of a machine instance, or `undefined` if the machine is not declared. */
  machineState(machine: string, key?: string): string | undefined {
    return this.server.machineState(machine, key ?? null) ?? undefined;
  }

  /** Whether an event can fire from a machine instance's current state. */
  machineCan(machine: string, event: string, key?: string): boolean {
    return this.server.machineCan(machine, event, key ?? null);
  }

  /** Fire an event on a machine instance, returning the transition outcome. */
  machineFire(machine: string, event: string, key?: string): MachineFireResult {
    return this.server.machineFire(machine, event, key ?? null) as MachineFireResult;
  }

  /** Force-set a machine instance to a declared state. */
  machineSet(machine: string, key: string, state: string): void {
    this.server.machineSet(machine, key, state);
  }

  /** State and transition coverage across all declared machines. */
  machineCoverage(): MachineCoverageReport {
    return this.server.machineCoverage() as MachineCoverageReport;
  }

  // ===== Unhandled request handling =====

  /** @internal */
  handleUnhandled(request: Request, frame: NetworkFrame = new HttpNetworkFrame({ request })): void {
    const msg = `[ferrimock] Unhandled ${request.method} ${request.url}`;
    if (typeof this.onUnhandledFrame === "function") {
      this.onUnhandledFrame({
        frame,
        defaults: {
          warn() { console.warn(msg); },
          error() { throw new Error(msg); },
        },
      });
      return;
    }
    const strategy = this.onUnhandledFrame ?? this.onUnhandledRequest;

    if (strategy === "bypass") return;
    if (strategy === "warn") {
      console.warn(msg);
      return;
    }
    if (strategy === "error") {
      throw new Error(msg);
    }
    if (typeof strategy === "function") {
      strategy(request, {
        warning() { console.warn(msg); },
        error() { throw new Error(msg); },
      });
    }
  }

  /** Restore original fetch, XMLHttpRequest, and WebSocket. */
  dispose(): void {
    if (!this.applied) return;
    globalThis.fetch = originalFetch;
    if (OriginalXHR) {
      (globalThis as any).XMLHttpRequest = OriginalXHR;
    }
    this.clientRequest?.dispose();
    this.clientRequest = null;
    this.webSocket?.dispose();
    this.webSocket = null;
    activeInterceptor = null;
    this.applied = false;
    setInterceptorActive(false);
  }

  // ===== Generic handler for adapters =====

  /**
   * Get a generic handler function for use by framework adapters.
   * Takes a request-like object, returns a response or null.
   */
  createHandler(): (req: {
    method: string;
    url: string;
    headers?: Record<string, string>;
    body?: string | Uint8Array;
  }) => Promise<MatchedResult | null> {
    const self = this;
    return async (req) => {
      const url = new URL(req.url);
      const headers = req.headers ? { host: url.host, ...req.headers } : undefined;
      return self.matchRequest(
        req.method,
        url.pathname,
        url.search ? url.search.slice(1) : undefined,
        headers,
        req.body
      );
    };
  }
}

// ===== XMLHttpRequest patching =====

function patchXHR(interceptor: FerrimockInterceptor): void {
  if (!OriginalXHR) return;

  const MockXHR = function (this: any) {
    const xhr = new OriginalXHR!();
    let _method = "GET";
    let _url = "";
    let _headers: Record<string, string> = {};
    let _body: string | Uint8Array | undefined;

    const origOpen = xhr.open.bind(xhr);
    xhr.open = function (
      method: string,
      url: string,
      async_?: boolean,
      ...rest: any[]
    ) {
      _method = method;
      _url = url;
      _headers = {};
      // An explicit `undefined` would mean a synchronous request.
      return origOpen(method, url, async_ ?? true, ...rest);
    };

    const origSetHeader = xhr.setRequestHeader.bind(xhr);
    xhr.setRequestHeader = function (name: string, value: string) {
      _headers[name.toLowerCase()] = value;
      return origSetHeader(name, value);
    };

    const origSend = xhr.send.bind(xhr);
    xhr.send = function (body?: any) {
      if (body == null) {
        _body = undefined;
      } else if (body instanceof ArrayBuffer) {
        _body = new Uint8Array(body);
      } else if (ArrayBuffer.isView(body)) {
        _body = new Uint8Array(body.buffer, body.byteOffset, body.byteLength);
      } else {
        _body = String(body);
      }

      let url: URL;
      try {
        url = new URL(_url);
      } catch {
        try {
          url = new URL(_url, "http://localhost");
        } catch {
          return origSend(body);
        }
      }

      const path = url.pathname;
      const query = url.search ? url.search.slice(1) : undefined;
      _headers["host"] ??= url.host;

      const requestId = nextRequestId();
      const eventsRequest = new Request(url.toString(), {
        method: _method,
        headers: _headers,
        body:
          _body !== undefined && _method !== "GET" && _method !== "HEAD"
            ? (_body as BodyInit)
            : undefined,
      });
      interceptor.events.emit("request:start", {
        request: eventsRequest,
        requestId,
      });

      interceptor
        .resolveRequest(_method, path, query, _headers, _body, requestId, url.host)
        .then(async (outcome) => {
          if (outcome.kind === "passthrough") {
            interceptor.events.emit("request:end", {
              request: eventsRequest,
              requestId,
            });
            origSend(body);
            return;
          }
          if (outcome.kind === "unhandled") {
            interceptor.events.emit("request:unhandled", {
              request: eventsRequest,
              requestId,
            });
            try {
              interceptor.handleUnhandled(eventsRequest);
            } catch {
              interceptor.events.emit("request:end", {
                request: eventsRequest,
                requestId,
              });
              xhr.dispatchEvent(new ProgressEvent("error"));
              xhr.dispatchEvent(new ProgressEvent("loadend"));
              return;
            }
            interceptor.events.emit("request:end", {
              request: eventsRequest,
              requestId,
            });
            origSend(body);
            return;
          }

          const match = await interceptor.bufferMatch(outcome.response);
          interceptor.events.emit("request:match", {
            request: eventsRequest,
            requestId,
          });

          if (match.headers[NETWORK_ERROR_HEADER] === "1") {
            interceptor.events.emit("request:end", {
              request: eventsRequest,
              requestId,
            });
            xhr.dispatchEvent(new ProgressEvent("error"));
            xhr.dispatchEvent(new ProgressEvent("loadend"));
            return;
          }

          const setProp = (k: string, v: unknown) =>
            Object.defineProperty(xhr, k, {
              value: v,
              writable: true,
              configurable: true,
            });

          setProp("status", match.status);
          setProp(
            "statusText",
            match.statusText ?? STATUS_TEXT[match.status] ?? ""
          );

          const headerStr = Object.entries(match.headers)
            .map(([k, v]) => `${k}: ${v}`)
            .join("\r\n");
          xhr.getAllResponseHeaders = () => headerStr;
          xhr.getResponseHeader = (name: string) =>
            match.headers[name.toLowerCase()] ?? null;

          // Honor responseType for `response`; `responseText` is text-only.
          const responseType: string = xhr.responseType || "";
          const isText = responseType === "" || responseType === "text";
          const bodyText =
            isText || responseType === "json"
              ? new TextDecoder().decode(match.body)
              : "";
          setProp("responseText", isText ? bodyText : "");

          let responseValue: unknown;
          switch (responseType) {
            case "json":
              try {
                responseValue = JSON.parse(bodyText);
              } catch {
                responseValue = null;
              }
              break;
            case "arraybuffer":
              responseValue = match.body.buffer.slice(
                match.body.byteOffset,
                match.body.byteOffset + match.body.byteLength
              );
              break;
            case "blob":
              responseValue = new Blob([match.body as BlobPart], {
                type: match.headers["content-type"] ?? "",
              });
              break;
            default:
              responseValue = bodyText;
          }
          setProp("response", responseValue);

          // Progress through the readyState lifecycle, dispatching once each.
          // dispatchEvent also invokes the matching on* handler (event-handler
          // IDL attribute), so we do NOT call on* explicitly (avoids double-fire).
          for (const rs of [2, 3, 4]) {
            setProp("readyState", rs);
            xhr.dispatchEvent(new Event("readystatechange"));
          }
          xhr.dispatchEvent(new ProgressEvent("load"));
          xhr.dispatchEvent(new ProgressEvent("loadend"));

          interceptor.events.emit("response:mocked", {
            request: eventsRequest,
            requestId,
            response: toResponse(match),
          });
          interceptor.events.emit("request:end", {
            request: eventsRequest,
            requestId,
          });
        })
        .catch((error) => {
          interceptor.events.emit("unhandledException", {
            request: eventsRequest,
            requestId,
            error: error as Error,
          });
          interceptor.events.emit("request:end", {
            request: eventsRequest,
            requestId,
          });
          origSend(body);
        });
    };

    return xhr;
  } as any;

  MockXHR.UNSENT = 0;
  MockXHR.OPENED = 1;
  MockXHR.HEADERS_RECEIVED = 2;
  MockXHR.LOADING = 3;
  MockXHR.DONE = 4;

  (globalThis as any).XMLHttpRequest = MockXHR;
}
