/**
 * The interface of `@ferrimock/node` over the WebAssembly engine.
 *
 * The browser build replaces the addon with this file, so everything above it
 * is the code that runs in Node. Handlers are described when they are made and
 * reach the engine once it is loaded; their functions never leave the page.
 */

import type { Engine } from "../../wasm/ferrimock_wasm.js";
import { engine, load, type WasmSource, onceLoaded } from "./engine.js";

type Resolver = (info: any) => unknown;
type Target = string | RegExp;

interface Spec {
  id: string;
  kind: "http" | "sse" | "query" | "mutation" | "operation" | "webSocket" | "serve";
  method?: string;
  target?: string;
  regex?: { source: string; flags: string };
  endpoint?: string;
  times?: number;
  runtime?: boolean;
  /** What `serve` was called with. */
  written?: unknown;
}

let made = 0;

export class RequestHandler {
  readonly id: string;
  constructor(
    readonly spec: Spec,
    readonly pattern: string,
    readonly resolver: Resolver
  ) {
    this.id = spec.id;
  }
}

function describe(kind: Spec["kind"], target: Target | undefined, rest: Partial<Spec>): Spec {
  const id = `handler:${kind}-${++made}`;
  return target instanceof RegExp
    ? { id, kind, regex: { source: target.source, flags: target.flags }, ...rest }
    : { id, kind, target, ...rest };
}

interface Options {
  once?: boolean;
  times?: number;
}

const timesOf = (options?: Options) => options?.times ?? (options?.once ? 1 : undefined);

const httpMethod = (method?: string) => (path: Target, resolver: Resolver, options?: Options) =>
  new RequestHandler(describe("http", path, { method, times: timesOf(options) }), String(path), resolver);

export const http = {
  get: httpMethod("GET"),
  post: httpMethod("POST"),
  put: httpMethod("PUT"),
  delete: httpMethod("DELETE"),
  patch: httpMethod("PATCH"),
  head: httpMethod("HEAD"),
  options: httpMethod("OPTIONS"),
  all: httpMethod(),
};

const operation = (kind: "query" | "mutation") =>
  (name: Target, resolver: Resolver, options?: Options, endpoint?: string) =>
    new RequestHandler(
      describe(kind, name, { endpoint, times: timesOf(options) }),
      `${kind} ${name} (origin: ${endpoint ?? "*"})`,
      resolver
    );

export const graphql = {
  query: operation("query"),
  mutation: operation("mutation"),
  operation: (resolver: Resolver, options?: Options, endpoint?: string) =>
    new RequestHandler(
      describe("operation", undefined, { endpoint, times: timesOf(options) }),
      `all (origin: ${endpoint ?? "*"})`,
      resolver
    ),
};

export const sse = (path: Target, resolver: Resolver, options?: Options) =>
  new RequestHandler(describe("sse", path, { method: "GET", times: timesOf(options) }), String(path), resolver);

export const ws = {
  handler: (url: Target, dispatch: Resolver) =>
    new RequestHandler(describe("webSocket", url, {}), String(url), dispatch),
};

/** Generators by name. An unknown one fails when it is called, as in a template. */
export const fake: any = new Proxy(
  {},
  {
    get: (_, name) =>
      typeof name === "string" ? (args?: unknown) => engine().fake(snake(name), args) : undefined,
  }
);

const snake = (name: string) => name.replace(/[A-Z]/g, (letter) => `_${letter.toLowerCase()}`);

export const machine = {
  define: (name: string, states: unknown) => onceLoaded(() => engine().StateMachines.define(name, states)),
  state: (name: string, key: string) => engine().StateMachines.state(name, key),
  can: (name: string, event: string, key: string, guard: (name: string) => unknown) =>
    engine().StateMachines.can(name, event, key, guard),
  fire: (name: string, event: string, key: string, guard: (name: string) => unknown) =>
    engine().StateMachines.fire(name, event, key, guard),
  set: (name: string, key: string, state: string) => engine().StateMachines.set(name, key, state),
  guard: (name: string, guard: string, expression: string) =>
    onceLoaded(() => engine().StateMachines.guard(name, guard, expression)),
  coverage: () => engine().StateMachines.coverage(),
  reset: () => engine().StateMachines.reset(),
};

export const presign = (url: string, options: unknown): string => engine().presign(url, options);
export const presignForm = (url: string, options: unknown) => engine().presignForm(url, options);

