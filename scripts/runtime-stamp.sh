# Sourced by scripts/build-leakcount-runtime.sh and scripts/build-asan-runtime.sh (cwd = repo root).
# `runtime_stamp` prints a hash of everything a runtime archive is built from: the cargo flags in
# $FLAGS, $RUSTFLAGS, the rustc version, Cargo.toml/Cargo.lock, and the sources of lin-runtime and
# lin-runtime-shared (the same sources, built with the atomic shared-refcount paths) plus every path
# dependency they declare (lin-common today). One stamp covers both archives built by a script. The test harness compares it with the stamp
# file written next to the archive and rebuilds on a mismatch (crates/lin/tests/common/leak_runtime.rs).

# sha256 of stdin (GNU sha256sum, or macOS shasum).
sha() { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi; }

src_dirs() {
  echo crates/lin-runtime
  echo crates/lin-runtime-shared
  sed -n 's/.*path *= *"\([^"]*\)".*/\1/p' crates/lin-runtime/Cargo.toml | while read -r d; do
    (cd crates/lin-runtime && cd "$d" && pwd) | sed "s|^$(pwd)/||"
  done
}

runtime_stamp() {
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
