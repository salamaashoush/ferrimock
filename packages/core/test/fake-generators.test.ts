import { describe, expect, test } from "bun:test";
import { fake, services } from "ferrimock";

describe("fake", () => {
  test("a record is of one person, and an order adds up", () => {
    const person = fake.person("de-DE");
    expect(person.name).toBe(`${person.first_name} ${person.last_name}`);
    expect(person.phone).toStartWith("+49");
    expect(fake.address("fr").country).toBe("France");
    const order = fake.order(3);
    expect(order.items).toHaveLength(3);
    const lines = order.items.reduce((sum: number, line: { total: number }) => sum + line.total, 0);
    expect(order.subtotal).toBeCloseTo(lines, 2);
  });

  test("codes and formats are what they are named for", () => {
    expect(fake.iban("DE")).toMatch(/^DE\d{20}$/);
    expect(fake.ulid()).toHaveLength(26);
    expect(fake.uuidV7()[14]).toBe("7");
    expect(fake.nanoid(8)).toHaveLength(8);
    expect(fake.pattern("[A-Z]{3}-\\d{4}")).toMatch(/^[A-Z]{3}-\d{4}$/);
    expect(fake.csv("id:uuid,price", 4).trim().split("\r\n")).toHaveLength(5);
    const day = fake.dateBetween("2026-01-01", "2026-01-02");
    expect(["2026-01-01", "2026-01-02"]).toContain(day);
    expect(() => fake.pattern("(")).toThrow();
  });

  test("a function gives what the generator of its name gives in a template", () => {
    // They share one table, so that a seed makes the same of both.
    const made = (make: () => unknown) => {
      fake.setSeed(7);
      return make();
    };
    try {
      for (const name of ["name", "email", "price", "words", "alphanumeric", "number", "float", "file_size", "digit", "boolean"]) {
        const own = name.replace(/_(\w)/g, (_, letter) => letter.toUpperCase()) as "name";
        expect(made(() => fake[own]())).toEqual(made(() => fake.generate(name)));
      }
      expect(fake.number(5000)).toBeGreaterThanOrEqual(5000);
    } finally {
      fake.setSeed(null);
    }
  });

  test("generate() calls every generator there is by its name", () => {
    const all = services.listGenerators().filter(({ category }) => !["image", "pdf", "file"].includes(category));
    expect(all.length).toBeGreaterThan(120);
    for (const { name } of all) {
      expect(fake.generate(name)).toBeDefined();
    }
    expect(fake.generate("array", { type: "digit", count: 10, unique: true })).toHaveLength(10);
    expect(() => fake.generate("nonsense")).toThrow("nonsense");
    expect(services.fakeData({ generator: "city", args: { locale: "nl" } })[0]).toBeString();
  });
});
