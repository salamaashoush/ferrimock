/**
 * `setupWorker` of ferrimock and MSW in real browsers, each in a browser context
 * of its own, taking turns at going first. Medians over the rounds.
 *
 *   scripts/build-wasm.sh && bun run --cwd packages/core build
 *   bun packages/core/bench/browser.ts [chromium firefox webkit]
 */
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";

const core = join(import.meta.dir, "..");
const require = createRequire(join(core, "package.json"));
const playwright = createRequire(join(core, "../playwright/package.json"))("@playwright/test");
const msw = dirname(require.resolve("msw/package.json"));
const ROUNDS = Number(process.env.ROUNDS ?? 4);

const bundle = await Bun.build({
  entrypoints: ["msw-entry"],
  target: "browser",
  minify: true,
  plugins: [
    {
      name: "entry",
      setup(build) {
        build.onResolve({ filter: /^msw-entry$/ }, () => ({ path: "msw-entry", namespace: "entry" }));
        build.onResolve({ filter: /^msw(\/browser)?$/ }, ({ path }) => ({
          path: join(msw, path === "msw" ? "lib/core/index.mjs" : "lib/browser/index.mjs"),
        }));
        build.onLoad({ filter: /.*/, namespace: "entry" }, () => ({
          contents: 'export { http, HttpResponse } from "msw"; export { setupWorker } from "msw/browser";',
          loader: "js",
        }));
      },
    },
  ],
});
const script = { headers: { "content-type": "text/javascript" } };
const server = Bun.serve({
  port: 0,
  async fetch(request) {
    const { pathname } = new URL(request.url);
    if (pathname === "/real") return Response.json({ real: true });
    if (pathname === "/msw.js") return new Response(bundle.outputs[0], script);
    if (pathname === "/mockServiceWorker.js") {
      return new Response(readFileSync(join(msw, "lib/mockServiceWorker.js")), script);
    }
    if (pathname === "/") return new Response(Bun.file(join(core, "browser-tests/site/index.html")));
    const file = Bun.file(join(core, pathname));
    if (!(await file.exists())) return new Response(null, { status: 404 });
    return new Response(file, pathname.endsWith(".wasm") ? undefined : script);
  },
});

async function measure(library: string): Promise<Record<string, number>> {
  const began = performance.now();
  const { http, HttpResponse, setupWorker } = await import(library);
  const others = Array.from({ length: 50 }, (_, i) =>
    http.get(`/other${i}/:id`, () => HttpResponse.json({ i }))
  );
  const worker = setupWorker(
    ...others,
    http.get("/static", () => HttpResponse.json({ ok: true })),
    http.get("/users/:id", ({ params }: any) => HttpResponse.json({ id: params.id })),
    http.post("/users", async ({ request }: any) => HttpResponse.json(await request.json()))
  );
  await worker.start({ quiet: true, onUnhandledRequest: "bypass" });
  const start = (performance.now() - began) * 1000;

  const time = async (run: () => Promise<unknown>, times = 200) => {
    for (let i = 0; i < times / 2; i++) await run();
    const from = performance.now();
    for (let i = 0; i < times; i++) await run();
    return ((performance.now() - from) / times) * 1000;
  };
  const get = async (path: string, init?: RequestInit) => (await fetch(path, init)).json();
  const body = JSON.stringify(Array.from({ length: 200 }, (_, i) => ({ i, name: "x".repeat(20) })));
  return {
    "start()": start,
    "static JSON": await time(() => get("/static")),
    "path parameter": await time(() => get("/users/7")),
    "8 kB echoed": await time(() => get("/users", { method: "POST", body })),
    "not mocked": await time(() => get("/real")),
    "20 at once": await time(() => Promise.all(Array.from({ length: 20 }, () => get("/users/7"))), 20),
  };
}

const median = (values: number[]) => values.sort((a, b) => a - b)[values.length >> 1]!;
const names = process.argv.slice(2);
for (const name of names.length > 0 ? names : ["chromium", "firefox", "webkit"]) {
  const browser = await playwright[name].launch();
  const runs: Record<string, Array<Record<string, number>>> = { "/msw.js": [], ferrimock: [] };
  for (let round = 0; round < ROUNDS; round++) {
    const order = Object.keys(runs);
    for (const library of round % 2 ? order.reverse() : order) {
      const context = await browser.newContext();
      const page = await context.newPage();
      await page.goto(server.url.href);
      runs[library]!.push(await page.evaluate(measure, library));
      await context.close();
    }
  }
  await browser.close();
  console.log(`\n${name}, milliseconds`.padEnd(28), "MSW".padStart(8), "ferrimock".padStart(10));
  for (const scenario of Object.keys(runs.ferrimock![0]!)) {
    const [theirs, ours] = ["/msw.js", "ferrimock"].map((l) => median(runs[l]!.map((r) => r[scenario]!)) / 1000);
    console.log(
      scenario.padEnd(27), theirs!.toFixed(2).padStart(8), ours!.toFixed(2).padStart(10), `${(theirs! / ours!).toFixed(1)}x`.padStart(6)
    );
  }
}
server.stop(true);
