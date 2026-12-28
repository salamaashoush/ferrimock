#!/usr/bin/env bash
# Builds the browser engine into packages/core/wasm.
#
# With `site`, builds the one for the examples of the documentation instead,
# into site/docs/public/live. That one makes images and files too.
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

out=packages/core/wasm
features=()
if [ "${1:-}" = site ]; then
    out=site/docs/public/live
    features=(--features media)
fi

target_dir=${CARGO_TARGET_DIR:-target}
cargo build --profile wasm -p ferrimock-wasm --target wasm32-unknown-unknown ${features[@]+"${features[@]}"}
wasm-bindgen --target web --omit-default-module-path --out-dir "$out" \
    "$target_dir/wasm32-unknown-unknown/wasm/ferrimock_wasm.wasm"
engine=$out/ferrimock_wasm_bg.wasm
if command -v wasm-opt >/dev/null; then
    wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int \
        --enable-sign-ext --enable-mutable-globals --enable-reference-types \
        --enable-multivalue -o "$engine" "$engine"
fi
echo "$engine: $(wc -c < "$engine") bytes, $(gzip -9 -c "$engine" | wc -c) with gzip"
