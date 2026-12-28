import { afterAll, afterEach, beforeAll, expect, test } from "bun:test";
import { http, HttpResponse, machine, setupServer } from "../src/index.js";

machine.define("parcel", { packed: { send: "sent" }, sent: { arrive: "home", lose: "lost" }, home: {}, lost: {} });
machine.define("gate", {
  states: [{ name: "shut", on: { open: { target: "open", guard: "allowed" } } }, { name: "open" }],
  on: { slam: "shut" },
});

const server = setupServer(
  http.post("http://localhost/parcels/:id/:event", ({ params }) => {
    const moved = machine.fire("parcel", params.event as string, params.id as string);
    return HttpResponse.json(moved, { status: moved.ok ? 200 : 409 });
  })
);

beforeAll(() => server.listen({ onUnhandledRequest: "error" }));
afterEach(() => machine.reset());
afterAll(() => server.close());

test("handlers move it, and each key is one of its own", async () => {
  const send = (id: number, event: string) =>
    fetch(`http://localhost/parcels/${id}/${event}`, { method: "POST" });
  expect(await (await send(1, "send")).json()).toEqual({ ok: true, status: "moved", from: "packed", to: "sent" });
  const refused = await send(2, "arrive");
  expect(refused.status).toBe(409);
  expect(await refused.json()).toEqual({ ok: false, status: "no_edge", from: "packed", allowed: ["send"] });
  expect([machine.state("parcel", 1), machine.state("parcel", 2)]).toEqual(["sent", "packed"]);
  expect(machine.can("parcel", "lose", 1)).toBe(true);
  expect(machine.coverage().unreachedStates).toContain("parcel.home");
});

test("mock files and handlers share it", async () => {
  await server.addMock({
    id: "parcel",
    match: "GET http://localhost/parcels/:id",
    machine: { name: "parcel", key: "{{ captures.id }}" },
    responses: { packed: { json: { at: "us" } }, sent: { json: { at: "sea" } }, home: { text: "" }, lost: { text: "" } },
  });
  const where = async () => (await (await fetch("http://localhost/parcels/9")).json()).at;
  expect(await where()).toBe("us");
  machine.fire("parcel", "send", 9);
  expect(await where()).toBe("sea");
});

test("a guard is a function or an expression", () => {
  expect(machine.fire("gate", "open")).toMatchObject({ ok: false, status: "refused", guard: "allowed" });
  machine.guard("gate", "allowed", (key) => key === "vip");
  expect(machine.fire("gate", "open").ok).toBe(false);
  expect(machine.can("gate", "open", "vip")).toBe(true);
  expect(machine.fire("gate", "open", "vip").ok).toBe(true);
  machine.guard("gate", "allowed", () => {
    throw new Error("no");
  });
  expect(machine.fire("gate", "open", "other").ok).toBe(false);
  machine.guard("gate", "allowed", "1 == 1");
  expect(machine.fire("gate", "open", "other").ok).toBe(true);
  machine.set("gate", "open");
  expect(machine.state("gate")).toBe("open");
});

test("a mistake says what is wrong", () => {
  expect(() => machine.fire("nothing", "x")).toThrow("no machine `nothing`");
  expect(machine.state("nothing")).toBeUndefined();
  expect(() => machine.define("bad", { a: { go: "nowhere" }, b: {} })).toThrow("nowhere");
  expect(() => machine.set("parcel", 1, "eaten")).toThrow("eaten");
});
