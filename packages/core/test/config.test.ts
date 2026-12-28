import { expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { loadConfig, services } from "../src/index.js";

test("a file has snake_case and code has camelCase, and neither takes what there is not", async () => {
  const folder = mkdtempSync(join(tmpdir(), "config-"));
  const path = join(folder, "ferrimock.config.yaml");
  try {
    writeFileSync(path, "port: 3006\nmocks_dir: ./mocks\n");
    expect(await loadConfig(path)).toMatchObject({ port: 3006, mocksDir: "./mocks" });
    writeFileSync(path, "mocksDir: ./mocks\n");
    await expect(loadConfig(path)).rejects.toThrow("a configuration has no `mocksDir`");

    writeFileSync(join(folder, "a.yaml"), "mocks: []\n");
    const input = join(folder, "a.yaml");
    await expect(services.consolidate({ input, profile: "literalSegments: [v2]" })).rejects.toThrow(
      "a consolidation profile has no `literalSegments`"
    );
    // @ts-expect-error There is no such option.
    await expect(services.consolidate({ input, profile: { literals: [] } })).rejects.toThrow("no option `literals`");
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
});
