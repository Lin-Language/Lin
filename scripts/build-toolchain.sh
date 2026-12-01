#!/usr/bin/env bash
# Assemble Lin's bundled Linux link toolchain (ADR-089).
#
# The result lets `lin build` / `lin test` link programs on a machine with NO C compiler: it holds
# `ld.lld` (rustup's rust-lld) plus a static musl sysroot and a musl build of liblin_runtime.a, and
# programs are linked as fully static executables. Used by CI (.github/workflows/build-binaries.yml,
# ci.yml) and by developers, so both run the same steps.
#
# Usage:
#   scripts/build-toolchain.sh [OUT_DIR]        (default OUT_DIR: target/lin-toolchain)
#
# Requirements (build machine only — NOT the end user's machine):
#   - rustup + cargo. The `<arch>-unknown-linux-musl` target is added if missing.
#   - A C compiler able to build the runtime's C dependencies (ring, mimalloc) for musl. `musl-gcc`
#     (Debian/Ubuntu: `apt install musl-tools`) is used when present and is what CI uses.
#
# Environment:
#   LIN_TOOLCHAIN_LLD   use this ld.lld / lld / rust-lld instead of rustup's rust-lld
#   LIN_BIN             lin binary for the post-assembly smoke test
#                       (default: target/release/lin, then target/debug/lin; skipped if none)
#   LIN_TOOLCHAIN_SKIP_SMOKE=1   skip the smoke test
#
# Using the result:
#   - Release packaging copies OUT_DIR to `<dir containing lin>/toolchain`, where `lin` finds it
#     automatically.
#   - In a dev checkout, point at it explicitly:
#       LIN_TOOLCHAIN_DIR=target/lin-toolchain LIN_LINKER=bundled target/debug/lin build foo.lin
#     (the default location is deliberately NOT next to target/debug/lin, so the regular test
#     suite keeps linking with the system cc).

set -euo pipefail

