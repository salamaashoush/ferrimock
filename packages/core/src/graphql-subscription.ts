/**
 * GraphQL subscriptions over WebSocket, for `graphql.link(url).subscription()`.
 *
 * Speaks `graphql-transport-ws` (the graphql-ws library) and the older
 * `graphql-ws` protocol (subscriptions-transport-ws). A client runs any number
 * of subscriptions over one connection, and each finds its own handler; one
 * that finds none goes to the original server.
 */

import type { PathParams } from "./msw-compat.js";
import { WebSocketHandler, type WebSocketConnection } from "./ws.js";

export interface GraphQLExecutionResult {
  data?: Record<string, unknown> | null;
  errors?: ReadonlyArray<{ message: string } & Record<string, unknown>>;
  extensions?: Record<string, unknown>;
}

export interface GraphQLSubscriptionInfo {
  subscription: GraphQLSubscription;
  operationName: string;
  /** The request that opened the connection. */
  request: Request;
  params: PathParams;
  /** Run `cleanup` once this subscription ends, whoever ends it. */
  finalize(cleanup: () => void): void;
}

export type GraphQLSubscriptionResolver = (info: GraphQLSubscriptionInfo) => void | Promise<void>;

/** An operation by name, by pattern, or as the document that defines it. */
export type GraphQLOperationName = string | RegExp | GraphQLDocument;

export interface GraphQLDocument {
  readonly definitions: ReadonlyArray<{ readonly kind: string; readonly name?: { readonly value: string } }>;
}

/** @internal The name in a generated document, or what was given. */
export function operationNameOf(operation: GraphQLOperationName): string | RegExp {
  if (typeof operation === "string" || operation instanceof RegExp) return operation;
  const name = operation.definitions.find((d) => d.kind === "OperationDefinition")?.name?.value;
  if (name === undefined) {
    throw new TypeError("the document has no named operation; use `operation()` for anonymous ones");
  }
  return name;
}

interface Message {
  id?: string;
  type: string;
  payload?: any;
}

interface Registered {
  name: string | RegExp;
  resolver: GraphQLSubscriptionResolver;
  once: boolean;
  used: boolean;
  params: PathParams;
}

/** The original server's side of a subscription that was passed through. */
export class PassthroughSubscription extends EventTarget {
  constructor(private readonly stop: () => void) {
    super();
  }

  /** Stop the original subscription. */
  unsubscribe(): void {
    this.stop();
  }
}

export class GraphQLSubscription {
  readonly query: string;
  readonly variables: Record<string, any>;
  readonly extensions: Record<string, unknown>;
  private readonly cleanups: Array<() => void> = [];
  /** @internal */
  ended = false;

  /** @internal */
  constructor(
    readonly id: string,
    payload: any,
    private readonly session: Session
  ) {
    this.query = payload?.query ?? "";
    this.variables = payload?.variables ?? {};
    this.extensions = payload?.extensions ?? {};
  }

  /** Send a result to the client. */
  publish(payload: GraphQLExecutionResult): void {
    if (!this.ended) this.session.sendNext(this.id, payload);
  }

  /** Publish every value of `source` as `data`, then complete. */
  from(
    source:
      | Iterable<Record<string, unknown>>
      | AsyncIterable<Record<string, unknown>>
      | (() => Iterable<Record<string, unknown>> | AsyncIterable<Record<string, unknown>>)
  ): void {
    const values = typeof source === "function" ? source() : source;
    void (async () => {
      try {
        for await (const data of values) {
          // Leaving the loop closes the iterator.
          if (this.ended) return;
          this.publish({ data });
        }
        this.complete();
      } catch (error) {
        this.error([{ message: error instanceof Error ? error.message : String(error) }]);
      }
    })();
  }

  /** End the subscription with errors. */
  error(errors: ReadonlyArray<{ message: string } & Record<string, unknown>>): void {
    if (this.ended) return;
    this.session.send({ id: this.id, type: "error", payload: errors });
    this.end();
  }

  /** End the subscription. */
  complete(): void {
    if (this.ended) return;
    this.session.send({ id: this.id, type: "complete" });
    this.end();
  }

  /**
   * Subscribe at the original server and forward what it sends. Listen for
   * `next`, `error` and `complete` on the result; `preventDefault()` keeps a
   * message from the client.
   */
  passthrough(): PassthroughSubscription {
    return this.session.passthrough(this.id);
  }

  /** @internal */
  finalize(cleanup: () => void): void {
    if (this.ended) cleanup();
    else this.cleanups.push(cleanup);
  }

  /** @internal */
  end(): void {
    if (this.ended) return;
    this.ended = true;
    this.session.forget(this.id);
    for (const cleanup of this.cleanups.splice(0)) cleanup();
  }
}

/** One client connection, whichever handlers its subscriptions end up with. */
class Session {
  readonly handlers: Registered[] = [];
  private readonly active = new Map<string, GraphQLSubscription>();
  private readonly passed = new Map<string, PassthroughSubscription>();
  private readonly requests = new Map<string, Message>();
  private readonly request: Request;
  private init: Message = { type: "connection_init" };
  /** The older protocol says `start`, `data` and `stop`. */
  private legacy = false;
  private upstream: "closed" | "opening" | "ready" = "closed";
  private waiting: Message[] = [];

  constructor(private readonly connection: WebSocketConnection) {
    const url = new URL(String(connection.client.url));
    url.protocol = url.protocol.replace("ws", "http");
    this.request = new Request(url, { headers: { connection: "upgrade", upgrade: "websocket" } });
    connection.client.addEventListener("message", (event: any) => {
      const message = parse(event.data);
      if (!message) return;
      event.preventDefault();
      this.receive(message);
    });
  }

