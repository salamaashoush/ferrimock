#!/usr/bin/env bash
# Builds the browser engine into packages/core/wasm.
#
# Needs the wasm32-unknown-unknown target and a wasm-bindgen of the version in
# Cargo.lock: `cargo install wasm-bindgen-cli --version <that> --locked`.
# wasm-opt makes the result smaller where it is installed.

set -euo pipefail
cd "$(dirname "$0")/.."

wanted=$(sed -n '/^name = "wasm-bindgen"$/{n;s/version = "\(.*\)"/\1/p;}' Cargo.lock)
found=$(wasm-bindgen --version | cut -d' ' -f2)
if [ "$wanted" != "$found" ]; then
    echo "wasm-bindgen is $found, and Cargo.lock has $wanted" >&2
    exit 1
fi

target_dir=${CARGO_TARGET_DIR:-target}
cargo build --profile wasm -p ferrimock-wasm --target wasm32-unknown-unknown
wasm-bindgen --target web --omit-default-module-path --out-dir packages/core/wasm \
    "$target_dir/wasm32-unknown-unknown/wasm/ferrimock_wasm.wasm"
engine=packages/core/wasm/ferrimock_wasm_bg.wasm
if command -v wasm-opt >/dev/null; then
    wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int \
        --enable-sign-ext --enable-mutable-globals --enable-reference-types \
        --enable-multivalue -o "$engine" "$engine"
fi
echo "$engine: $(wc -c < "$engine") bytes, $(gzip -9 -c "$engine" | wc -c) with gzip"