cd "$(dirname "$0")/.."
REPO_ROOT="$(pwd)"
OUT="${1:-target/lin-toolchain}"
case "$OUT" in /*) ;; *) OUT="$REPO_ROOT/$OUT" ;; esac

say()  { printf '==> %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die()  { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(uname -s)" = "Linux" ] || die "the bundled toolchain is Linux-only"
command -v rustc >/dev/null || die "rustc not found (install rustup: https://rustup.rs)"
command -v cargo >/dev/null || die "cargo not found (install rustup: https://rustup.rs)"

ARCH="$(uname -m)"
case "$ARCH" in
  x86_64|aarch64) ;;
  *) die "unsupported architecture '$ARCH' (x86_64 and aarch64 are supported)" ;;
esac
TARGET="${ARCH}-unknown-linux-musl"
SYSROOT="$(rustc --print sysroot)"
HOST="$(rustc -vV | sed -n 's/^host: //p')"

# ---- 1. musl target ----------------------------------------------------------------------------
if [ ! -d "$SYSROOT/lib/rustlib/$TARGET" ]; then
  command -v rustup >/dev/null || die "Rust target $TARGET is not installed and rustup is unavailable"
  say "adding Rust target $TARGET"
  rustup target add "$TARGET"
fi
SELF_CONTAINED="$SYSROOT/lib/rustlib/$TARGET/lib/self-contained"
[ -d "$SELF_CONTAINED" ] || die "missing $SELF_CONTAINED (is the $TARGET target fully installed?)"

find_sysroot_file() {
  # The musl crt objects / libc.a live in self-contained/; libunwind.a has moved between
  # self-contained/ and lib/ across Rust releases, so look in both.
  for d in "$SELF_CONTAINED" "$SYSROOT/lib/rustlib/$TARGET/lib"; do
    if [ -f "$d/$1" ]; then printf '%s\n' "$d/$1"; return 0; fi
  done
  return 1
}

# ---- 2. linker ---------------------------------------------------------------------------------
LLD="${LIN_TOOLCHAIN_LLD:-$SYSROOT/lib/rustlib/$HOST/bin/rust-lld}"
[ -x "$LLD" ] || die "linker not found at $LLD (rustup ships rust-lld with every host toolchain; or set LIN_TOOLCHAIN_LLD)"

# ---- 3. musl runtime ---------------------------------------------------------------------------
TARGET_ENV="$(printf '%s' "$TARGET" | tr '-' '_')"
if command -v musl-gcc >/dev/null 2>&1; then
  export "CC_${TARGET_ENV}=musl-gcc"
else
  warn "musl-gcc not found; building the runtime's C dependencies with the default C compiler."
  warn "If that fails, install musl-tools (Debian/Ubuntu: sudo apt install musl-tools)."
fi
say "building lin-runtime for $TARGET (release)"
cargo build --release -p lin-runtime --target "$TARGET"
RUNTIME="target/$TARGET/release/liblin_runtime.a"
[ -f "$RUNTIME" ] || die "cargo did not produce $RUNTIME"

# ---- 4. assemble -------------------------------------------------------------------------------
say "assembling toolchain in $OUT"
rm -rf "$OUT"
mkdir -p "$OUT/bin" "$OUT/lib" "$OUT/sysroot" "$OUT/LICENSES"

cp -L "$LLD" "$OUT/bin/ld.lld"
chmod 755 "$OUT/bin/ld.lld"

# rust-lld is usually dynamically linked against rustc's libLLVM. Ship every shared library it
# needs that does not come from the base system (glibc and friends are assumed present on any
# glibc-based Linux the `lin` binary itself runs on). `lin` puts <toolchain>/lib on
# LD_LIBRARY_PATH when it runs the linker. ldd runs on the ORIGINAL binary so its own RUNPATH
# resolves.
if ldd "$LLD" >/dev/null 2>&1; then
  ldd "$LLD" | awk '$2 == "=>" { print $1, $3 }' | while read -r name path; do
    case "$path" in
      not) die "ld.lld dependency $name could not be resolved (ldd: not found)" ;;
      /lib/*|/lib64/*|/usr/lib/*|/usr/lib64/*) ;;   # base system library
      *) say "  bundling linker dependency $name"; cp -L "$path" "$OUT/lib/$name" ;;
    esac
  done
fi

for f in crt1.o crti.o crtn.o crtbegin.o crtend.o libc.a libunwind.a; do
  src="$(find_sysroot_file "$f")" || die "missing $f in the $TARGET sysroot ($SELF_CONTAINED)"
  cp "$src" "$OUT/sysroot/$f"
done
cp "$RUNTIME" "$OUT/sysroot/liblin_runtime.a"

# Trim size: drop the runtime archive's DWARF. The linker and its libraries are NOT stripped:
# rustup already ships them stripped, and an older binutils `strip` can corrupt binaries built with
# newer ELF features.
if command -v strip >/dev/null 2>&1; then
  strip --strip-debug "$OUT/sysroot/liblin_runtime.a" || warn "could not strip the runtime archive"
fi

# The bundled linker must run from its new home (with `lin`'s LD_LIBRARY_PATH convention).
run_lld() { LD_LIBRARY_PATH="$OUT/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" "$OUT/bin/ld.lld" -flavor gnu "$@"; }
LLD_VERSION="$(run_lld --version 2>&1)" || die "bundled ld.lld does not run: $LLD_VERSION"
say "bundled linker: $LLD_VERSION"

# ---- 5. licences -------------------------------------------------------------------------------
cp scripts/toolchain-NOTICE.txt "$OUT/LICENSES/NOTICE.txt"
for f in COPYRIGHT LICENSE-APACHE LICENSE-MIT; do
  [ -f "$SYSROOT/share/doc/rust/$f" ] && cp "$SYSROOT/share/doc/rust/$f" "$OUT/LICENSES/rust-$f"
done
if [ -d "$SYSROOT/share/doc/rust/licenses" ]; then
  cp -R "$SYSROOT/share/doc/rust/licenses" "$OUT/LICENSES/rust-licenses"
fi
{
  echo "target: $TARGET"
  echo "rustc: $(rustc -V)"
  echo "linker: $LLD_VERSION"
  echo "lin: $(git describe --always --dirty 2>/dev/null || echo unknown)"
} > "$OUT/VERSION"

# ---- 6. smoke test -----------------------------------------------------------------------------
LIN="${LIN_BIN:-}"
if [ -z "$LIN" ]; then
  for c in target/release/lin target/debug/lin; do [ -x "$c" ] && { LIN="$c"; break; }; done
fi
if [ "${LIN_TOOLCHAIN_SKIP_SMOKE:-}" = "1" ] || [ -z "$LIN" ]; then
  say "skipping smoke test (no lin binary built yet, or LIN_TOOLCHAIN_SKIP_SMOKE=1)"
else
  say "smoke test: linking hello-world with the bundled toolchain and no C compiler on PATH"
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  mkdir "$tmp/empty-path"
  printf 'import { print } from "std/io"\nprint("hello from a static lin binary")\n' > "$tmp/hello.lin"
  LIN_ABS="$(cd "$(dirname "$LIN")" && pwd)/$(basename "$LIN")"
  ( cd "$tmp" && env PATH="$tmp/empty-path" LIN_TOOLCHAIN_DIR="$OUT" LIN_LINKER=bundled \
      LIN_LINK_VERBOSE=1 "$LIN_ABS" build hello.lin -o hello ) || die "smoke test: lin build failed"
  out="$("$tmp/hello")" || die "smoke test: built program failed to run"
  [ "$out" = "hello from a static lin binary" ] || die "smoke test: unexpected output: $out"
  if command -v readelf >/dev/null 2>&1 && readelf -l "$tmp/hello" | grep -q INTERP; then
    die "smoke test: output binary is dynamically linked (has PT_INTERP)"
  fi
  say "smoke test passed"
fi

say "done: $(du -sh "$OUT" | cut -f1) in $OUT"
du -sh "$OUT"/bin/* "$OUT"/lib/* "$OUT"/sysroot/* 2>/dev/null || true
