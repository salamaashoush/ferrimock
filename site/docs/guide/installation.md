# Installation

`ferrimock` ships as a standalone CLI binary, native Node.js / Bun packages (NAPI), a Playwright adapter, and modular Rust crates.

## CLI

Install the prebuilt binary via npm or compile from source with Cargo:

```bash
# Prebuilt binary (macOS, Linux, Windows)
npm install -g @ferrimock/cli

# Or build from source (Rust 1.99+, Edition 2024)
cargo install ferrimock-cli --locked
```

Verify installation:

```bash
ferrimock --version
```

### Configuration file

Optional. The CLI reads `./ferrimock.toml`, then `~/.config/ferrimock/config.toml`, or the file named by `--config` or `FERRIMOCK_CONFIG`:

```toml
collections_dir = "mocks"   # where commands look for mocks; the MOCKS_DIR variable wins
port = 3006                 # for `ferrimock serve`
host = "127.0.0.1"          # and [::1], which `localhost` may be; any other address is served alone
```

## Node.js & Bun

Requires Node.js `>= 20.0.0` or Bun. Platform-specific native `@ferrimock/node` binaries are installed automatically via optional dependencies.

```bash
# Core library: setupServer (ferrimock/node), http, graphql, mcp, ai, ws, sse, fake, world, services
bun add -d ferrimock
# or: npm install -D ferrimock

# Playwright adapter: routePage, routeContext, routeWebSocketPage, createFixtures
bun add -d @ferrimock/playwright
```

### Package Overview

| Package | Key Exports | Purpose |
|---|---|---|
| `ferrimock` | `http`, `graphql`, `mcp`, `ai`, `ws`, `sse`, `HttpResponse`, `McpResponse`, `AiResponse`, `FerrimockInterceptor`, `FerrimockServer`, `fake`, `world`, `services`, `loadMocksDir`, `defineConfig` | Main JS/TS SDK + MSW-compatible API + offline & verification services |
| `ferrimock/node` | `setupServer`, `ListenOptions`, `SetupServerApi`, `HarLoadOptions`, verification types | In-process interceptor for `fetch`, `XMLHttpRequest`, `WebSocket` and, on Node, `http.ClientRequest` |
| `ferrimock/browser` | `setupWorker`, `http`, `graphql`, `ws`, `sse`, `world`, `fake` | The same engine as WebAssembly, for [mocking in the page](/guide/browser) |
| `@ferrimock/node` | Native NAPI bindings | Automatically installed by `ferrimock` |
| `@ferrimock/playwright` | `routePage`, `routeContext`, `routeWebSocketPage`, `routeWebSocketContext`, `createFixtures`, `ferrimockFixtures` | Browser-level Playwright routing & test fixtures |

## Rust Crates

Add `ferrimock` (and optionally `ferrimock-verify` for formal verification) to your `Cargo.toml` (MSRV: Rust `1.99`, Edition `2024`):

```toml
[dependencies]
# Default features: engine + consolidator + fake-media + mcp
ferrimock = "0.13"

# Pure-Rust verification engine (zero C++/Z3, workspace-wide unsafe_code = "deny")
ferrimock-verify = "0.13"
```

Workspace crates published under `ferrimock`:

| Crate | Purpose |
|---|---|
| `ferrimock` | Core mocking engine, templates, fake data/media, GraphQL, MCP, AI, spec-driven `World`, HTTP server, management API, proxy, QuickJS scripting |
| `ferrimock-verify` | Pure-Rust formal verification, routing proofs, timed EFSM model checker, contract/HAR runtime verification, MCP & AI oracles, live differential checker |
| `ferrimock-ops` | What the `ferrimock` command does, [as a library](/sdk/rust#embedding-the-commands-ferrimock-ops) |
| `ferrimock-cli` | The `ferrimock` command |

### Lean Embedder Setup

When embedding `ferrimock` inside a browser engine, test runner, or airgapped egress proxy without procedural image/PDF generation or the embedded NotoSans font, disable default features and select only `engine`:

```toml
[dependencies]
ferrimock = { version = "0.13", default-features = false, features = ["engine"] }
```

That is matching, templates, scalar fake data, state machines and YAML/JSON collections, in about 100 crates. HAR files, recording, consolidation, images and PDFs, MCP and everything with a server are features you add.

### Feature Flags Reference

Default feature set: `default = ["engine", "consolidator", "fake-media", "mcp"]`.

| Feature | Default | Implies | Description |
|---|---|---|---|
| `engine` | Yes | `fake-data` | Matching, templates, state machines, YAML/JSON collections, request and response patching |
| `mcp` | Yes | `engine` | First-class MCP protocol kernel (`2026-07-28` and earlier, Streamable HTTP, `stdio`, sessions, SSE `Last-Event-ID`, async `tasks/*`, OAuth 2.1, manifests) |
| `fake-media` | Yes | `fake-data` | Procedural PNG/JPEG image generator (21 kinds) and multi-page PDF document generator (20 presets + embedded NotoSans font) |
| `fake-data` | Yes (via `engine`) | `type-detector` | 150+ pure-Rust scalar, text, place, and distribution fake generators (no image/PDF dependencies) |
| `type-detector` | Yes (via `engine`) | — | Semantic field type inference from field names and observed JSON values |
| `codegen` | Yes (via `consolidator`) | `type-detector` | Tera template code generation from detected field types |
| `consolidator` | Yes | `har`, `codegen` | Merging recorded requests into patterns, and suggestions for unmatched ones |
| `har` | Yes (via `consolidator`) | `engine` | HAR 1.2/1.3 (`.har`, `.har.gz`, Playwright `.har.zip`) and recordings: load, convert, compare, write |
| `graphql` | No | `engine` | GraphQL schema introspection, `async-graphql-parser` AST matching, and mock generation |
| `spec` | No | `engine`, `graphql`, `mcp` | Spec-driven virtual backends (`serve: rest`, `serve: graphql`, `serve: mcp`), relational `World` (`EntityStore`), OpenAPI/GraphQL/MCP inference, and `ContractValidator` |
| `server` | No | `engine`, `mcp`, `hot-reload`, `upstream-relay` | Standalone `axum` HTTP/WebSocket/SSE server with graceful shutdown |
| `hot-reload` | Via `server` | — | File-watching hot reload for mock collections (`notify`) |
| `upstream-relay` | Via `server` | — | Upstream HTTP/SSE passthrough relay client (`reqwest` + `rustls`) |
| `api` | No | `server` | Embeddable runtime management HTTP API router (`/__ferrimock/*` — CRUD, `/machines`, `/chaos`, `/world`, `/calls`, `/coverage`, `/contract/violations`) |
| `proxy` | No | `server` | Zero-buffering reverse proxy and forward `HTTP_PROXY`/`HTTPS_PROXY` selective `CONNECT` MITM proxy with VCR modes |
| `scripting` | No | `engine` | JS/TS-scripted mock handlers on the embedded QuickJS (`ferrijs`) runtime with `oxc` bundling and bytecode disk cache |
| `schema` | No | — | `schemars` JSON Schema generation for editor autocompletion and YAML validation |
| `full` | No | `engine`, `fake-media`, `graphql`, `mcp`, `spec`, `server`, `api`, `schema`, `scripting`, `proxy` | Enables every feature in `ferrimock` |

### `ferrimock-verify` Footprint

`ferrimock-verify` is **100% pure Rust** with `#![deny(unsafe_code)]` workspace-wide and zero C++, SMT solver, or Z3 FFI dependencies. It depends on `ferrimock` with `default-features = false, features = ["engine", "spec", "mcp", "graphql", "har"]`.
