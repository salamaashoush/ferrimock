# Installation

`ferrimock` ships as a standalone CLI binary, native Node.js / Bun packages (NAPI), a Playwright adapter, and modular Rust crates.

## CLI

Install the prebuilt binary via npm or build from source with Cargo:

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

Requires Node.js `>= 20.0.0` or Bun. Prebuilt native `@ferrimock/node` binaries are installed automatically.

```bash
# Core library: setupServer (ferrimock/node), http, graphql, mcp, ai, fake, world, services
bun add -d ferrimock

# Playwright adapter: routePage, routeContext, ferrimockFixtures
bun add -d @ferrimock/playwright
```

Package overview:

| Package | Exports | Purpose |
|---|---|---|
| `ferrimock` | `http`, `graphql`, `mcp`, `ai`, `ws`, `sse`, `HttpResponse`, `McpResponse`, `AiResponse`, `FerrimockInterceptor`, `FerrimockServer`, `fake`, `world`, `services` | Main JS/TS SDK + MSW-compatible API |
| `ferrimock/node` | `setupServer`, verification types | Node/Bun `fetch`, `XHR`, and `http.ClientRequest` interceptor |
| `@ferrimock/node` | Native NAPI bindings | Automatically installed by `ferrimock` |
| `@ferrimock/playwright` | `routePage`, `routeContext`, `routeWebSocketPage`, `routeWebSocketContext`, `createFixtures`, `ferrimockFixtures` | Browser-level Playwright routing |

## Rust Crates

Add `ferrimock` (and optionally `ferrimock-verify` for formal verification) to your `Cargo.toml`:

```toml
[dependencies]
# Default: engine + fake-media + mcp
ferrimock = "0.11"

# Pure-Rust formal verification (zero C++/Z3 dependencies, unsafe_code = "deny")
ferrimock-verify = "0.11"
```

### Lean Embedder Setup (176 Crates)

If you embed `ferrimock` inside a browser engine, test runner, or airgapped egress proxy and do not need procedural image/PDF generation or the embedded NotoSans font, disable default features and select only `engine`:

```toml
[dependencies]
ferrimock = { version = "0.11", default-features = false, features = ["engine"] }
```

This lean configuration compiles down to **176 total crates** in the dependency graph while keeping the wait-free `ArcSwap` routing snapshot, 3-tier template compiler, scalar fake data generators, HAR loader, RFC 6902 patcher, linear consolidator, and AI protocol drivers.

### Feature Flags Reference

| Feature | Default | Implies | Description |
|---|---|---|---|
| `engine` | Yes | `fake-data`, `type-detector`, `codegen`, `consolidator`, `har`, `patching` | Core mock engine: types, YAML/JSON config, 3-tier wait-free matcher, registry, 3-tier template engine, AI drivers, consolidator, HAR loader, RFC 6902 patching |
| `fake-data` | Yes (via `engine`) | `type-detector` | 150+ pure-Rust scalar, text, place, and distribution fake generators (no image/PDF dependencies) |
| `fake-media` | Yes | `fake-data` | Procedural PNG/JPEG image generator (21 kinds) and multi-page PDF document generator (20 presets + embedded NotoSans font) |
| `mcp` | Yes | `engine` | First-class MCP `2025-11-25` protocol kernel (Streamable HTTP, `stdio`, sessions, SSE `Last-Event-ID`, async `tasks/*`, OAuth 2.1, manifests) |
| `graphql` | No | `engine` | GraphQL schema introspection, AST document parsing, and mock generation |
| `spec` | No | `engine`, `graphql`, `mcp` | Spec-driven virtual backends (`serve: rest`, `serve: graphql`, `serve: mcp`), relational `World` (`EntityStore`), OpenAPI/GraphQL/MCP inference, and `ContractValidator` |
| `server` | No | `engine`, `mcp`, `hot-reload`, `upstream-relay` | Standalone `axum` HTTP/WebSocket/SSE server with file-watching hot reload and graceful shutdown |
| `api` | No | `server` | Runtime management HTTP API router (`/__ferrimock/*` — CRUD, `/machines`, `/chaos`, `/world`, `/calls`, `/coverage`) |
| `proxy` | No | `server` | Streaming reverse proxy and forward `HTTP_PROXY`/`HTTPS_PROXY` selective `CONNECT` MITM proxy with VCR modes |
| `scripting` | No | `engine` | JS/TS-scripted mock handlers on the embedded QuickJS (`ferrijs`) runtime with `oxc` bundling and bytecode disk cache |
| `schema` | No | — | `schemars` JSON Schema generation for editor autocompletion |
| `full` | No | All of the above | Enables every feature in `ferrimock` |

### `ferrimock-verify` Footprint

`ferrimock-verify` is **100% pure Rust** with `#![deny(unsafe_code)]` workspace-wide and zero C++, SMT solver, or Z3 FFI dependencies. It depends on `ferrimock` with `default-features = false, features = ["engine", "spec", "mcp", "graphql", "har"]`.
