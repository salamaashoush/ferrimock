# Mocking in the Browser

`setupWorker` answers the requests of a page inside the page: for local development without a backend, demos, Storybook, and component tests in a real browser. It has the API of MSW, and everything Ferrimock has besides handlers: YAML mocks, OpenAPI and GraphQL backends, seeded records and fake data.

For end-to-end tests with Playwright, [`@ferrimock/playwright`](/sdk/playwright) needs no worker at all.

## Set it up

Copy the worker script into the folder your site is served from, `public` in most projects. Do it again after you update Ferrimock:

```bash
ferrimock init public
```

Without the command, copy `node_modules/ferrimock/ferrimockServiceWorker.js` there.

Describe the mocks, and start them before your app:

```ts
import { http, HttpResponse, setupWorker } from "ferrimock/browser";

const worker = setupWorker(
  http.get("/api/user", () => HttpResponse.json({ name: "John" }))
);

await worker.start();
```

Load that module only in development, for example with `if (import.meta.env.DEV) await import("./mocks")`, so that the engine is not part of what you ship.

`worker.start()` resolves once requests are intercepted. It takes the options of MSW, and two of its own:

| Option | Meaning |
|---|---|
| `onUnhandledRequest`, `onUnhandledFrame` | What to do about a request nothing answers. Default: `"warn"` |
| `serviceWorker.url` | Where the script is. Default: `/ferrimockServiceWorker.js` |
| `serviceWorker.options` | Passed to `navigator.serviceWorker.register()`, such as `scope` |
| `quiet` | No message in the console |
| `wasm` | Where the engine is, for a bundler that does not find `ferrimock_wasm_bg.wasm` by itself |

`worker.use()`, `resetHandlers()`, `restoreHandlers()`, `listHandlers()`, `events` and `stop()` work as they do on `setupServer`. `verify()`, `matchCount()`, `coverage()` and `unmatched()` are there too.

## Mock files and what they name

There is no disk in a browser, so files are fetched. `loadMockFile` takes a URL, and the files a mock names are looked up relative to it, just as they are relative to the mock file elsewhere:

```ts
import { setupWorker } from "ferrimock/browser";

const worker = setupWorker();
await worker.start();
await worker.loadMockFile("/mocks/api.yaml"); // `file: ./user.json` is /mocks/user.json
```

A URL cannot be listed, so there is no `loadMocks("./mocks")`. Let your bundler collect the files instead. This also puts them into the page, so that nothing has to be served:

```ts
import { setupWorker } from "ferrimock/browser";

declare const files: Record<string, () => Promise<unknown>>;
// With Vite: const files = import.meta.glob("./mocks/**/*", { query: "?raw", import: "default" });

const worker = setupWorker();
await worker.start();
await worker.loadMocks(files);
```

Every `.yaml` and `.json` is a mock file, except for those in folders named `responses`, `schemas`, `templates` or `files`, and those that end in `.openapi.*`, `.mcp.*` or `.schema.json`. All of them can be named by mock files.

## A whole backend

```ts
import { setupWorker, world } from "ferrimock/browser";

const worker = setupWorker();
await worker.start();

// From an API description:
await worker.serve("/schemas/shop.openapi.yaml", "/api");

// Or from types of your own:
world.define({ Todo: { id: "string", title: "string", done: "boolean" } });
await worker.addMock({
  id: "todos",
  match: { url: "/todo-api" },
  serve: { protocol: "rest", schema: "types.openapi.json" },
});
```

What the page creates with `POST` it finds again with `GET`, until it is reloaded. See [Records](/concepts/records).

## How it works

A service worker passes each request to the page that made it. There, the engine, which is the Rust one compiled to WebAssembly, finds the mock, and your handler runs beside your app, where a debugger can stop in it. Streams, `EventSource`, `WebSocket` and GraphQL subscriptions work.

- A mocked request takes a half to a third of the time it takes with MSW 2, and about a fifth when many are sent at once. Starting takes longer, by 20 to 60 ms in our measurements, because the engine has to be loaded. [How we measure](/comparison/benchmarks#browsers-setupworker-against-msw-2).
- The engine is about 2.3 MB with gzip, or 1.7 MB with Brotli. It is fetched when `start()` is called.
- Service workers need HTTPS or `localhost`.
- A page can only see cookies that are not `HttpOnly`, and so can its handlers.
- `mcp` and `ai` handlers in JavaScript, recording, HAR files and `check` are not in the browser. `ai:` and `mcp:` mocks in YAML are.
- Jest with `jsdom` picks the browser build of packages. Use `testEnvironmentOptions: { customExportConditions: [""] }`, and `setupServer`.
