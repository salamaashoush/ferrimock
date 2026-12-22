import { defineConfig } from "tsdown";

// @ferrimock/node (native addon) is a dependency and is auto-externalized.
export default defineConfig({
  entry: {
    index: "src/index.ts",
    node: "src/node.ts",
    // Where MSW 3 keeps them, so that `msw/` can be replaced by `ferrimock/`.
    http: "src/entries/http.ts",
    graphql: "src/entries/graphql.ts",
    ws: "src/entries/ws.ts",
    sse: "src/entries/sse.ts",
    experimental: "src/entries/experimental.ts",
    "utils/delay": "src/entries/utils/delay.ts",
    "utils/bypass": "src/entries/utils/bypass.ts",
    "utils/passthrough": "src/entries/utils/passthrough.ts",
  },
  format: ["esm"],
  dts: true,
  clean: true,
});
