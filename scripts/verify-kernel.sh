#!/bin/sh
# Proves crates/ferrimock-verify/src/kernel.rs with Verus. VERUS names the program.
set -eu
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
{
  echo '#![feature(proc_macro_hygiene)]'
  sed -E 's#^( *)//@ ?#\1#' "${KERNEL:-crates/ferrimock-verify/src/kernel.rs}"
} > "$work/kernel.rs"
"${VERUS:-verus}" --crate-type=lib --no-cheating --triggers-mode silent "$work/kernel.rs" "$@"
