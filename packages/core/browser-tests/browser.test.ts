/**
 * `ferrimock/browser` in real browsers: the built package, a service worker and
 * a site that has nothing else on it.
 *
 *   scripts/build-wasm.sh && bun run --cwd packages/core build
 *   bun test packages/core/browser-tests
 */
import { afterAll, beforeAll, beforeEach, describe, expect, test } from "bun:test";
import { createRequire } from "node:module";
import { join } from "node:path";
import type { Browser, Page } from "@playwright/test";

const core = join(import.meta.dir, "..");
const site = join(import.meta.dir, "site");
const require = createRequire(join(core, "../playwright/package.json"));
const playwright = require("@playwright/test");

/** What reached the real server. */
const reached: string[] = [];
const server = Bun.serve({
  port: 0,
  async fetch(request) {
    const { pathname } = new URL(request.url);
    if (pathname.startsWith("/api/") || pathname.startsWith("/real")) {
      reached.push(`${request.method} ${pathname} ${request.headers.get("x-ferrimock-bypass") ?? ""}`.trim());
      return Response.json({ real: true, sent: await request.text() });
    }
    const path =
      pathname === "/" ? join(site, "index.html")
      : pathname === "/ferrimockServiceWorker.js" ? join(core, "ferrimockServiceWorker.js")
      : /^\/(dist|wasm)\//.test(pathname) ? join(core, pathname)
      : join(site, pathname);
    const file = Bun.file(path);
    if (!(await file.exists())) return new Response("no such file", { status: 404 });
    const type = path.endsWith(".mjs") ? { "content-type": "text/javascript" } : undefined;
    return new Response(file, { headers: type });
  },
});
afterAll(() => server.stop(true));

const browsers = (process.env.BROWSERS ?? "chromium,firefox,webkit").split(",");

