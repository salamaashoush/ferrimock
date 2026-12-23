import { existsSync } from "node:fs";
import { defineConfig } from "tsdown";

// Where MSW 3 keeps them, so that `msw/` can be replaced by `ferrimock/`.
const entries = {
  http: "src/entries/http.ts",
  graphql: "src/entries/graphql.ts",
  ws: "src/entries/ws.ts",
  sse: "src/entries/sse.ts",
  experimental: "src/entries/experimental.ts",
  "utils/delay": "src/entries/utils/delay.ts",
  "utils/bypass": "src/entries/utils/bypass.ts",
  "utils/passthrough": "src/entries/utils/passthrough.ts",
};

const engine = existsSync(new URL("./wasm/ferrimock_wasm.js", import.meta.url));
if (!engine) console.warn("no browser build: run scripts/build-wasm.sh first");

export default defineConfig([
  // @ferrimock/node (native addon) is a dependency and is auto-externalized.
  {
    entry: { index: "src/index.ts", node: "src/node.ts", ...entries },
    format: ["esm"],
    dts: true,
    clean: true,
  },
  ...(engine ? [browser()] : []),
]);

// The same code over the WebAssembly engine. `scripts/build-wasm.sh` makes it.
function browser() {
  return {
    entry: { index: "src/web/index.ts", ...entries },
    outDir: "dist/browser",
    format: ["esm"],
    platform: "browser",
    fixedExtension: true,
    dts: true,
    clean: true,
    // A page may load this without a bundler.
    deps: { alwaysBundle: [/.*/] },
    plugins: [
      {
        name: "browser-engine",
        resolveId: {
          order: "pre",
          handler(id: string) {
            const src = new URL("./src/", import.meta.url).pathname;
            if (id === "@ferrimock/node") return `${src}web/native.ts`;
            if (id === "@mswjs/interceptors/ClientRequest") return `${src}web/no-client-request.ts`;
            return null;
          },
        },
      },
    ],
  };
}
