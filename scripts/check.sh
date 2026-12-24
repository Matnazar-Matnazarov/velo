#!/bin/sh
# Lints and tests everything, as should be done before a merge. Compiles with
# fewer optimizations than a release, to be quicker.
# Tests that need a GPU, a sound card or the clips of make-fixtures.sh skip
# themselves when those are missing.
set -eu
cd "$(dirname "$0")/.."
export CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
target=$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
# Apart from the real builds, which would otherwise be redone every time.
export CARGO_TARGET_DIR="$target/check"
cargo clippy --release --workspace --all-targets -- -D warnings
cargo test --release --workspace
