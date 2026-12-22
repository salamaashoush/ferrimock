/** What MSW 3 added or renamed, used the way its documentation shows it. */
import { afterEach, describe, expect, it } from "bun:test";
import { graphql, HttpNetworkFrame, type UnhandledFrameStrategy } from "../src/index.js";
import { setupServer, type SetupServerApi } from "../src/node.js";

let server: SetupServerApi | undefined;
afterEach(() => {
  server?.close();
  server = undefined;
});

const api = graphql.link("https://api.example.com/graphql");

/** A client of either protocol, with the messages it got. */
async function connect(url = "wss://api.example.com/graphql") {
  const socket = new WebSocket(url, "graphql-transport-ws");
  const got: any[] = [];
  const waiting: Array<() => void> = [];
  socket.addEventListener("message", (event) => {
    got.push(JSON.parse(String(event.data)));
    for (const wake of waiting.splice(0)) wake();
  });
  await new Promise((resolve) => socket.addEventListener("open", resolve));
  const send = (message: unknown) => socket.send(JSON.stringify(message));
  const until = async (count: number) => {
    while (got.length < count) await new Promise<void>((resolve) => waiting.push(resolve));
    return got;
  };
  send({ type: "connection_init" });
  await until(1);
  return { socket, send, until, got };
}

const subscribe = (id: string, name: string, variables = {}) => ({
  id,
  type: "subscribe",
  payload: { query: `subscription ${name}($a: ID) { x(a: $a) }`, variables },
});

function start(...handlers: Parameters<typeof setupServer>) {
  server = setupServer(...handlers);
  server.listen({ onUnhandledFrame: "bypass" });
  return server;
}

describe("graphql subscriptions", () => {
  it("publishes, completes and cleans up", async () => {
    let cleaned = 0;
    start(
      api.subscription("OnComment", ({ subscription, operationName, finalize }) => {
        finalize(() => cleaned++);
        subscription.publish({ data: { on: operationName, a: subscription.variables.a } });
        subscription.complete();
        subscription.publish({ data: { late: true } });
      })
    );
    const client = await connect();
    client.send(subscribe("1", "OnComment", { a: 7 }));
    expect(await client.until(3)).toEqual([
      { type: "connection_ack" },
      { id: "1", type: "next", payload: { data: { on: "OnComment", a: 7 } } },
      { id: "1", type: "complete" },
    ]);
    expect(cleaned).toBe(1);
  });

  it("finds a handler for each subscription of a connection, once", async () => {
    start(
      api.subscription("A", ({ subscription }) => subscription.publish({ data: { from: "once" } }), { once: true }),
      api.subscription(/^A|B$/, ({ subscription }) => subscription.error([{ message: "no" }])),
    );
    const client = await connect();
    client.send(subscribe("1", "A"));
    client.send(subscribe("2", "A"));
    client.send(subscribe("3", "B"));
    const got = await client.until(4);
    expect(got.filter((m) => m.type === "connection_ack")).toHaveLength(1);
    expect(got.slice(1).map((m) => [m.id, m.type])).toEqual([
      ["1", "next"],
      ["2", "error"],
      ["3", "error"],
    ]);
  });

  it("takes a generated document and stops a source the client left", async () => {
    let closed = false;
    const document = {
      kind: "Document",
      definitions: [{ kind: "OperationDefinition", name: { kind: "Name", value: "Ticks" } }],
    };
    start(
      api.subscription(document, ({ subscription }) => {
        subscription.from(async function* () {
          try {
            for (let tick = 0; ; tick++) {
              yield { tick };
              await new Promise((resolve) => setTimeout(resolve, 5));
            }
          } finally {
            closed = true;
          }
        });
      })
    );
    const client = await connect();
    client.send(subscribe("1", "Ticks"));
    expect((await client.until(3))[2].payload.data).toEqual({ tick: 1 });
    client.send({ id: "1", type: "complete" });
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(closed).toBe(true);
    const count = client.got.length;
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(client.got).toHaveLength(count);
  });

  it("speaks the older protocol", async () => {
    start(api.subscription("A", ({ subscription }) => subscription.publish({ data: { ok: 1 } })));
    const client = await connect();
    client.send({ ...subscribe("1", "A"), type: "start" });
    expect((await client.until(2))[1]).toEqual({ id: "1", type: "data", payload: { data: { ok: 1 } } });
  });

  it("goes to the original server where nothing handles it", async () => {
    const seen: string[] = [];
    const upstream = Bun.serve({
      port: 0,
      fetch: (request, self) =>
        self.upgrade(request, { headers: { "sec-websocket-protocol": "graphql-transport-ws" } })
          ? undefined
          : new Response("no", { status: 400 }),
      websocket: {
        message(socket, raw) {
          const message = JSON.parse(String(raw));
          seen.push(message.type);
          if (message.type === "connection_init") socket.send(JSON.stringify({ type: "connection_ack" }));
          if (message.type === "subscribe") {
            socket.send(JSON.stringify({ id: message.id, type: "next", payload: { data: { real: 1 } } }));
            socket.send(JSON.stringify({ id: message.id, type: "complete" }));
          }
        },
      },
    });
    const here = `localhost:${upstream.port}/graphql`;
    start(
      graphql.link(`http://${here}`).subscription("Changed", ({ subscription }) => {
        subscription.passthrough().addEventListener("next", (event) => {
          event.preventDefault();
          subscription.publish({ data: { was: (event as MessageEvent).data.payload.data.real } });
        });
      })
    );
    const client = await connect(`ws://${here}`);
    client.send(subscribe("1", "Real"));
    const real = await client.until(3);
    expect(real.slice(1).map((m) => m.type)).toEqual(["next", "complete"]);
    client.send(subscribe("2", "Changed"));
    const changed = await client.until(5);
    expect(changed[3]).toEqual({ id: "2", type: "next", payload: { data: { was: 1 } } });
    expect(seen.filter((type) => type === "connection_init")).toHaveLength(1);
    await upstream.stop(true);
  });
});

describe("onUnhandledFrame", () => {
  it("is given what was not handled, and the defaults", async () => {
    const frames: string[] = [];
    const strategy: UnhandledFrameStrategy = ({ frame, defaults }) => {
      frames.push(frame instanceof HttpNetworkFrame ? frame.data.request.url : frame.protocol);
      defaults.error();
    };
    server = setupServer();
    const urls: string[] = [];
    server.events.on("websocket:connection", ({ url }) => urls.push(url.href));
    server.listen({ onUnhandledFrame: strategy });
    await expect(fetch("http://localhost:1/x")).rejects.toThrow("Unhandled GET");
    const socket = new WebSocket("ws://localhost:1/s");
    await new Promise((resolve) => socket.addEventListener("error", resolve));
    expect(frames).toEqual(["http://localhost:1/x", "ws"]);
    expect(urls).toEqual(["ws://localhost:1/s"]);
  });
});

it("keeps things where MSW 3 does", async () => {
  const [http, gql, ws, sse, delay, bypass, passthrough] = await Promise.all([
    import("../src/entries/http.js"),
    import("../src/entries/graphql.js"),
    import("../src/entries/ws.js"),
    import("../src/entries/sse.js"),
    import("../src/entries/utils/delay.js"),
    import("../src/entries/utils/bypass.js"),
    import("../src/entries/utils/passthrough.js"),
  ]);
  for (const value of [http.http, http.HttpResponse, gql.graphql, ws.ws, sse.sse, delay.delay, bypass.bypass, passthrough.passthrough]) {
    expect(value).toBeDefined();
  }
});
