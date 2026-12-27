import { describe, expect, test } from "bun:test";
import { mkdtemp, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { services } from "../src/index.js";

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
      expect(written).toHaveLength(3);
      expect(files.map((file) => file.name).sort()).toEqual((await readdir(output)).sort());
    } finally {
      await rm(folder, { recursive: true, force: true });
    }
  });

  test("says why there is nothing to learn", () => {
    expect(services.learn({ recordings: ["/nowhere.har"] })).rejects.toThrow("could not read /nowhere.har");
  });
});
