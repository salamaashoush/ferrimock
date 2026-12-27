import { afterEach, describe, expect, it } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { gzipSync } from "node:zlib";
import {
  FerrimockInterceptor,
  services,
  setupServer,
  type DeclarativeProfile,
  type HarLoadOptions,
  type SetupServerApi,
} from "../src/index.js";

/** Compute standard IEEE 802.3 CRC-32 for building valid PKZIP archives in tests. */
function crc32(buf: Uint8Array): number {
  let crc = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    crc ^= buf[i];
    for (let j = 0; j < 8; j++) {
      crc = (crc >>> 1) ^ (crc & 1 ? 0xedb88320 : 0);
    }
  }
  return (crc ^ 0xffffffff) >>> 0;
}

/** Build a minimal Stored (method 0) PKZIP archive from `{ name, data }` entries. */
function buildStoredZip(
  entries: Array<{ name: string; data: Uint8Array | string }>
): Buffer {
  const localParts: Buffer[] = [];
  const centralParts: Buffer[] = [];
  let offset = 0;

  for (const entry of entries) {
    const nameBytes = Buffer.from(entry.name, "utf8");
    const dataBytes =
      typeof entry.data === "string"
        ? Buffer.from(entry.data, "utf8")
        : Buffer.from(entry.data);
    const checksum = crc32(dataBytes);

    const lfh = Buffer.alloc(30 + nameBytes.length);
    lfh.writeUInt32LE(0x04034b50, 0); // Local file header signature
    lfh.writeUInt16LE(20, 4); // Version needed
    lfh.writeUInt16LE(0, 6); // Flags
    lfh.writeUInt16LE(0, 8); // Compression method: Stored
    lfh.writeUInt16LE(0, 10); // Mod time
    lfh.writeUInt16LE(0, 12); // Mod date
    lfh.writeUInt32LE(checksum, 14);
    lfh.writeUInt32LE(dataBytes.length, 18);
    lfh.writeUInt32LE(dataBytes.length, 22);
    lfh.writeUInt16LE(nameBytes.length, 26);
    lfh.writeUInt16LE(0, 28); // Extra len
    nameBytes.copy(lfh, 30);

    const cdfh = Buffer.alloc(46 + nameBytes.length);
    cdfh.writeUInt32LE(0x02014b50, 0); // Central directory header signature
    cdfh.writeUInt16LE(20, 4); // Version made by
    cdfh.writeUInt16LE(20, 6); // Version needed
    cdfh.writeUInt16LE(0, 8); // Flags
    cdfh.writeUInt16LE(0, 10); // Compression: Stored
    cdfh.writeUInt16LE(0, 12); // Mod time
    cdfh.writeUInt16LE(0, 14); // Mod date
    cdfh.writeUInt32LE(checksum, 16);
    cdfh.writeUInt32LE(dataBytes.length, 20);
    cdfh.writeUInt32LE(dataBytes.length, 24);
    cdfh.writeUInt16LE(nameBytes.length, 28);
    cdfh.writeUInt16LE(0, 30); // Extra len
    cdfh.writeUInt16LE(0, 32); // Comment len
    cdfh.writeUInt16LE(0, 34); // Disk start
    cdfh.writeUInt16LE(0, 36); // Internal attrs
    cdfh.writeUInt32LE(0, 38); // External attrs
    cdfh.writeUInt32LE(offset, 42); // Local header offset
    nameBytes.copy(cdfh, 46);

    localParts.push(lfh, dataBytes);
    centralParts.push(cdfh);
    offset += lfh.length + dataBytes.length;
  }

  const centralSize = centralParts.reduce((acc, b) => acc + b.length, 0);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0); // EOCD signature
  eocd.writeUInt16LE(0, 4); // Disk number
  eocd.writeUInt16LE(0, 6); // Start disk
  eocd.writeUInt16LE(entries.length, 8);
  eocd.writeUInt16LE(entries.length, 10);
  eocd.writeUInt32LE(centralSize, 12);
  eocd.writeUInt32LE(offset, 16);
  eocd.writeUInt16LE(0, 20); // Comment len

  return Buffer.concat([...localParts, ...centralParts, eocd]);
}

