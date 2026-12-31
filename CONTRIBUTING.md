# Contributing to Ferrimock

Thank you for your interest in contributing to `ferrimock`! `ferrimock` is
pre-1.0 and moving quickly — focused, well-tested pull requests are much easier
to review and merge than large ones. For significant features or architectural
changes, please open an issue first so we can align on the design.

## Repository Layout

- `crates/ferrimock` — Core wait-free matching engine, templates, HAR replay &
  consolidation, spec-driven `World`, timed machines, HTTP/GraphQL/MCP/AI
  protocols, proxy, and QuickJS scripting
- `crates/ferrimock-verify` — 100% pure-Rust formal verification suite
  (`ferrimock check`, zero C++/Z3 dependencies)
- `crates/ferrimock-ops` — The operations of the CLI, for tools that embed them
- `crates/ferrimock-cli` — Standalone CLI binary (`ferrimock`) and npm shim
- `crates/ferrimock-napi` — NAPI-RS bindings (`@ferrimock/node`)
- `crates/ferrimock-ml` — Learned field-type classifier for consolidation
- `packages/core` — Node.js / Bun SDK (`ferrimock`, drop-in MSW API)
- `packages/playwright` — Playwright fixtures & routing adapter
  (`@ferrimock/playwright`)
- `site/` — Rspress documentation website

## Prerequisites

- **Rust toolchain** — Edition 2024. The workspace uses the toolchain configured
  in `rust-toolchain.toml` (with `rustfmt` and `clippy`). The verified stable
  MSRV (`rust-version`) for the stable feature set is declared in `Cargo.toml`.
- **Bun** (`1.3+`) — Required for building and testing the NAPI bindings,
  Node/Bun SDK (`packages/core`), Playwright adapter (`packages/playwright`),
  and the documentation site (`site/`).

## Local Development & Verification

### Rust formatting, linting, and tests

```bash
# Check formatting
cargo fmt --all -- --check

# Run Clippy across all workspace crates, features, and targets
cargo clippy --workspace --all-features --all-targets -- -D warnings

# Run Rust tests (or `cargo nextest run --workspace` if nextest is installed)
cargo test --workspace

# Check rustdoc warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
```

### Node.js / Bun SDK & Playwright adapter

```bash
# Install workspace JS dependencies
bun install

# Build the native NAPI module
(cd crates/ferrimock-napi && bunx @napi-rs/cli build --platform --release)

# Build JS packages (ferrimock and @ferrimock/playwright)
bun run build

# Run all JS/TS tests
bun test ./packages/core/test/ ./packages/core/tests/ ./packages/playwright/test/ ./crates/ferrimock-napi/test/
```

### Documentation website

```bash
cd site
bun install
bun run dev      # Local preview server
bun run build    # Verify production build & link integrity
```

`site/package.json` syncs `CHANGELOG.md` and `UPGRADING.md` from the repository
root via a `prebuild` script. Always edit the root copies rather than generated
mirrors.

### Version pin verification

Whenever any crate or npm package version is touched, verify all workspace
manifests and internal version pins agree:

```bash
./scripts/release.sh --verify-pins
```

## Coding Standards

- **`#![deny(unsafe_code)]`**: Unsafe Rust is denied across the workspace
  (`[workspace.lints.rust]`).
- **Zero-`unwrap` in library/production code**: `clippy::unwrap_used`,
  `clippy::expect_used`, `clippy::panic`, `clippy::indexing_slicing`, and
  `clippy::todo` are enabled as warnings and fail CI under `-D warnings`. Use
  explicit error propagation (`?`, `Result`, `Option`) instead.
- **No unnecessary `#[allow(clippy::...)]`**: Fix the underlying issue instead
  of suppressing lints.
- **Keep hot paths wait-free**: Matching (`try_match_sync`) and routing stay
  lock-free (`ArcSwap`, atomic CAS, `FxHashMap`). Avoid allocations or locks on
  the hot path.
- **Pure-Rust verification**: `ferrimock-verify` must remain 100% pure Rust
  with zero C++/Z3 toolchain dependencies. The Lean proofs and the `#[cfg(kani)]`
  harnesses (`cargo kani -p ferrimock-verify`) check it from outside and are
  only needed to run those checks.

## Commit & Pull Request Guidelines

- **Conventional Commits**: Use `feat:`, `fix:`, `docs:`, `refactor:`, `test:`,
  `perf:`, `ci:`, or `chore:` (with an optional scope such as `feat(mcp):` or
  `fix(verify):`). `CHANGELOG.md` is generated from Conventional Commits via
  `git-cliff`.
- **One concern per PR**: Keep changes focused and reviewable.
- **Tests required**: Behavior changes and bug fixes should include regression
  tests.
- **Docs updated**: If you add or change a CLI flag, YAML schema field, or SDK
  API, update the corresponding page in `site/docs/` in the same PR.

## Security

Please do not open public issues for security vulnerabilities. Follow
[SECURITY.md](./SECURITY.md) to report them privately through GitHub Security
Advisories.

## Code of Conduct

Participation in this project is governed by the
[Code of Conduct](./CODE_OF_CONDUCT.md).

## License

By contributing to `ferrimock`, you agree that your contributions will be
dual-licensed under the [MIT](./LICENSE-MIT) and
[Apache-2.0](./LICENSE-APACHE) licenses.
