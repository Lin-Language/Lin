#!/bin/sh
# Build the ASan-instrumented, mimalloc-free lin-runtime used by `LIN_SANITIZE=address`
# (docs/COMPILER.md). Output: target/asan-runtime/x86_64-unknown-linux-gnu/debug/liblin_runtime.a
# (the path `lin build` looks in when LIN_SANITIZE=address). Needs rustup nightly.
set -e
cd "$(dirname "$0")/.."
RUSTFLAGS="-Zsanitizer=address" cargo +nightly build -p lin-runtime \
  --no-default-features --features lsan-roots --target x86_64-unknown-linux-gnu --target-dir target/asan-runtime
