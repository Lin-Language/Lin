#!/bin/sh
# Build the leak-counting lin-runtime used by the boundary fuzzer's leak oracle
# (crates/lin/tests/boundary_fuzz.rs, docs/TESTING.md). Output:
# target/leakcount-runtime/debug/liblin_runtime.a ; select it with LIN_RUNTIME_LIB=<that path>. The
# shared-refcount flavour (liblin_runtime_shared.a, linked into programs that spawn threads) is built
# next to it and found as its sibling.
# Programs linked against it print `LEAK_COUNT: live_allocs=N live_bytes=N` to stderr at exit.
#
# The archive is stamped (liblin_runtime.a.stamp) with a hash of the crates/lin-runtime sources plus
# this script's cargo flags. `build-leakcount-runtime.sh --stamp` prints the current stamp without
# building; the integration-test harness compares it to the archive's stamp and rebuilds on a mismatch
# (crates/lin/tests/common/leak_runtime.rs, issues #700, #763).
set -e
cd "$(dirname "$0")/.."
. scripts/runtime-stamp.sh
OUT=target/leakcount-runtime
FLAGS="-p lin-runtime -p lin-runtime-shared --no-default-features --features lin-runtime/leak-count,lin-runtime-shared/leak-count,lin-runtime-shared/shared-rc"

if [ "$1" = "--stamp" ]; then
  runtime_stamp
  exit 0
fi

S="$(runtime_stamp)"
# shellcheck disable=SC2086
cargo build $FLAGS --target-dir "$OUT"
echo "$S" > "$OUT/debug/liblin_runtime.a.stamp"
echo "$S" > "$OUT/debug/liblin_runtime_shared.a.stamp"
