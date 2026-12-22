import { afterEach, describe, expect, it } from "bun:test";
import { FerrimockInterceptor, ws } from "ferrimock";
import { routeWebSocketPage } from "../src/index.js";

/** Playwright's side of one socket: what the page would see and send. */
class FakeRoute {
  sent: unknown[] = [];
  connected = false;
  private onMessageHandler: ((message: unknown) => void) | undefined;

  constructor(private readonly address: string) {}
  url() {
    return this.address;
  }
  send(data: unknown) {
    this.sent.push(data);
  }
  close() {}
  onMessage(handler: (message: unknown) => void) {
    this.onMessageHandler = handler;
  }
  onClose() {}
  connectToServer() {
    this.connected = true;
    return new FakeRoute(this.address);
  }
  fromPage(message: unknown) {
    this.onMessageHandler?.(message);
  }
}

async function open(interceptor: FerrimockInterceptor, url: string): Promise<FakeRoute> {
  let connect: ((route: FakeRoute) => void) | undefined;
  await routeWebSocketPage(
    { routeWebSocket: async (_: string, handler: (route: FakeRoute) => void) => (connect = handler) },
    interceptor
  );
  const route = new FakeRoute(url);
  connect?.(route);
  return route;
}

describe("WebSockets in Playwright", () => {
  let interceptor: FerrimockInterceptor;
  afterEach(() => interceptor.dispose());

  it("answers from a matching ws.link handler", async () => {
    interceptor = new FerrimockInterceptor();
    interceptor.use(
      ws.link("wss://chat.example.com/rooms/:room").addEventListener("connection", (c) => {
        c.client.send(`welcome to ${c.params.room}`);
        c.client.addEventListener("message", (event) => c.client.send(`echo ${event.data}`));
      })
    );
    const route = await open(interceptor, "wss://chat.example.com/rooms/lobby");
    route.fromPage("hi");
    expect(route.sent).toEqual(["welcome to lobby", "echo hi"]);
    expect(route.connected).toBe(false);
  });

  it("leaves every other socket to its real server", async () => {
    interceptor = new FerrimockInterceptor();
    const route = await open(interceptor, "ws://localhost:5173/hmr");
    expect(route.connected).toBe(true);
  });
});