  close(): void {
    for (const subscription of [...this.active.values()]) subscription.end();
  }

  send(message: Message): void {
    this.connection.client.send(JSON.stringify(message));
  }

  sendNext(id: string, payload: GraphQLExecutionResult): void {
    this.send({ id, type: this.legacy ? "data" : "next", payload });
  }

  forget(id: string): void {
    this.active.delete(id);
    this.requests.delete(id);
    if (this.passed.delete(id)) this.sendUpstream({ id, type: this.legacy ? "stop" : "complete" });
  }

  private receive(message: Message): void {
    switch (message.type) {
      case "connection_init":
        this.init = message;
        this.send({ type: "connection_ack" });
        return;
      case "ping":
        this.send({ type: "pong", payload: message.payload });
        return;
      case "start":
        this.legacy = true;
        this.subscribe(message);
        return;
      case "subscribe":
        this.subscribe(message);
        return;
      case "stop":
      case "complete":
        if (message.id !== undefined) this.active.get(message.id)?.end();
        return;
      case "connection_terminate":
        this.connection.client.close();
    }
  }

  private subscribe(message: Message): void {
    const id = message.id;
    if (id === undefined) return;
    if (this.active.has(id)) {
      this.connection.client.close(4409, `Subscriber for ${id} already exists`);
      return;
    }
    const subscription = new GraphQLSubscription(id, message.payload, this);
    this.active.set(id, subscription);
    this.requests.set(id, message);
    const operationName: string =
      message.payload?.operationName ??
      /\bsubscription\s+([_A-Za-z]\w*)/.exec(subscription.query)?.[1] ??
      "";
    const handler = this.handlers.find(
      (h) =>
        !(h.once && h.used) &&
        (typeof h.name === "string" ? h.name === operationName : h.name.test(operationName))
    );
    if (!handler) {
      subscription.passthrough();
      return;
    }
    handler.used = true;
    const failed = (error: unknown) =>
      subscription.error([{ message: error instanceof Error ? error.message : String(error) }]);
    try {
      const result = handler.resolver({
        subscription,
        operationName,
        request: this.request,
        params: handler.params,
        finalize: (cleanup) => subscription.finalize(cleanup),
      });
      if (result instanceof Promise) result.catch(failed);
    } catch (error) {
      failed(error);
    }
  }

  passthrough(id: string): PassthroughSubscription {
    const known = this.passed.get(id);
    if (known) return known;
    const passed = new PassthroughSubscription(() => {
      if (this.passed.delete(id)) this.sendUpstream({ id, type: this.legacy ? "stop" : "complete" });
    });
    this.passed.set(id, passed);
    const request = this.requests.get(id);
    if (request) this.sendUpstream(request);
    return passed;
  }

  private sendUpstream(message: Message): void {
    if (this.upstream === "ready") {
      this.connection.server.send(JSON.stringify(message));
      return;
    }
    this.waiting.push(message);
    if (this.upstream === "opening") return;
    this.upstream = "opening";
    const { server } = this.connection;
    server.connect();
    server.addEventListener("open", () => server.send(JSON.stringify(this.init)));
    server.addEventListener("message", (event: any) => {
      const message = parse(event.data);
      if (!message) return;
      event.preventDefault();
      this.receiveUpstream(message);
    });
  }

  private receiveUpstream(message: Message): void {
    if (message.type === "connection_ack") {
      this.upstream = "ready";
      const { server } = this.connection;
      for (const waiting of this.waiting.splice(0)) server.send(JSON.stringify(waiting));
      return;
    }
    if (message.type === "ping") {
      this.connection.server.send(JSON.stringify({ type: "pong" }));
      return;
    }
    const passed = message.id === undefined ? undefined : this.passed.get(message.id);
    if (!passed) return;
    const type = message.type === "data" ? "next" : message.type;
    const event = new MessageEvent(type, { data: message, cancelable: true });
    const forward = passed.dispatchEvent(event);
    if (type !== "next") this.passed.delete(message.id!);
    if (!forward) return;
    this.send(message);
    if (type !== "next") this.active.get(message.id!)?.end();
  }
}

function parse(data: unknown): Message | undefined {
  if (typeof data !== "string") return undefined;
  try {
    const message = JSON.parse(data);
    return typeof message?.type === "string" ? message : undefined;
  } catch {
    return undefined;
  }
}

/** Connections by client, which every handler of a link sees. */
const sessions = new Map<string, Session>();

/** @internal */
export function subscriptionHandler(
  url: string | RegExp,
  operation: GraphQLOperationName,
  resolver: GraphQLSubscriptionResolver,
  options: { once?: boolean } = {}
): WebSocketHandler {
  const registered = { name: operationNameOf(operation), resolver, once: options.once === true, used: false };
  // The endpoint is written as it is for queries.
  const target = typeof url === "string" ? url.replace(/^http(s?):/, "ws$1:") : url;
  const handler = new WebSocketHandler(target);
  handler.on((connection) => {
    const id = connection.client.id;
    let session = sessions.get(id);
    if (!session) {
      session = new Session(connection);
      sessions.set(id, session);
      const opened = session;
      connection.client.addEventListener("close", () => {
        sessions.delete(id);
        opened.close();
      });
    }
    session.handlers.push(
      Object.defineProperty({ ...registered, params: connection.params }, "used", {
        get: () => registered.used,
        set: (used: boolean) => {
          registered.used = used;
        },
      })
    );
  });
  return handler;
}
