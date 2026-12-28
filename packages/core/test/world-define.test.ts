import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { toStandardJsonSchema } from "@valibot/to-json-schema";
import { type } from "arktype";
import * as v from "valibot";
import { z } from "zod";
import { http, HttpResponse, world } from "../src/index.js";
import { setupServer } from "../src/node.js";

afterEach(() => world.reset());

describe("world.define", () => {
  test("records of a Zod schema are ones it accepts, typed and linked", () => {
    const Address = z.object({ city: z.string(), zip: z.string().optional() });
    const Customer = z.object({
      id: z.string(),
      email: z.email(),
      home: Address,
      work: Address,
      born: z.iso.date(),
      site: z.url().nullable(),
    });
    const Purchase = z.object({
      id: z.number().int(),
      customerId: z.string(),
      approvedBy: z.string(),
      status: z.enum(["open", "paid"]),
      total: z.number().min(1).max(500),
      tags: z.array(z.string()),
    });
    const db = world.define({
      types: { Customer, Purchase },
      counts: { Purchase: 40 },
      relations: { "Purchase.approvedBy": "Customer" },
    });

    for (const customer of db.Customer.list().records) Customer.parse(customer);
    const purchases = db.Purchase.list();
    expect(purchases.total).toBe(40);
    for (const purchase of purchases.records) {
      Purchase.parse(purchase);
      expect(db.Customer.get(purchase.customerId)).toBeDefined();
      expect(db.Customer.get(purchase.approvedBy)).toBeDefined();
    }

    const made = db.Purchase.create({ total: 7 });
    Purchase.parse(made);
    const total: number = db.Purchase.get(made.id)!.total;
    expect(total).toBe(7);
    // @ts-expect-error There is no such field.
    void made.nothing;
    expect(db.Purchase.update(made.id, { status: "paid" }).status).toBe("paid");
    expect(db.Purchase.list({ filter: { total: { lte: 7 } }, sort: "-total" }).records[0]!.total).toBe(7);
    db.Purchase.delete(made.id);
    expect(db.Purchase.get(made.id)).toBeUndefined();
  });

  test("takes ArkType, Valibot, and types without any library", () => {
    const db = world.define({
      types: {
        Pet: type({ id: "string", name: "string", "age?": "0<=number.integer<=30" }),
        Vet: toStandardJsonSchema(v.object({ id: v.string(), email: v.pipe(v.string(), v.email()) })),
        Visit: { id: "integer", pet: "Pet", vet: "Vet(id)", kind: ["checkup", "surgery"], note: "string?" },
      },
    });
    expect(db.Pet.list().records[0]!.name).toBeString();
    expect(db.Vet.list().records[0]!.email).toContain("@");
    const visit = db.Visit.list().records[0]!;
    expect(db.Pet.get(visit.pet.id)).toEqual(visit.pet);
    expect(Object.keys(visit.vet)).toEqual(["id"]);
    expect(["checkup", "surgery"]).toContain(visit.kind);
  });

  test("says what is wrong", () => {
    expect(() => world.define({ types: { Bad: v.object({ id: v.string() }) } })).toThrow("toStandardJsonSchema");
    expect(() => world.define({ types: { Bad: { id: "text" } } })).toThrow("`Bad.id`: `text`");
    expect(() =>
      world.define({ types: { Bad: z.object({ id: z.string() }) }, relations: { "Bad.x": "Pet" } })
    ).toThrow("no field `x`");
    // @ts-expect-error There is no such option.
    expect(() => world.define({ types: {}, cont: 3 })).toThrow("no option `cont`");
    expect(world.types()).not.toContain("Bad");
  });

  test("is a backend with one mock, and handlers win over it", async () => {
    const db = world.define({
      types: { Ticket: z.object({ id: z.string(), title: z.string(), open: z.boolean() }) },
    });
    const server = setupServer(
      http.get("http://localhost/api/tickets/special", () => HttpResponse.json({ special: true }))
    );
    server.listen({ onUnhandledRequest: "error" });
    try {
      await server.addMock({ id: "tickets", serve: "rest", at: "http://localhost/api" });
      const created = await fetch("http://localhost/api/tickets", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ title: "It rains in", open: true }),
      });
      expect(created.status).toBe(201);
      const { id } = await created.json();
      expect(db.Ticket.get(id)?.title).toBe("It rains in");
      const listed = await (await fetch("http://localhost/api/tickets")).json();
      expect(listed.length).toBeGreaterThan(0);
      const special = await (await fetch("http://localhost/api/tickets/special")).json();
      expect(special).toEqual({ special: true });
      expect((await fetch(`http://localhost/api/tickets/${id}`, { method: "DELETE" })).status).toBe(204);
      expect(db.Ticket.get(id)).toBeUndefined();
    } finally {
      server.close();
    }
  });

  test("a mock file declares types too", async () => {
    const file = join(mkdtempSync(join(tmpdir(), "ferrimock-")), "mocks.yaml");
    writeFileSync(
      file,
      `world:
  types:
    Track: { id: string, title: string, album: Album }
    Album: { id: string, name: string }
  counts: { Track: 12 }
mocks:
  - id: music
    serve: rest
    at: http://localhost/music
    schema: types.openapi.json
`
    );
    const server = setupServer();
    server.listen({ onUnhandledRequest: "error" });
    try {
      await server.loadMockFile(file);
      expect(world.count("Track")).toBe(12);
      const [track] = await (await fetch("http://localhost/music/tracks?limit=1")).json();
      expect(track.title).toBeString();
    } finally {
      server.close();
    }
  });
});
