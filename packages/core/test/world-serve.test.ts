import { afterAll, afterEach, beforeAll, describe, expect, test } from "bun:test";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { FerrimockInterceptor, http, HttpResponse, loadMocksDir, serve, setupServer, world } from "../src/index.js";

const { Client, Bill } = world.define({
  types: {
    Client: { id: "integer", name: "string" },
    Bill: { id: "integer", status: ["due", "paid"], sum: "number", client: "Client(id, name)" },
  },
  records: {
    Client: [{ id: 7, name: "Ada" }],
    Bill: [
      { id: 1, status: "due", sum: 5, client: 7 },
      { id: 2, status: "paid", sum: 6, client: 7 },
    ],
  },
  states: { "Bill.status": { due: { pay: "paid" }, paid: {} } },
});

const server = setupServer(
  ...serve(Bill, {
    at: "https://api.example.com/bills",
    only: ["list", "get", "create", "update"],
    list: { answer: { data: "Bill(id, status)[]", total: "integer" } },
    errors: { 404: { error: "not_found" } },
  }),
  http.post("https://api.example.com/bills/:id/pay", ({ params }) => {
    const bill = Bill.get(params.id as string);
    if (!bill) return HttpResponse.json({ error: "not_found" }, { status: 404 });
    if (bill.status !== "due") return HttpResponse.json({ error: "paid" }, { status: 409 });
    return HttpResponse.json(Bill.update(bill.id, { status: "paid" }));
  })
);

const ask = async (method: string, path: string, body?: object) => {
  const response = await fetch(`https://api.example.com${path}`, {
    method,
    ...(body && { body: JSON.stringify(body), headers: { "content-type": "application/json" } }),
  });
  const text = await response.text();
  return [response.status, text ? JSON.parse(text) : undefined];
};

describe("defined types that are served", () => {
  beforeAll(() => server.listen({ onUnhandledRequest: "error" }));
  afterEach(() => world.reset());
  afterAll(() => server.close());

  test("a type is served with what is around it", async () => {
    expect(await ask("GET", "/bills")).toEqual([
      200,
      { data: [{ id: 1, status: "due" }, { id: 2, status: "paid" }], total: 2 },
    ]);
    expect(await ask("GET", "/bills/1")).toEqual([
      200,
      { id: 1, status: "due", sum: 5, client: { id: 7, name: "Ada" } },
    ]);
    expect(await ask("GET", "/bills/9")).toEqual([404, { error: "not_found" }]);
    const [status, made] = await ask("POST", "/bills", { sum: 9, status: "due", client: 7 });
    expect(status).toBe(201);
    expect((await ask("GET", `/bills/${made.id}`))[1]).toEqual(made);
  });

  test("a step of its own changes the same record, and a state leads where it may", async () => {
    expect(await ask("POST", "/bills/1/pay")).toEqual([
      200,
      { id: 1, status: "paid", sum: 5, client: { id: 7, name: "Ada" } },
    ]);
    expect((await ask("POST", "/bills/1/pay"))[0]).toBe(409);
    expect((await ask("GET", "/bills?status=due"))[1].total).toBe(0);
    expect((await ask("PATCH", "/bills/2", { status: "due" }))[0]).toBe(409);
  });

  test("a link is the record it refers to, and Client is one place for its name", () => {
    expect(Bill.get(1)!.client).toEqual({ id: 7, name: "Ada" });
    Client.update(7, { name: "Ida" });
    expect(Bill.list().records.map((bill) => bill.client.name)).toEqual(["Ida", "Ida"]);
  });

  test("a mistake says what is wrong", () => {
    // @ts-expect-error Where it is has to be said.
    expect(() => serve(Bill, {})).toThrow("add `at:");
    // @ts-expect-error There is no such option.
    expect(() => serve(Bill, { at: "/x", lst: {} })).toThrow("no option `lst`");
    expect(() => serve("Nothing", { at: "/x" })).toThrow("`Nothing` is none of");
    expect(() => serve(Bill, { at: "/x", get: { answer: "Bill(colour)" } })).toThrow("no field `colour`");
  });
});

test("a folder has records and handlers", async () => {
  const folder = mkdtempSync(join(tmpdir(), "learned-"));
  writeFileSync(join(folder, "seed.json"), JSON.stringify({ Track: [{ id: 1, title: "Blue" }] }));
  const from = JSON.stringify(join(import.meta.dir, "../src/index.ts"));
  writeFileSync(
    join(folder, "records.ts"),
    `import { world } from ${from};
import seed from "./seed.json" with { type: "json" };
export const { Track } = world.define({ types: { Track: { id: "integer", title: "string" } }, records: seed });`
  );
  writeFileSync(
    join(folder, "handlers.ts"),
    `import { serve } from ${from};
import { Track } from "./records.js";
export const handlers = [
  ...serve(Track, { at: "/tracks" }),
];`
  );
  const interceptor = new FerrimockInterceptor();
  const loaded = await loadMocksDir(interceptor, folder);
  expect(loaded.handlerCount).toBe(6);
  interceptor.apply();
  try {
    expect(await (await fetch("http://localhost/tracks/1")).json()).toEqual({ id: 1, title: "Blue" });
  } finally {
    interceptor.dispose();
  }
});
