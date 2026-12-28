/**
 * The published types and the TypeScript in the documentation, checked by the
 * compiler. Nothing else in the repository runs it, and a mistake in either is
 * the first thing a TypeScript user meets.
 */
import { afterAll, expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { copyFile, mkdtemp, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";

const root = fileURLToPath(new URL("../../../", import.meta.url));
const directory = await mkdtemp(join(root, "packages/core/.types-"));
afterAll(() => rm(directory, { recursive: true, force: true }));

/** What a snippet may use without importing it, because the page said where it comes from. */
const PRELUDE = `
import type { SetupServerApi } from "ferrimock/node";
import type * as api from "ferrimock";
declare global {
  const server: SetupServerApi;
  const setupServer: typeof import("ferrimock/node").setupServer;
  const http: typeof api.http;
  const HttpResponse: typeof api.HttpResponse;
  const fake: typeof api.fake;
  const world: typeof api.world;
  const expect: (value: unknown) => any;
}
`;

function pages(folder: string): string[] {
  return readdirSync(folder, { withFileTypes: true }).flatMap((entry) => {
    const path = join(folder, entry.name);
    if (entry.isDirectory()) return pages(path);
    return path.endsWith(".md") && entry.name !== "changelog.md" ? [path] : [];
  });
}

function check(files: string[]): string[] {
  const playwright = createRequire(join(root, "packages/playwright/package.json"));
  const program = ts.createProgram(files, {
    target: ts.ScriptTarget.ESNext,
    module: ts.ModuleKind.ESNext,
    moduleResolution: ts.ModuleResolutionKind.Bundler,
    lib: ["lib.esnext.d.ts", "lib.dom.d.ts", "lib.dom.iterable.d.ts"],
    types: [],
    strict: true,
    noEmit: true,
    skipLibCheck: true,
    resolveJsonModule: true,
    paths: {
      ferrimock: [join(root, "packages/core/src/index.ts")],
      "ferrimock/node": [join(root, "packages/core/src/node.ts")],
      "ferrimock/browser": [join(root, "packages/core/src/web/index.ts")],
      zod: [join(root, "packages/core/node_modules/zod")],
      "ferrimock/*": [join(root, "packages/core/src/entries/*")],
      "@ferrimock/playwright": [join(root, "packages/playwright/src/index.ts")],
      "@ferrimock/node": [join(root, "crates/ferrimock-napi/index.d.ts")],
      "@playwright/test": [dirname(playwright.resolve("@playwright/test"))],
      // The fixtures file the Playwright page builds first.
      "./fixtures": [join(directory, "fixtures.ts")],

    },
  });
  return ts.getPreEmitDiagnostics(program).flatMap((found) => {
    const at = found.file && found.start !== undefined ? resolve(found.file.fileName) : "";
    // Node's own types are not installed; the sources that need them are not the subject.
    if (at.startsWith(root) && !at.startsWith(directory) && !at.endsWith(".d.ts")) return [];
    const line = found.file?.getLineAndCharacterOfPosition(found.start ?? 0).line ?? 0;
    const text = ts.flattenDiagnosticMessageText(found.messageText, " ");
    return [`${relative(directory, at)}:${line + 1} ${text}`];
  });
}

test("every TypeScript sample in the documentation compiles", async () => {
  const files = [join(directory, "prelude.d.ts")];
  await writeFile(files[0]!, PRELUDE);
  // What `ferrimock learn` writes compiles, and the samples about it use that.
  const learned = join(root, "crates/ferrimock/tests/fixtures/learned");
  for (const name of readdirSync(learned)) {
    const path = join(directory, name === "handlers.ts" ? "learned.ts" : name);
    await copyFile(join(learned, name), path);
    if (path.endsWith(".ts")) files.push(path);
  }
  for (const page of [join(root, "README.md"), ...pages(join(root, "site/docs")), ...pages(join(root, "skills"))]) {
    const text = readFileSync(page, "utf8");
    for (const sample of text.matchAll(/^```(?:ts|typescript)\b[^\n]*\n(.*?)^```/gms)) {
      const code = sample[1]!;
      const line = text.slice(0, sample.index).split("\n").length;
      const name = code.startsWith("// tests/fixtures.ts")
        ? "fixtures.ts"
        : `${relative(root, page).replace(/[\\/.]/g, "_")}_${line}.ts`;
      const path = join(directory, name);
      // Top-level \`await\` and separate scopes need a module.
      await writeFile(path, `${code}\nexport {};\n`);
      files.push(path);
    }
  }
  expect(files.length).toBeGreaterThan(25);
  expect(check(files)).toEqual([]);
}, 60_000);

test("handlers written for MSW compile", async () => {
  const path = join(directory, "handlers.ts");
  await writeFile(
    path,
    `import { http, graphql, HttpResponse, passthrough, world } from "ferrimock";
http.get("/users/:id", ({ params, cookies, request }) =>
  HttpResponse.json({ id: params.id, cookies, url: request.url }));
http.post<{ team: string }, { name: string }>("/teams/:team", async ({ params, request }) => {
  const { name } = await request.json();
  return HttpResponse.json({ team: params.team.toUpperCase(), name: name.trim() }, { status: 201 });
});
http.delete(/\\/users\\/\\d+$/, () => new Response(null, { status: 204 }), { once: true });
http.all("*", () => passthrough());
http.get("/later", function* () {
  yield HttpResponse.json({ state: "pending" });
  return HttpResponse.json({ state: "done" });
});
http.get("/nothing", () => {});
graphql.query("GetUser", ({ variables }) => HttpResponse.json({ data: { id: variables.id } }));
graphql.link("https://api.example.com/graphql").mutation(/^Delete/, async () => undefined);
world.delete("User", "u1");
// @ts-expect-error a path has to be a string or a regular expression
http.get(42, () => HttpResponse.json({}));
// @ts-expect-error a resolver cannot return a number
http.get("/number", () => 42);
`
  );
  expect(check([path])).toEqual([]);
}, 60_000);