function makeHarJson(
  entries: Array<{
    method?: string;
    url: string;
    status?: number;
    time?: number;
    body?: unknown;
    contentType?: string;
    sidecarFile?: string;
  }>
): string {
  return JSON.stringify({
    log: {
      version: "1.2",
      creator: { name: "ferrimock-parity-test", version: "1.0" },
      entries: entries.map((e) => {
        const text =
          e.body === undefined
            ? undefined
            : typeof e.body === "string"
              ? e.body
              : JSON.stringify(e.body);
        const content: Record<string, unknown> = {
          size: text ? Buffer.byteLength(text) : 0,
          mimeType: e.contentType ?? "application/json",
        };
        if (text !== undefined) {
          content.text = text;
        }
        if (e.sidecarFile !== undefined) {
          content._file = e.sidecarFile;
        }
        const totalMs = e.time ?? 10;
        return {
          startedDateTime: "2026-01-01T00:00:00.000Z",
          time: totalMs,
          request: {
            method: e.method ?? "GET",
            url: e.url,
            httpVersion: "HTTP/1.1",
            cookies: [],
            headers: [],
            queryString: [],
            headersSize: -1,
            bodySize: 0,
          },
          response: {
            status: e.status ?? 200,
            statusText: "OK",
            httpVersion: "HTTP/1.1",
            cookies: [],
            headers: [
              {
                name: "content-type",
                value: e.contentType ?? "application/json",
              },
            ],
            content,
            redirectURL: "",
            headersSize: -1,
            bodySize: text ? Buffer.byteLength(text) : 0,
          },
          cache: {},
          timings: { send: 1, wait: Math.max(0, totalMs - 2), receive: 1 },
        };
      }),
    },
  });
}

