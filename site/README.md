# ferrimock Documentation Site

Built with [Rspress](https://rspress.rs/) v2 and the shared Forged Precision design system across the `ferrimock` / `ferridriver` / `ferricheck` family.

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

## Production Build

Build static HTML and `llms.txt` / `llms-full.txt` bundles into `doc_build/`:

```bash
bun run build
```

Preview the production build locally:

```bash
bun run preview
```
