# ferrimock Documentation Site

Built with [Rspress](https://rspress.rs/) v2. The landing page is `theme/components/LandingPage.tsx`, and its samples are in `theme/data/landing.ts`, which `crates/ferrimock-cli/tests/docs.rs` loads.

## Setup

Install dependencies with Bun (or npm):

```bash
bun install
```

## Development

Start the local dev server:

```bash
bun run dev
```

## Examples that run

A `yaml` or `jinja` block marked `live` becomes an editor with the engine behind it, and an `http` block after it has the requests to try. `docs/playground.mdx` has more, from `theme/live/examples.mjs`. The engine is built apart, as [scripts/build-wasm.sh](../scripts/build-wasm.sh) says, and without it only these examples do not work:

```bash
scripts/build-wasm.sh site
bun site/scripts/check-live.mjs
```

The second command runs every one of them.

## Production Build

Build static HTML and `llms.txt` / `llms-full.txt` bundles into `doc_build/`:

```bash
bun run build
```

Preview the production build locally:

```bash
bun run preview
```
