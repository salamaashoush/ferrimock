import { afterAll, beforeAll, expect, test } from "bun:test";
import { http, HttpResponse, presign, presignForm, serve, setupServer, world } from "../src/index.js";

const { Photo } = world.define({
  types: { Photo: { id: "integer", name: "string", size: "integer", type: "string", url: "string" } },
  counts: { Photo: 0 },
});

const server = setupServer(
  http.post("https://app.example.com/photos", ({ request }) => {
    const url = new URL("/photos/me.png", request.url).href.replace("app.", "files.");
    return HttpResponse.json({ uploadUrl: presign(url, { type: "image/png" }) });
  }),
  ...serve("uploads", {
    at: "https://files.example.com/photos",
    uploads: { record: "Photo", types: ["image/*"], maxSize: "1kB", signed: true },
  }),
  ...serve("uploads", { at: "https://files.example.com/large", uploads: { interrupt: 4 } })
);

beforeAll(() => server.listen({ onUnhandledRequest: "error" }));
afterAll(() => {
  server.close();
  world.reset();
});

test("a client sends a file where the server says, and it is a record then", async () => {
  const { uploadUrl } = await (await fetch("https://app.example.com/photos", { method: "POST" })).json();
  const bytes = new Uint8Array([0, 255, 128, 10]);
  const put = await fetch(uploadUrl, { method: "PUT", headers: { "content-type": "image/png" }, body: bytes });
  expect([put.status, await put.text()]).toEqual([200, ""]);
  const [photo] = Photo.list().records;
  expect(photo).toMatchObject({ name: "me.png", size: 4, type: "image/png" });

  const got = await fetch(presign(photo!.url, { method: "GET" }));
  expect(new Uint8Array(await got.arrayBuffer())).toEqual(bytes);
  expect((await fetch(photo!.url)).status).toBe(403);
  const over = await fetch(presign(photo!.url, { method: "GET", expires: "0s" }));
  expect(await over.text()).toContain("Request has expired");
});

test("a page sends a form", async () => {
  const { url, fields } = presignForm("https://files.example.com/photos", { key: "forms/${filename}", maxSize: 3 });
  const send = async (content: string) => {
    const form = new FormData();
    for (const [name, value] of Object.entries(fields)) form.append(name, value);
    form.append("file", new File([content], "a.png", { type: "image/png" }));
    return fetch(url, { method: "POST", body: form });
  };
  expect((await send("abc")).status).toBe(204);
  expect(await (await send("abcd")).text()).toContain("EntityTooLarge");
});

test("an upload that breaks off goes on", async () => {
  const at = "https://files.example.com/large";
  const begun = await fetch(at, { method: "POST", headers: { "tus-resumable": "1.0.0", "upload-length": "8" } });
  const upload = new URL(begun.headers.get("location")!, at);
  const send = (offset: number, body: string) =>
    fetch(upload, {
      method: "PATCH",
      headers: {
        "tus-resumable": "1.0.0",
        "upload-offset": String(offset),
        "content-type": "application/offset+octet-stream",
      },
      body,
    });
  expect(send(0, "01234567")).rejects.toThrow();
  await Bun.sleep(5);
  const head = await fetch(upload, { method: "HEAD", headers: { "tus-resumable": "1.0.0" } });
  expect(head.headers.get("upload-offset")).toBe("4");
  expect((await send(4, "4567")).status).toBe(204);
  expect(await (await fetch(upload)).text()).toBe("01234567");
});

test("a mistake says what is wrong", () => {
  expect(() => presign("/files/a.png")).toThrow("needs a host");
  // @ts-expect-error There is no such option.
  expect(() => presign("https://a.example.com/b", { expiry: "1h" })).toThrow("no option `expiry`");
  expect(() => serve("uploads", { at: "/x", uploads: { record: "Nothing" } })).toThrow("no type of the world");
});
