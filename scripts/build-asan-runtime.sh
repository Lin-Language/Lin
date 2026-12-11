#!/bin/sh
# Build the ASan-instrumented, mimalloc-free lin-runtime used by `LIN_SANITIZE=address`
# (docs/COMPILER.md). Output: target/asan-runtime/x86_64-unknown-linux-gnu/debug/liblin_runtime.a
# (the path `lin build` looks in when LIN_SANITIZE=address). Needs rustup nightly. The shared-refcount
# flavour (liblin_runtime_shared.a) is built next to it for programs that spawn threads.
#
# The archive is stamped (liblin_runtime.a.stamp) like the leak-count runtime; `--stamp` prints the
# current stamp without building (crates/lin/tests/common/leak_runtime.rs, issue #763).
set -e
cd "$(dirname "$0")/.."
. scripts/runtime-stamp.sh
OUT=target/asan-runtime
FLAGS="-p lin-runtime -p lin-runtime-shared --no-default-features --features lin-runtime/lsan-roots,lin-runtime-shared/lsan-roots,lin-runtime-shared/shared-rc --target x86_64-unknown-linux-gnu"
RUSTFLAGS="-Zsanitizer=address"

if [ "$1" = "--stamp" ]; then
  runtime_stamp
  exit 0
fi

S="$(runtime_stamp)"
export RUSTFLAGS
# shellcheck disable=SC2086
cargo +nightly build $FLAGS --target-dir "$OUT"
echo "$S" > "$OUT/x86_64-unknown-linux-gnu/debug/liblin_runtime.a.stamp"
echo "$S" > "$OUT/x86_64-unknown-linux-gnu/debug/liblin_runtime_shared.a.stamp"
