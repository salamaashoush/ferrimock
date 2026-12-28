import { describe, expect, test } from "bun:test";
import { mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { FerrimockInterceptor, loadMocksDir, services } from "../src/index.js";

const entry = (method: string, path: string, status: number, answer: unknown, at: number) => ({
  startedDateTime: `2026-12-01T10:00:0${at}.000Z`,
  request: { method, url: `https://api.example.com${path}` },
  response: {
    status,
    content: { mimeType: "application/json", text: answer ? JSON.stringify(answer) : "" },
  },
});

const session = {
  log: {
    entries: [
      entry("GET", "/notes", 200, [{ id: 1, text: "one" }, { id: 2, text: "two" }], 0),
      entry("GET", "/notes/1", 200, { id: 1, text: "one" }, 1),
      entry("DELETE", "/notes/1", 204, null, 2),
      entry("GET", "/notes/1", 404, { error: "gone" }, 3),
    ],
  },
};

describe("services.learn", () => {
  test("writes mocks that remember, and says what it learned", async () => {
    const folder = await mkdtemp(join(tmpdir(), "ferrimock-learn-"));
    try {
      const recording = join(folder, "session.har");
      const output = join(folder, "mocks");
      await writeFile(recording, JSON.stringify(session));

      const { report, files, written } = await services.learn({
        recordings: [recording],
        output,
        domains: ["example.com"],
      });
      expect(report.apis).toHaveLength(1);
      const [api] = report.apis;
      expect(api?.entities).toEqual([{ name: "Note", key: "id", records: 2, count: 2, links: {} }]);
      expect(api?.operations.map((held) => held.answeredBy)).toEqual(["world", "world", "world"]);
      expect(files.map((file) => file.name)).toEqual(["records.ts", "seed.json", "handlers.ts"]);
      expect(written).toHaveLength(4);
      expect((await readdir(output)).sort()).toEqual([
        "handlers.ts",
        "recordings",
        "records.ts",
        "report.md",
        "seed.json",
      ]);

      // What was changed stays, and says so where something else was learned.
      const records = join(output, "records.ts");
      const mine = (await readFile(records, "utf8")).replace("  records,", "  records,\n  counts: { Note: 9 },");
      await writeFile(records, mine);
      expect((await services.learn({ recordings: [recording], output })).kept).toEqual([]);
      expect(await readFile(records, "utf8")).toBe(mine);
    } finally {
      await rm(folder, { recursive: true, force: true });
    }
  });

  test("the files are the same mocks in Node", async () => {
    const folder = await mkdtemp(join(import.meta.dir, "learned-"));
    const mocks = new FerrimockInterceptor();
    try {
      await writeFile(join(folder, "session.har"), JSON.stringify(session));
      await services.learn({ recordings: [join(folder, "session.har")], output: folder });
      await rm(join(folder, "session.har"));
      await loadMocksDir(mocks, folder);
      mocks.apply();
      const all = await (await fetch("https://api.example.com/notes")).json();
      expect(all).toEqual([{ id: 1, text: "one" }, { id: 2, text: "two" }]);
      const gone = await fetch("https://api.example.com/notes/1", { method: "DELETE" });
      expect(gone.status).toBe(204);
      const missing = await fetch("https://api.example.com/notes/1");
      expect([missing.status, await missing.json()]).toEqual([404, { error: "gone" }]);
    } finally {
      mocks.dispose();
      await rm(folder, { recursive: true, force: true });
    }
  });

  test("says why there is nothing to learn", () => {
    expect(services.learn({ recordings: ["/nowhere.har"] })).rejects.toThrow("could not read /nowhere.har");
  });
});
