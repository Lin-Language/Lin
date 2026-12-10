#!/bin/sh
# Build the leak-counting lin-runtime used by the boundary fuzzer's leak oracle
# (crates/lin/tests/boundary_fuzz.rs, docs/TESTING.md). Output:
# target/leakcount-runtime/debug/liblin_runtime.a ; select it with LIN_RUNTIME_LIB=<that path>.
# Programs linked against it print `LEAK_COUNT: live_allocs=N live_bytes=N` to stderr at exit.
#
# The archive is stamped (liblin_runtime.a.stamp) with a hash of the crates/lin-runtime sources plus
# this script's cargo flags. `build-leakcount-runtime.sh --stamp` prints the current stamp without
# building; the integration-test harness compares it to the archive's stamp and rebuilds on a mismatch
# (crates/lin/tests/common/leak_runtime.rs, issue #700).
set -e
cd "$(dirname "$0")/.."
OUT=target/leakcount-runtime
FLAGS="-p lin-runtime --no-default-features --features leak-count"

# sha256 of stdin (GNU sha256sum, or macOS shasum).
sha() { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi; }

# Source dirs the runtime is built from: lin-runtime plus every path dependency it declares
# (lin-common today: its tag constants and hash are shared with codegen).
src_dirs() {
  echo crates/lin-runtime
  sed -n 's/.*path *= *"\([^"]*\)".*/\1/p' crates/lin-runtime/Cargo.toml | while read -r d; do
    (cd crates/lin-runtime && cd "$d" && pwd) | sed "s|^$(pwd)/||"
  done
}

stamp() {
  {
    echo "$FLAGS"
    echo "RUSTFLAGS=${RUSTFLAGS:-}"
    rustc -V
    for f in Cargo.toml Cargo.lock; do
      printf '%s ' "$f"
      sha < "$f"
    done
    src_dirs | LC_ALL=C sort -u | while read -r d; do
      find "$d" -type f \( -name '*.rs' -o -name 'Cargo.toml' \) -not -path '*/target/*'
    done | LC_ALL=C sort | while read -r f; do
      printf '%s ' "$f"
      sha < "$f"
    done
  } | sha | cut -d' ' -f1
}

if [ "$1" = "--stamp" ]; then
  stamp
  exit 0
fi

S="$(stamp)"
# shellcheck disable=SC2086
cargo build $FLAGS --target-dir "$OUT"
echo "$S" > "$OUT/debug/liblin_runtime.a.stamp"