describe("Issue #2 parity: HarLoadOptions, ConsolidateProfile, Unified Fake Services", () => {
  let activeServer: SetupServerApi | null = null;
  const tempDirs: string[] = [];

  afterEach(() => {
    activeServer?.close();
    activeServer = null;
    while (tempDirs.length > 0) {
      const dir = tempDirs.pop();
      if (dir) {
        rmSync(dir, { recursive: true, force: true });
      }
    }
  });

  function makeTempDir(prefix: string): string {
    const dir = mkdtempSync(join(tmpdir(), prefix));
    tempDirs.push(dir);
    return dir;
  }

  describe("Item 3: HarLoadOptions on loadMockFile & loadMocks + .har.zip/.har.gz", () => {
    it("loadMockFile(harPath, { preserveLatency: false }) replays a 5000ms HAR in < 50ms", async () => {
      const dir = makeTempDir("ferrimock-har-latency-");
      const harPath = join(dir, "slow.har");
      writeFileSync(
        harPath,
        makeHarJson([
          {
            url: "https://slow.test/api/report",
            time: 5000,
            body: { report: "instant", recordedMs: 5000 },
          },
        ])
      );

      const server = setupServer();
      activeServer = server;
      const opts: HarLoadOptions = { preserveLatency: false };
      const count = await server.loadMockFile(harPath, opts);
      expect(count).toBe(1);

      server.listen({ onUnhandledRequest: "error" });

      const start = performance.now();
      const res = await fetch("https://slow.test/api/report");
      const elapsedMs = performance.now() - start;

      expect(res.status).toBe(200);
      expect(await res.json()).toEqual({ report: "instant", recordedMs: 5000 });
      expect(elapsedMs).toBeLessThan(50);
    });

    it("loadMockFile(harZipPath) loads a Playwright .har.zip archive with sidecar _file bodies", async () => {
      const dir = makeTempDir("ferrimock-har-zip-");
      const sidecarBody = JSON.stringify({
        source: "playwright-har-zip",
        items: [1, 2, 3],
      });
      const harJson = makeHarJson([
        {
          url: "https://zip.test/api/archive",
          time: 4000,
          sidecarFile: "bodies/resp-1.json",
        },
      ]);
      const zipPath = join(dir, "recording.har.zip");
      writeFileSync(
        zipPath,
        buildStoredZip([
          { name: "har.har", data: harJson },
          { name: "bodies/resp-1.json", data: sidecarBody },
        ])
      );

      const server = setupServer();
      activeServer = server;
      const count = await server.loadMockFile(zipPath, {
        preserveLatency: false,
      });
      expect(count).toBe(1);

      server.listen({ onUnhandledRequest: "error" });
      const res = await fetch("https://zip.test/api/archive");
      expect(res.status).toBe(200);
      expect(await res.json()).toEqual({
        source: "playwright-har-zip",
        items: [1, 2, 3],
      });
    });

    it("loadMockFile(harGzPath) loads a gzip-compressed .har.gz archive", async () => {
      const dir = makeTempDir("ferrimock-har-gz-");
      const gzPath = join(dir, "recording.har.gz");
      const harJson = makeHarJson([
        {
          url: "https://gz.test/api/compressed",
          time: 3000,
          body: { compressed: true },
        },
      ]);
      writeFileSync(gzPath, gzipSync(Buffer.from(harJson, "utf8")));

      const server = setupServer();
      activeServer = server;
      const count = await server.loadMockFile(gzPath, {
        preserveLatency: false,
      });
      expect(count).toBe(1);

      server.listen({ onUnhandledRequest: "error" });
      const res = await fetch("https://gz.test/api/compressed");
      expect(res.status).toBe(200);
      expect(await res.json()).toEqual({ compressed: true });
    });

    it("loadMocks(dir, options) applies domainFilter, urlMatchingMode, and preserveLatency", async () => {
      const dir = makeTempDir("ferrimock-har-dir-");
      writeFileSync(
        join(dir, "multi-origin.har"),
        makeHarJson([
          {
            url: "https://alpha.example.test/v1/whoami",
            time: 5000,
            body: { origin: "alpha" },
          },
          {
            url: "https://beta.example.test/v1/whoami",
            time: 5000,
            body: { origin: "beta" },
          },
          {
            url: "https://blocked.other.test/v1/whoami",
            time: 5000,
            body: { origin: "blocked" },
          },
        ])
      );

      const interceptor = new FerrimockInterceptor();
      const loaded = await interceptor.loadMocks(dir, {
        preserveLatency: false,
        urlMatchingMode: "hostScoped",
        domainFilter: ["example.test"],
      });
      expect(loaded).toBe(2);

      const t0 = performance.now();
      const alpha = await interceptor.matchRequest("GET", "/v1/whoami", undefined, {
        host: "alpha.example.test",
      });
      const beta = await interceptor.matchRequest("GET", "/v1/whoami", undefined, {
        host: "beta.example.test",
      });
      const blocked = await interceptor.matchRequest("GET", "/v1/whoami", undefined, {
        host: "blocked.other.test",
      });
      const elapsed = performance.now() - t0;

      expect(elapsed).toBeLessThan(50);
      expect(JSON.parse(new TextDecoder().decode(alpha!.body))).toEqual({
        origin: "alpha",
      });
      expect(JSON.parse(new TextDecoder().decode(beta!.body))).toEqual({
        origin: "beta",
      });
      expect(blocked).toBeNull();
    });
  });

  describe("Item 4: Declarative ConsolidationProfile on services.consolidate", () => {
    it("accepts a declarative profile object with literalSegments and redactFields", async () => {
      const dir = makeTempDir("ferrimock-consolidate-");
      const inputPath = join(dir, "recordings.json");
      writeFileSync(
        inputPath,
        JSON.stringify({
          name: "recorded",
          enabled: true,
          mocks: [
            {
              id: "m1",
              match: { methods: ["GET"], urls: ["exact:/2.0/files/10001"] },
              response: {
                status: 200,
                body: JSON.stringify({
                  doc_ref: "alpha",
                  api_secret: "sk_live_111",
                  title: "First",
                }),
              },
            },
            {
              id: "m2",
              match: { methods: ["GET"], urls: ["exact:/2.0/files/10002"] },
              response: {
                status: 200,
                body: JSON.stringify({
                  doc_ref: "beta",
                  api_secret: "sk_live_222",
                  title: "Second",
                }),
              },
            },
            {
              id: "m3",
              match: { methods: ["GET"], urls: ["exact:/2.0/files/10003"] },
              response: {
                status: 200,
                body: JSON.stringify({
                  doc_ref: "gamma",
                  api_secret: "sk_live_333",
                  title: "Third",
                }),
              },
            },
          ],
        })
      );

      const profile: DeclarativeProfile = {
        name: "docs-profile",
        literalSegments: ["2.0"],
        placeholderRules: [
          {
            afterSegment: "files",
            placeholderName: "file_id",
            idPattern: "^[0-9]{5}$",
          },
        ],
        fieldTypeOverrides: {
          doc_ref: "uuid",
        },
        redactFields: ["api_secret"],
      };

      const res = await services.consolidate({
        input: inputPath,
        format: "json",
        minPattern: 3,
        enableTemplates: true,
        profile,
      });

      expect(res.mocksBefore).toBe(3);
      expect(res.mocksAfter).toBe(1);
      expect(res.content).toContain("/2.0/files/{file_id}");
      expect(res.content).toContain("uuid()");
      expect(res.content).not.toContain("sk_live_");
      expect(res.content).toContain("[REDACTED]");
    });

    it("accepts a declarative profile loaded via profilePath (YAML)", async () => {
      const dir = makeTempDir("ferrimock-consolidate-path-");
      const inputPath = join(dir, "recordings.json");
      const profilePath = join(dir, "profile.yaml");

      writeFileSync(
        inputPath,
        JSON.stringify({
          name: "recorded",
          enabled: true,
          mocks: [1, 2, 3].map((n) => ({
            id: `u${n}`,
            match: { methods: ["GET"], urls: [`exact:/2.0/users/5000${n}`] },
            response: {
              status: 200,
              body: JSON.stringify({
                token: `secret_tok_${n}`,
                name: `User ${n}`,
              }),
            },
          })),
        })
      );

      writeFileSync(
        profilePath,
        [
          "literal_segments:",
          '  - "2.0"',
          "redact_fields:",
          "  - token",
          'redact_replacement: "***MASKED***"',
        ].join("\n")
      );

      const res = await services.consolidate({
        input: inputPath,
        format: "json",
        minPattern: 3,
        profilePath,
      });

      expect(res.mocksAfter).toBe(1);
      expect(res.content).toContain("/2.0/users/");
      expect(res.content).not.toContain("secret_tok_");
      expect(res.content).toContain("***MASKED***");
    });
  });

  describe("Item 5: Unified Fake Data, Images & PDFs", () => {
    it("services.fakeImage renders all new kinds (avatar, qr, chart) and supports type/format/count", () => {
      // Backward-compatible `type` alias + avatar kind
      const avatar = services.fakeImage({
        type: "avatar",
        width: 96,
        height: 96,
        initials: "FM",
      });
      expect(avatar.mimeType).toBe("image/png");
      const avatarBytes = Buffer.from(avatar.base64, "base64");
      expect(avatarBytes.subarray(0, 4)).toEqual(
        Buffer.from([0x89, 0x50, 0x4e, 0x47])
      );

      // QR kind
      const qr = services.fakeImage({
        imageType: "qr",
        width: 128,
        height: 128,
        cells: 21,
      });
      expect(qr.mimeType).toBe("image/png");
      expect(Buffer.from(qr.base64, "base64").subarray(0, 4)).toEqual(
        Buffer.from([0x89, 0x50, 0x4e, 0x47])
      );

      // Chart kind + JPEG format + batch count
      const charts = services.fakeImage({
        imageType: "chart",
        kind: "bar",
        points: 6,
        width: 160,
        height: 100,
        format: "jpeg",
        quality: 80,
        count: 3,
      });
      expect(charts.mimeType).toBe("image/jpeg");
      expect(charts.items).toHaveLength(3);
      for (const item of charts.items) {
        expect(item.mimeType).toBe("image/jpeg");
        const bytes = Buffer.from(item.base64, "base64");
        // JPEG SOI marker: FF D8
        expect(bytes[0]).toBe(0xff);
        expect(bytes[1]).toBe(0xd8);
      }
    });

    it("services.fakePdf supports presets (invoice, report), composition, count, and legacy { text, pages }", () => {
      // Legacy caller
      const legacy = services.fakePdf({ text: "Hello PDF", pages: 2 });
      const legacyBytes = Buffer.from(legacy.base64, "base64");
      expect(legacyBytes.subarray(0, 5).toString("ascii")).toBe("%PDF-");
      expect(legacy.pages).toBeGreaterThanOrEqual(2);

      // Invoice preset + watermark + batch count
      const invoices = services.fakePdf({
        preset: "invoice",
        title: "Acme Invoice #42",
        watermark: "PAID",
        header: "Acme Corp",
        footer: "Thank you",
        tables: ["3x2"],
        charts: ["bar:5"],
        count: 2,
      });
      expect(invoices.items).toHaveLength(2);
      for (const doc of invoices.items) {
        const bytes = Buffer.from(doc.base64, "base64");
        expect(bytes.subarray(0, 5).toString("ascii")).toBe("%PDF-");
        expect(doc.pages).toBeGreaterThanOrEqual(1);
      }
    });

    it("services.fakeFile makes files by their name, of data that is given", () => {
      const table = services.fakeFile({
        name: "things.csv",
        data: [{ sku: "A-1", price: 2.5 }],
      });
      expect(table.mimeType).toBe("text/csv");
      expect(table.bytes.toString()).toBe("sku,price\r\nA-1,2.50\r\n");

      for (const { name } of services.listGenerators("file")) {
        const file = services.fakeFile({ name: `some${name}` });
        expect(file.name).toBe(`some${name}`);
        expect(file.bytes.length).toBeGreaterThan(100);
      }
      const large = services.fakeFile({ name: "a.pdf", bytes: 1_000_000 });
      expect(large.bytes).toHaveLength(1_000_000);
      expect(() => services.fakeFile({ name: "a.psd" })).toThrow("docx");
    });

    it("an image has a style, a format and data", () => {
      const chart = services.fakeImage({
        type: "chart",
        style: "donut",
        format: "svg",
        data: { Lisbon: 30, Porto: 10 },
      });
      expect(chart.mimeType).toBe("image/svg+xml");
      expect(Buffer.from(chart.base64, "base64").toString()).toContain("Lisbon");
    });

    it("services.listGenerators and services.fakeData expose the unified catalogue with params, images and PDF presets", () => {
      const all = services.listGenerators();
      expect(all.length).toBeGreaterThanOrEqual(110);

      // Every entry carries `params` string
      for (const g of all) {
        expect(typeof g.params).toBe("string");
      }

      const images = services.listGenerators("image");
      expect(images).toHaveLength(38);
      const imageNames = new Set(images.map((g) => g.name));
      for (const required of [
        "placeholder",
        "avatar",
        "qr",
        "chart",
        "blueprint",
        "identicon",
        "waveform",
      ]) {
        expect(imageNames.has(required)).toBe(true);
      }

      const pdfs = services.listGenerators("pdf");
      expect(pdfs).toHaveLength(31);
      expect(pdfs.some((g) => g.name === "invoice")).toBe(true);
      expect(pdfs.some((g) => g.name === "report")).toBe(true);

      // Scalar + composite generation via unified fakeData
      const emails = services.fakeData({ generator: "email", count: 3 });
      expect(emails).toHaveLength(3);
      for (const e of emails) {
        expect(e).toContain("@");
      }
      const users = services.fakeData({ generator: "user", count: 1 });
      const parsedUser = JSON.parse(users[0]);
      expect(parsedUser).toHaveProperty("id");
      expect(parsedUser).toHaveProperty("email");
    });
  });
});
