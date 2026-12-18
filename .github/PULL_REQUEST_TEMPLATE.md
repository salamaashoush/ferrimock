## Summary

<!-- Briefly describe what this PR changes and why. Link any related issues (e.g. Fixes #123). -->

## Checklist

- [ ] `cargo fmt --all -- --check` passes cleanly
- [ ] `cargo clippy --workspace --all-features --all-targets -- -D warnings` passes cleanly (no new `unsafe` or `unwrap()` in library code)
- [ ] Tests added/updated and passing (`cargo test --workspace` and/or `bun test`)
- [ ] Documentation updated (`site/docs/`, `README.md`, or rustdoc) if CLI flags, YAML schema, or public APIs changed
- [ ] `./scripts/release.sh --verify-pins` passes (required if any crate or npm package version changed)