describe.each(browsers)("%s", (name) => {
  let browser: Browser;
  let page: Page;
  const errors: string[] = [];

  beforeAll(async () => {
    browser = await playwright[name].launch();
  }, 60_000);
  afterAll(() => browser?.close());
  beforeEach(async () => {
    reached.length = 0;
    errors.length = 0;
    const context = await browser.newContext();
    page = await context.newPage();
    page.on("pageerror", (error) => {
      // WebKit's own words for the `HttpResponse.error()` a test asks for.
      if (!String(error).includes("served by service worker is an error")) errors.push(String(error));
    });
    await page.goto(server.url.href);
  }, 60_000);

  test("answers from handlers, with what they are given", async () => {
    const got = await page.evaluate(async () => {
      const { setupWorker, http, HttpResponse, graphql, passthrough, bypass, fake } = await import("ferrimock");
      document.cookie = "who=ada";
      const events: string[] = [];
      const worker = setupWorker(
        http.get("/api/users/:id", ({ params, cookies, request }) =>
          HttpResponse.json({ id: params.id, who: cookies.who, q: new URL(request.url).searchParams.get("q") })),
        http.post("/api/users", async ({ request }) =>
          HttpResponse.json({ made: (await request.json()).name }, { status: 201, headers: { "x-made": "yes" } })),
        http.get("/api/skip", () => undefined),
        http.get("/api/skip", () => HttpResponse.json({ second: true })),
        http.get("/api/once", () => HttpResponse.json({ n: 1 }), { once: true }),
        http.get("/api/once", () => HttpResponse.json({ n: 2 })),
        http.get("/api/through", () => passthrough()),
        http.get("/api/wrap", async ({ request }) =>
          HttpResponse.json({ wrapped: await (await fetch(bypass(request))).json() })),
        http.get("/api/throws", () => { throw new Error("oh no"); }),
        http.get("/api/fails", () => HttpResponse.error()),
        http.get("/api/login", () => HttpResponse.json({}, { headers: { "set-cookie": "session=js" } })),
        http.get(/\/api\/pattern\/\d+$/, () => HttpResponse.text(fake.email())),
        graphql.query("Me", ({ variables }) => HttpResponse.json({ data: { me: variables.id } })),
      );
      worker.events.on("response:mocked", ({ request }) => events.push(new URL(request.url).pathname));
      await worker.start({ onUnhandledRequest: "bypass", quiet: true });
      const json = async (path: string, init?: RequestInit) => (await fetch(path, init)).json();
      const made = await fetch("/api/users", { method: "POST", body: JSON.stringify({ name: "Ada" }) });
      const thrown = await fetch("/api/throws");
      const xhr = await new Promise((resolve) => {
        const request = new XMLHttpRequest();
        request.open("GET", "/api/users/9");
        request.onload = () => resolve(JSON.parse(request.responseText).id);
        request.send();
      });
      const out = {
        user: await json("/api/users/7?q=x"),
        made: [made.status, made.headers.get("x-made"), await made.json()],
        skip: await json("/api/skip"),
        once: [await json("/api/once"), await json("/api/once")],
        through: (await json("/api/through")).real,
        wrap: await json("/api/wrap"),
        thrown: [thrown.status, (await thrown.json()).message],
        failed: await fetch("/api/fails").then(() => "no", (error) => error.name),
        cookie: (await fetch("/api/login"), document.cookie),
        pattern: (await (await fetch("/api/pattern/12")).text()).includes("@"),
        graphql: await json("/graphql", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ query: "query Me($id: ID) { me(id: $id) }", variables: { id: 3 } }),
        }),
        unhandled: (await json("/real")).real,
        xhr,
        mocked: events.includes("/api/users/7"),
      };
      worker.stop();
      return { ...out, after: (await json("/api/users/7")).real };
    });
    expect(got).toEqual({
      user: { id: "7", who: "ada", q: "x" },
      made: [201, "yes", { made: "Ada" }],
      skip: { second: true },
      once: [{ n: 1 }, { n: 2 }],
      through: true,
      wrap: { wrapped: { real: true, sent: "" } },
      thrown: [500, "oh no"],
      failed: "TypeError",
      cookie: expect.stringContaining("session=js"),
      pattern: true,
      graphql: { data: { me: 3 } },
      unhandled: true,
      xhr: "9",
      mocked: true,
      after: true,
    });
    // `bypass()` is between the page and the worker, not for the server to see.
    expect(reached).toEqual(["GET /api/through", "GET /api/wrap", "GET /real", "GET /api/users/7"]);
    expect(errors).toEqual([]);
  }, 60_000);

  test("loads mock files by URL, with the files they name", async () => {
    const got = await page.evaluate(async () => {
      const { setupWorker } = await import("ferrimock");
      const worker = setupWorker();
      await worker.start({ onUnhandledRequest: "bypass", quiet: true });
      const count = await worker.loadMockFile("/mocks/api.yaml");
      const json = async (path: string) => (await fetch(path)).json();
      const began = performance.now();
      const slow = await json("/api/slow");
      const took = performance.now() - began;
      return {
        count,
        greeting: await json("/api/greeting/a%20b"),
        file: await json("/api/file"),
        slow: slow.slow && took >= 55,
        broken: await fetch("/api/broken").then(() => "no", (error) => error.name),
        cookie: (await fetch("/api/login"), document.cookie),
        verified: worker.verify("from-file", 1),
        missing: await worker.loadMockFile("/mocks/none.yaml").then(() => "no", (error) => error.message),
      };
    });
    expect(got).toEqual({
      count: 5,
      greeting: { hello: "a b" },
      file: { from: "a file beside the mocks" },
      slow: true,
      broken: "TypeError",
      cookie: "session=yaml",
      verified: 1,
      missing: expect.stringContaining("HTTP 404"),
    });
  }, 60_000);

  test("takes files a bundler put into the page", async () => {
    const got = await page.evaluate(async () => {
      const { setupWorker } = await import("ferrimock");
      const worker = setupWorker();
      await worker.start({ onUnhandledRequest: "bypass", quiet: true });
      const count = await worker.loadMocks({
        "./mocks/a.yaml": "mocks: [{ id: a, match: GET /api/a, response: { file: ./responses/a.json } }]",
        "./mocks/responses/a.json": async () => '{ "bundled": true }',
      });
      return { count, a: await (await fetch("/api/a")).json() };
    });
    expect(got).toEqual({ count: 1, a: { bundled: true } });
  }, 60_000);

  test("serves an API description as a working backend", async () => {
    const got = await page.evaluate(async () => {
      const { setupWorker, world } = await import("ferrimock");
      const worker = setupWorker();
      await worker.start({ onUnhandledRequest: "bypass", quiet: true });
      const count = await worker.serve("/schemas/shop.openapi.yaml", "/shop");
      const json = async (path: string, init?: RequestInit) => {
        const response = await fetch(path, init);
        return { status: response.status, body: await response.json() };
      };
      const listed = await json("/shop/orders?limit=3");
      const post = (body: unknown) =>
        json("/shop/orders", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
      const made = await post({ total: 5 });
      return {
        count,
        listed: listed.body.length,
        made: made.status,
        read: (await json(`/shop/orders/${made.body.id}`)).body.total,
        inWorld: world.get("Order", made.body.id)?.total,
        refused: (await post({ total: 99 })).status,
      };
    });
    expect(got).toEqual({ count: 3, listed: 3, made: 201, read: 5, inWorld: 5, refused: 400 });
  }, 60_000);

  test("keeps records that were declared before the engine was there", async () => {
    const got = await page.evaluate(async () => {
      const { machine, serve, setupWorker, world, http, HttpResponse } = await import("ferrimock");
      const db = world.define({
        types: { Todo: { id: "string", title: "string", list: "List" }, List: { id: "string", name: "string" } },
        counts: { Todo: 5 },
      });
      machine.define("door", { open: { shut: "closed" }, closed: {} });
      const worker = setupWorker(
        http.get("/api/size", () => HttpResponse.json(db.Todo.count())),
        http.post("/api/door/:event", ({ params }) => HttpResponse.json(machine.fire("door", params.event as string))),
        ...serve(db.Todo, { at: "/todos", only: ["list", "create"], list: { answer: { data: "Todo(id)[]", total: "integer" } } })
      );
      await worker.start({ onUnhandledRequest: "bypass", quiet: true });
      await worker.addMock({ id: "todos", serve: "rest", at: "/todo-api" });
      const json = { "content-type": "application/json" };
      const send = (path: string) => {
        const body = JSON.stringify({ title: "Sleep", list: db.List.list().records[0].id });
        return fetch(path, { method: "POST", headers: json, body });
      };
      const response = await send("/todo-api/todos");
      const made = await response.json();
      await send("/todos");
      const doors = [await fetch("/api/door/shut", { method: "POST" }), await fetch("/api/door/shut", { method: "POST" })];
      return {
        status: response.status,
        title: db.Todo.get(made.id)?.title,
        size: await (await fetch("/api/size")).json(),
        total: (await (await fetch("/todos")).json()).total,
        doors: await Promise.all(doors.map(async (door) => (await door.json()).ok)),
        door: machine.state("door"),
      };
    });
    expect(got).toEqual({ status: 201, title: "Sleep", size: 7, total: 7, doors: [true, false], door: "closed" });
  }, 60_000);

  test("takes uploads that break off, and signed ones", async () => {
    const got = await page.evaluate(async () => {
      const { presign, serve, setupWorker } = await import("ferrimock");
      const worker = setupWorker(
        ...serve("uploads", { at: "/files", uploads: { signed: true } }),
        ...serve("uploads", { at: "/large", uploads: { interrupt: 4 } })
      );
      await worker.start({ onUnhandledRequest: "bypass", quiet: true });
      const at = new URL("/files/a.txt", location.href).href;
      const put = await fetch(presign(at), { method: "PUT", body: "bytes" });
      const text = await (await fetch(presign(at, { method: "GET" }))).text();
      const unsigned = await fetch(at);

      const tus = { "tus-resumable": "1.0.0" };
      const begun = await fetch("/large", { method: "POST", headers: { ...tus, "upload-length": "6" } });
      const upload = begun.headers.get("location")!;
      const send = (offset: number, body: string) =>
        fetch(upload, {
          method: "PATCH",
          headers: { ...tus, "upload-offset": String(offset), "content-type": "application/offset+octet-stream" },
          body,
        }).then((response) => response.status, () => "broken off");
      const first = await send(0, "012345");
      const offset = Number((await fetch(upload, { method: "HEAD", headers: tus })).headers.get("upload-offset"));
      return { put: put.status, text, unsigned: unsigned.status, first, offset, last: await send(offset, "45") };
    });
    expect(got).toEqual({ put: 200, text: "bytes", unsigned: 403, first: "broken off", offset: 4, last: 204 });
  }, 60_000);

  test("streams, and stops when the reader does", async () => {
    const got = await page.evaluate(async () => {
      const { setupWorker, sse, http } = await import("ferrimock");
      let cancelled = false;
      const worker = setupWorker(
        sse("/api/events", ({ client }) => {
          client.send({ data: { n: 1 } });
          setTimeout(() => client.send({ data: { n: 2 } }), 30);
        }),
        http.get("/api/endless", () => new Response(new ReadableStream({
          pull: (controller) => new Promise((resolve) => setTimeout(resolve, 5)).then(() => controller.enqueue(new Uint8Array([1]))),
          cancel() { cancelled = true; },
        }))),
      );
      await worker.start({ onUnhandledRequest: "bypass", quiet: true });
      const events = await new Promise<unknown[]>((resolve) => {
        const got: unknown[] = [];
        const source = new EventSource("/api/events");
        source.onmessage = (event) => {
          got.push(JSON.parse(event.data));
          if (got.length === 2) { source.close(); resolve(got); }
        };
      });
      const reader = (await fetch("/api/endless")).body!.getReader();
      const first = (await reader.read()).value?.length;
      await reader.cancel();
      for (let i = 0; i < 100 && !cancelled; i++) await new Promise((resolve) => setTimeout(resolve, 10));
      return { events, first: (first ?? 0) > 0, cancelled };
    });
    expect(got).toEqual({ events: [{ n: 1 }, { n: 2 }], first: true, cancelled: true });
  }, 60_000);

  test("answers WebSockets, and GraphQL subscriptions over them", async () => {
    const got = await page.evaluate(async () => {
      const { setupWorker, ws, graphql } = await import("ferrimock");
      const chat = ws.link("wss://chat.example.com/room");
      const worker = setupWorker(
        chat.addEventListener("connection", ({ client }) => {
          client.addEventListener("message", (event) => client.send(`you said ${event.data}`));
        }),
        graphql.link("https://api.example.com/graphql").subscription("Ticks", ({ subscription }) => {
          subscription.publish({ data: { tick: 1 } });
        }),
      );
      await worker.start({ onUnhandledRequest: "bypass", quiet: true });
      const talk = (url: string, messages: string[], count: number) =>
        new Promise<string[]>((resolve) => {
          const socket = new WebSocket(url);
          const got: string[] = [];
          socket.onopen = () => messages.forEach((message) => socket.send(message));
          socket.onmessage = (event) => { got.push(event.data); if (got.length === count) resolve(got); };
        });
      return {
        chat: await talk("wss://chat.example.com/room", ["hi"], 1),
        ticks: (await talk("wss://api.example.com/graphql", [
          JSON.stringify({ type: "connection_init" }),
          JSON.stringify({ id: "1", type: "subscribe", payload: { query: "subscription Ticks { tick }" } }),
        ], 2)).map((message) => JSON.parse(message).type),
      };
    });
    expect(got).toEqual({ chat: ["you said hi"], ticks: ["connection_ack", "next"] });
  }, 60_000);

  test("leaves every request to the network from the moment it stops", async () => {
    const got = await page.evaluate(async () => {
      const { setupWorker, http, HttpResponse } = await import("ferrimock");
      const worker = setupWorker(http.get("/api/x", () => HttpResponse.json({ mocked: true })));
      const answers = [];
      for (let i = 0; i < 25; i++) {
        await worker.start({ quiet: true });
        const mocked = await (await fetch("/api/x")).json();
        worker.stop();
        const after = await Promise.all([0, 1, 2].map(async () => (await fetch("/api/x")).json()));
        answers.push(mocked.mocked && after.every((answer) => answer.real));
      }
      return answers;
    });
    expect(got).toEqual(Array(25).fill(true));
  }, 60_000);

  test("answers for its own tab only", async () => {
    const other = await page.context().newPage();
    await other.goto(server.url.href);
    const mock = async () => {
      const { setupWorker, http, HttpResponse } = await import("ferrimock");
      await setupWorker(http.get("/api/x", () => HttpResponse.json({ mocked: true }))).start({ quiet: true });
    };
    const ask = async () => (await fetch("/api/x")).json();
    await page.evaluate(mock);
    expect(await page.evaluate(ask)).toEqual({ mocked: true });
    expect((await other.evaluate(ask)).real).toBe(true);
    await other.evaluate(mock);
    expect(await other.evaluate(ask)).toEqual({ mocked: true });
  }, 60_000);

  test("refuses what is not handled, and takes handlers while running", async () => {
    const got = await page.evaluate(async () => {
      const { setupWorker, http, HttpResponse } = await import("ferrimock");
      const worker = setupWorker(http.get("/api/x", () => HttpResponse.json({ mocked: true })));
      await worker.start({ onUnhandledRequest: "error", quiet: true });
      const unhandled = await fetch("/real").then(() => "no", (error) => error.name);
      worker.use(http.get("/api/x", () => HttpResponse.json({ mocked: "later" })));
      const later = await (await fetch("/api/x")).json();
      worker.resetHandlers();
      return { unhandled, later, reset: await (await fetch("/api/x")).json(), names: worker.listHandlers().map((h) => h.info.header) };
    });
    expect(got).toEqual({ unhandled: "TypeError", later: { mocked: "later" }, reset: { mocked: true }, names: ["GET /api/x"] });
  }, 60_000);
});
