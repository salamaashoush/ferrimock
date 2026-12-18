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
| `ferrimock/node` | `setupServer`, `ListenOptions`, `SetupServerApi`, `HarLoadOptions`, verification types | In-process Node/Bun `fetch`, `XMLHttpRequest`, and `http.ClientRequest` interceptor |
| `@ferrimock/node` | Native NAPI bindings | Automatically installed by `ferrimock` |
| `@ferrimock/playwright` | `routePage`, `routeContext`, `routeWebSocketPage`, `routeWebSocketContext`, `createFixtures`, `ferrimockFixtures` | Browser-level Playwright routing & test fixtures |

## Rust Crates

Add `ferrimock` (and optionally `ferrimock-verify` for formal verification) to your `Cargo.toml` (MSRV: Rust `1.99`, Edition `2024`):

```toml
[dependencies]
# Default features: engine + fake-media + mcp
ferrimock = "0.11"

# Pure-Rust formal verification engine (zero C++/Z3, workspace-wide unsafe_code = "deny")
ferrimock-verify = "0.11"
```

Workspace crates published under `ferrimock`:

| Crate | Purpose |
|---|---|
| `ferrimock` | Core mocking engine, templates, fake data/media, GraphQL, MCP, AI, spec-driven `World`, HTTP server, management API, proxy, QuickJS scripting |
| `ferrimock-verify` | Pure-Rust formal verification, routing proofs, timed EFSM model checker, contract/HAR runtime verification, MCP & AI oracles, live differential checker |
| `ferrimock-cli` | Standalone `ferrimock` CLI binary (`mock`, `fake`, `world`, `check`, `diff`, `mcp`, `proxy`) |

### Lean Embedder Setup (176 Crates)

When embedding `ferrimock` inside a browser engine, test runner, or airgapped egress proxy without procedural image/PDF generation or the embedded 2 MB NotoSans font, disable default features and select only `engine`:

```toml
[dependencies]
ferrimock = { version = "0.11", default-features = false, features = ["engine"] }
```

This lean configuration compiles down to **176 total crates** in the dependency graph while keeping the wait-free `ArcSwap` 3-tier routing snapshot, 3-tier compiled template engine, scalar fake data generators, HAR loader (`.har` / `.har.gz` / `.har.zip`), RFC 6902 patcher, linear `O(N)` consolidator, and all 4 AI/LLM protocol drivers.

### Feature Flags Reference

Default feature set: `default = ["engine", "fake-media", "mcp"]`.

| Feature | Default | Implies | Description |
|---|---|---|---|
| `engine` | Yes | `fake-data`, `type-detector`, `codegen`, `consolidator`, `har`, `patching` | Core mock engine: types, YAML/JSON config, 3-tier wait-free matcher, registry, 3-tier template engine, AI drivers, consolidator, HAR loader, RFC 6902 patching |
| `mcp` | Yes | `engine` | First-class MCP `2025-11-25` protocol kernel (Streamable HTTP, `stdio`, sessions, SSE `Last-Event-ID`, async `tasks/*`, OAuth 2.1, manifests) |
| `fake-media` | Yes | `fake-data` | Procedural PNG/JPEG image generator (21 kinds) and multi-page PDF document generator (20 presets + embedded NotoSans font) |
| `fake-data` | Yes (via `engine`) | `type-detector` | 150+ pure-Rust scalar, text, place, and distribution fake generators (no image/PDF dependencies) |
| `type-detector` | Yes (via `engine`) | — | Semantic field type inference from field names and observed JSON values |
| `codegen` | Yes (via `engine`) | `type-detector` | Tera template code generation from detected field types |
| `consolidator` | Yes (via `engine`) | `type-detector`, `codegen` | Linear `O(N)` mock & MCP consolidation with pattern detection and declarative profiles |
| `har` | Yes (via `engine`) | — | HAR 1.2/1.3 loading (`.har`, `.har.gz`, Playwright `.har.zip`), diffing, and HAR export |
| `patching` | Yes (via `engine`) | — | RFC 6902 JSON Patch, JSONPath, regex, and header request/response patching (`PatchUpstream`) |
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
