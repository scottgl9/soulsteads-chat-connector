#!/usr/bin/env bash
# Compile-only negative consumer; never creates a session or contacts Matrix.
set -euo pipefail
cd "$(dirname "$0")/.."
fixture=tests/fixtures/matrix-native-encryption-guard/Cargo.toml
log=$(mktemp)
trap 'rm -f "$log"' EXIT
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
cargo fetch --locked --manifest-path "$fixture"
if cargo check --locked --offline --manifest-path "$fixture" >"$log" 2>&1; then
    echo "Matrix native plaintext guard failed: unified SDK E2EE compiled." >&2
    exit 1
fi
# Require the intended type guard rejection, rather than counting unrelated
# compilation errors or dependency failures as successful enforcement.
if ! grep -Fq 'const _: fn(&Client) = Client::encryption;' "$log" ||
   ! grep -Fq 'matrix_sdk::encryption::Encryption' "$log" ||
   ! grep -Fq 'error[E0308]: mismatched types' "$log"; then
    cat "$log" >&2
    exit 1
fi
echo "Unified Matrix SDK E2EE refused at the native plaintext compile guard."
