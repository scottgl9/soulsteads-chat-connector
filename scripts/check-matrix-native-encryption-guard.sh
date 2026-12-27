#!/usr/bin/env bash
# Compile-only negative consumer; never creates a session or contacts Matrix.
set -euo pipefail
cd "$(dirname "$0")/.."
fixture=tests/fixtures/matrix-native-encryption-guard/Cargo.toml
log=$(mktemp)
trap 'rm -f "$log"' EXIT
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
cargo fetch --locked --manifest-path "$fixture"
# Hosted CI sets CARGO_TERM_COLOR=always. Explicitly ask Cargo/rustc for
# uncolored human diagnostics so escape sequences cannot break the matcher.
if cargo check --color never --message-format=human --locked --offline --manifest-path "$fixture" >"$log" 2>&1; then
    echo "Matrix native plaintext guard failed: unified SDK E2EE compiled." >&2
    exit 1
fi
# Require the intended type guard rejection, rather than counting unrelated
# compilation errors or dependency failures as successful enforcement.
# One compiler diagnostic plus Cargo's one-error summary are required. A
# second compiler error or a separate Cargo/dependency failure is not a pass.
if [[ $(grep -Ec '^error(\[E[0-9]+\])?:' "$log") -ne 2 ]] ||
   ! grep -Fxq 'error[E0308]: mismatched types' "$log" ||
   ! grep -Fq 'src/matrix_native.rs:' "$log" ||
   ! grep -Fq 'const _: fn(&Client) = Client::encryption;' "$log" ||
   ! grep -Fq 'matrix_sdk::encryption::Encryption' "$log" ||
   ! grep -Fxq 'error: could not compile `soulsteads-chat-connector` (lib) due to 1 previous error' "$log"; then
    cat "$log" >&2
    exit 1
fi
echo "Unified Matrix SDK E2EE refused at the native plaintext compile guard."