export const world = {
  // Types are declared at the top of a file, before there is an engine.
  define: (block: unknown) => onceLoaded(() => engine().Entities.define(block)),
  types: () => engine().Entities.types(),
  count: (entity: string) => engine().Entities.count(entity),
  get: (entity: string, key: string) => engine().Entities.get(entity, key),
  // The engine makes the mocks when it is there. Until then this is one handler
  // for all of them.
  serve: (what: string, options: { at?: string }) => [
    new RequestHandler(
      { id: `handler:serve-${++made}`, kind: "serve", written: { what, options } },
      options.at ?? "",
      () => undefined
    ),
  ],
  list: (entity: string, options?: unknown) => engine().Entities.list(entity, options),
  related: (entity: string, key: string, field: string, options?: unknown) =>
    engine().Entities.related(entity, key, field, options),
  create: (entity: string, values?: unknown) => engine().Entities.create(entity, values),
  update: (entity: string, key: string, values?: unknown) => engine().Entities.update(entity, key, values),
  replace: (entity: string, key: string, values?: unknown) => engine().Entities.replace(entity, key, values),
  delete: (entity: string, key: string) => engine().Entities.remove(entity, key),
  reset: () => engine().Entities.reset(),
  pendingWrites: () => engine().Entities.pendingWrites(),
};

const elsewhere = (what: string) => () => {
  throw new Error(`${what} runs in Node or in the ferrimock command, not in a browser`);
};

/** The namespaces a browser has no counterpart for, so that importing one says why. */
const absent = (what: string): any => new Proxy({}, { get: () => elsewhere(what) });
export const mcp = absent("`mcp`");
export const ai = absent("`ai`");

interface Matched {
  status: number;
  statusText?: string;
  headers: Record<string, string>;
  body: Uint8Array;
  mockId: string;
  sseStreamId?: string;
}

function cookiesOf(header?: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const pair of header?.split(";") ?? []) {
    const at = pair.indexOf("=");
    if (at > 0) out[pair.slice(0, at).trim()] = decode(pair.slice(at + 1).trim());
  }
  return out;
}

function decode(text: string): string {
  try {
    return decodeURIComponent(text);
  } catch {
    return text;
  }
}

/** Requests being answered, by id, for the resolvers that look at them. */
export const originals = new Map<string, Request>();

const nothing = new Uint8Array();

export class FerrimockServer {
  private engine: Engine | undefined;
  /** What was asked for before the engine was there. */
  private waiting: Array<(engine: Engine) => void> = [];
  private readonly handlers = new Map<string, RequestHandler>();

  /** Fetch the engine and do what was asked for until then. */
  async load(source?: WasmSource): Promise<void> {
    await load(source);
    if (this.engine) return;
    const made = new (engine().Engine)();
    this.engine = made;
    for (const task of this.waiting.splice(0)) task(made);
  }

  private get ready(): Engine {
    if (!this.engine) throw new Error("the worker is not started: call `await worker.start()` first");
    return this.engine;
  }

  private whenReady(task: (engine: Engine) => void): void {
    if (this.engine) task(this.engine);
    else this.waiting.push(task);
  }

  private add(handlers: RequestHandler[], runtime: boolean): void {
    for (const handler of handlers) this.handlers.set(handler.id, handler);
    const specs = handlers.map((handler) => handler.spec);
    this.whenReady((engine) => engine.addHandlers(specs, runtime));
  }

  useHandlers(handlers: RequestHandler[]): void {
    this.add(handlers, false);
  }

  use(handlers: RequestHandler[]): void {
    this.add(handlers, true);
  }

  resetHandlers(): void {
    this.handlers.clear();
    this.whenReady((engine) => void engine.removeHandlers(false));
  }

  resetRuntimeHandlers(): void {
    this.whenReady((engine) => {
      for (const id of engine.removeHandlers(true)) this.handlers.delete(id);
    });
  }

  restoreHandlers(): void {
    this.whenReady((engine) => engine.restoreHandlers());
  }

  async loadMockFile(url: string): Promise<number> {
    return this.ready.loadFile(url);
  }

  loadMocks(): Promise<number> {
    return Promise.reject(new Error("a URL cannot be listed: pass the files, as `import.meta.glob` gives them"));
  }

  addMock(config: unknown): Promise<string> {
    return this.ready.addMock(config);
  }

  removeMock(id: string): boolean {
    this.handlers.delete(id);
    return this.ready.removeMock(id);
  }

  get mockCount(): number {
    return this.engine ? this.engine.mockCount : this.handlers.size;
  }

  get needsRequestBody(): boolean {
    return true;
  }

  get needsRequestHeaders(): boolean {
    return true;
  }

