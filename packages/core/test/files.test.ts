import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setupServer } from "ferrimock/node";

const place = mkdtempSync(join(tmpdir(), "ferrimock-files-"));
const server = setupServer();
const api = "http://files.example.com";

beforeAll(async () => {
  mkdirSync(join(place, "public"));
  mkdirSync(join(place, "mocks"));
  writeFileSync(join(place, "public/a.css"), "a{}");
  writeFileSync(join(place, "digits.txt"), "0123456789");
  writeFileSync(join(place, "large.bin"), Buffer.alloc(17 * 1024 * 1024, 7));
  writeFileSync(
    join(place, "mocks/mocks.yaml"),
    `mocks:
  - { id: digits, match: GET /digits.txt, response: { file: ../digits.txt } }
  - { id: large, match: GET /large.bin, response: { file: ../large.bin } }
  - { id: folder, match: "GET /site/*", response: { file: ../public } }
  - { id: rest, priority: 50, match: "GET /site/*", response: { status: 404, json: { gone: true } } }
  - id: upload
    match: { method: POST, url: /upload, files: { avatar: { type: "image/*", max_size: 1kB } } }
    response: { template: "{{ files[0].name }} {{ files[0].size }} {{ form.note }}" }
  - { id: refused, priority: 50, match: POST /upload, response: { status: 415, json: {} } }
`
  );
  server.listen({ onUnhandledRequest: "error" });
  await server.loadMocks(join(place, "mocks"));
});
afterAll(() => {
  server.close();
  rmSync(place, { recursive: true });
});

describe("files", () => {
  test("have their type, parts and a tag", async () => {
    const whole = await fetch(`${api}/digits.txt`);
    expect(whole.headers.get("content-type")).toBe("text/plain; charset=utf-8");
    expect(await whole.text()).toBe("0123456789");
    const part = await fetch(`${api}/digits.txt`, { headers: { range: "bytes=2-4" } });
    expect([part.status, part.headers.get("content-range"), await part.text()]).toEqual([
      206,
      "bytes 2-4/10",
      "234",
    ]);
    const etag = whole.headers.get("etag") ?? "";
    const again = await fetch(`${api}/digits.txt`, { headers: { "if-none-match": etag } });
    expect(again.status).toBe(304);
  });

  test("that are large are read as they are asked for", async () => {
    const part = await fetch(`${api}/large.bin`, { headers: { range: "bytes=-3" } });
    expect(new Uint8Array(await part.arrayBuffer())).toEqual(new Uint8Array([7, 7, 7]));
  });

  test("of a folder, and what it does not have is for the next mock", async () => {
    const style = await fetch(`${api}/site/a.css`);
    expect([style.headers.get("content-type"), await style.text()]).toEqual(["text/css; charset=utf-8", "a{}"]);
    const missing = await fetch(`${api}/site/b.css`);
    expect([missing.status, await missing.json()]).toEqual([404, { gone: true }]);
  });
});

test("an upload is told by its files", async () => {
  const send = (type: string, size: number) => {
    const form = new FormData();
    form.set("note", "hello");
    form.set("avatar", new File([new Uint8Array(size)], "me.png", { type }));
    return fetch(`${api}/upload`, { method: "POST", body: form });
  };
  expect(await (await send("image/png", 900)).text()).toBe("me.png 900 hello");
  expect((await send("image/png", 1100)).status).toBe(415);
  expect((await send("text/plain", 10)).status).toBe(415);
});