  async matchRequestFast(
    method: string,
    path: string,
    query: string | null,
    headers: Record<string, string> | null,
    body: string | Uint8Array | null,
    requestId: string | null,
    host: string | null
  ): Promise<Matched | null> {
    const bytes = typeof body === "string" ? new TextEncoder().encode(body) : (body ?? undefined);
    let exclude: string[] = [];
    for (;;) {
      const found = await this.ready.answer(
        method, path, query ?? undefined, headers ?? {}, bytes, host ?? undefined, exclude
      );
      if (!found) return null;
      switch (found.kind) {
        case "passthrough":
          return { status: 200, headers: { "x-ferrimock-passthrough": "1" }, body: nothing, mockId: "" };
        case "error":
          return { status: 0, headers: { "x-ferrimock-network-error": "1" }, body: nothing, mockId: found.mockId };
        case "response":
          return {
            status: found.status,
            headers: found.headers,
            body: found.body,
            mockId: found.mockId,
            sseStreamId: found.streamId,
          };
      }
      const handler = this.handlers.get(found.mockId);
      const answer: any = await handler?.resolver(
        info(handler.spec.kind, { method, path, query, headers, bytes, host, requestId, params: found.params })
      );
      if (answer === null || answer === undefined) {
        this.ready.decline(found.mockId);
        exclude = [...found.exclude, found.mockId];
        continue;
      }
      const given = answer.bodyBytes ?? answer.body ?? nothing;
      return {
        status: answer.status ?? 200,
        statusText: answer.statusText,
        headers: answer.headers ?? {},
        body: typeof given === "string" ? new TextEncoder().encode(given) : given,
        mockId: found.mockId,
      };
    }
  }

  matchRequestAction(): never {
    return elsewhere("matchRequestAction")();
  }

  matchWsConnections(url: string): Array<{ mockId: string; params: Record<string, string | string[]> }> {
    return this.engine ? this.engine.matchSockets(url) : [];
  }

  readSseChunk(id: string): Promise<Uint8Array | null> {
    return this.ready.readStream(id).then((chunk) => chunk ?? null);
  }

  closeSseStream(id: string): void {
    this.engine?.closeStream(id);
  }

  listHandlers(): any[] {
    const mocks: any[] = this.engine
      ? this.engine.listMocks()
      : [...this.handlers.values()].map(({ id, spec }) => ({
          id, methods: spec.method ? [spec.method] : [], enabled: true, matchCount: 0,
        }));
    return mocks.map((mock) => {
      const handler = this.handlers.get(mock.id);
      const pattern: string | undefined = handler?.pattern ?? mock.path ?? undefined;
      const isGraphql = handler && ["query", "mutation", "operation"].includes(handler.spec.kind);
      return {
        ...mock,
        kind: handler?.spec.kind === "webSocket" ? "websocket" : undefined,
        pattern,
        header: isGraphql ? pattern : pattern && `${mock.methods[0] ?? "/.+/"} ${pattern}`,
      };
    });
  }

  matchCount(id: string): number {
    return this.ready.matchCount(id);
  }

  matchCounts(): Array<{ mockId: string; count: number }> {
    return this.ready.matchCounts();
  }

  resetMatchCounts(): void {
    this.ready.resetMatchCounts();
  }

  verify(id: string, count: number): number {
    return this.ready.verify(id, count, count);
  }

  verifyExpectation(id: string, expected: { exactly?: number; atLeast?: number; atMost?: number }): number {
    const { exactly, atLeast, atMost } = expected;
    return exactly === undefined
      ? this.ready.verify(id, atLeast ?? 0, atMost)
      : this.ready.verify(id, exactly, exactly);
  }

  coverage(): any {
    return this.ready.coverage();
  }

  unmatched(): any {
    return this.ready.unmatched();
  }

  resetUnmatched(): void {
    this.ready.resetUnmatched();
  }

  setTrackUnmatched(enabled: boolean): void {
    this.whenReady((engine) => engine.setTrackUnmatched(enabled));
  }

  check = elsewhere("`check`");
}

interface Asked {
  method: string;
  path: string;
  query: string | null;
  headers: Record<string, string> | null;
  bytes: Uint8Array | undefined;
  host: string | null;
  requestId: string | null;
  params: Record<string, string | string[]>;
}

/** What a resolver is given. */
function info(kind: Spec["kind"], asked: Asked): unknown {
  const cookies = cookiesOf(asked.headers?.cookie);
  const common = {
    cookies,
    requestId: asked.requestId ?? "",
    get request() {
      const original = asked.requestId ? originals.get(asked.requestId) : undefined;
      if (!original) throw new Error("this request is over");
      return original.clone();
    },
  };
  if (kind === "query" || kind === "mutation" || kind === "operation") {
    const sent = asked.bytes?.length
      ? JSON.parse(new TextDecoder().decode(asked.bytes))
      : Object.fromEntries(new URLSearchParams(asked.query ?? ""));
    const variables = typeof sent.variables === "string" ? JSON.parse(sent.variables) : (sent.variables ?? {});
    const named = /\b(?:query|mutation)\s+([_A-Za-z]\w*)/.exec(sent.query ?? "")?.[1];
    return Object.assign(common, { query: sent.query ?? "", variables, operationName: sent.operationName ?? named ?? "" });
  }
  return Object.assign(common, { params: asked.params });
}
