#!/usr/bin/env bash
# Assemble Lin's bundled Linux link toolchain (COMPILER.md § Bundled linker).
#
# With it, `lin build` / `lin test` link programs on a machine with NO C compiler or linker: `lin`
# itself contains LLD's ELF driver (the `embedded-lld` cargo feature) and this directory supplies a
# static musl sysroot plus a musl build of liblin_runtime.a. Programs are linked as fully static
# executables. Used by CI (.github/workflows/build-binaries.yml, ci.yml) and by developers, so both
# run the same steps.
#
# Usage:
#   cargo build -p lin --features embedded-lld        # (or --release) — needs liblld-22-dev
#   scripts/build-toolchain.sh [OUT_DIR]               # default: <cargo target dir>/lin-toolchain
#
# Requirements (build machine only — NOT the end user's machine):
#   - rustup + cargo. The `<arch>-unknown-linux-musl` target is added if missing.
#   - musl-gcc (Debian/Ubuntu: `apt install musl-tools`) to build the runtime's C dependencies
#     (ring, mimalloc) against musl headers. Required: building them with the glibc compiler would
#     bake in glibc-only symbols (FORTIFY `__*_chk`, `__isoc23_*`) that musl does not provide.
#   - a `lin` built with `--features embedded-lld` from THIS checkout: its runtime stamp is written
#     to OUT_DIR/STAMP, and `lin` refuses a toolchain whose stamp doesn't match its own.
#
# Environment:
#   LIN_BIN   the lin binary (default: <target dir>/release/lin, then <target dir>/debug/lin)
#
# Using the result:
#   - Release packaging copies OUT_DIR to `<dir containing lin>/toolchain`, found automatically.
#   - In a dev checkout, point at it explicitly:
#       LIN_TOOLCHAIN_DIR=target/lin-toolchain LIN_LINKER=bundled target/debug/lin build foo.lin
#     (the default location is deliberately NOT next to target/debug/lin, so the regular test
#     suite keeps linking with the system cc).

set -euo pipefail

cd "$(dirname "$0")/.."
REPO_ROOT="$(pwd)"

say()  { printf '==> %s\n' "$*"; }
die()  { printf 'error: %s\n' "$*" >&2; exit 1; }

[ "$(uname -s)" = "Linux" ] || die "the bundled toolchain is Linux-only"
command -v rustc >/dev/null || die "rustc not found (install rustup: https://rustup.rs)"
command -v cargo >/dev/null || die "cargo not found (install rustup: https://rustup.rs)"
command -v musl-gcc >/dev/null || die "musl-gcc not found (Debian/Ubuntu: sudo apt install musl-tools)"

# Respect CARGO_TARGET_DIR / build.target-dir.
TARGET_DIR="$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
[ -n "$TARGET_DIR" ] || die "could not determine cargo's target directory"

OUT="${1:-$TARGET_DIR/lin-toolchain}"
case "$OUT" in /*) ;; *) OUT="$REPO_ROOT/$OUT" ;; esac

ARCH="$(uname -m)"
case "$ARCH" in
  x86_64|aarch64) ;;
  *) die "unsupported architecture '$ARCH' (x86_64 and aarch64 are supported)" ;;
esac
TARGET="${ARCH}-unknown-linux-musl"
SYSROOT="$(rustc --print sysroot)"

# ---- 1. the lin this toolchain is for ----------------------------------------------------------
LIN="${LIN_BIN:-}"
if [ -z "$LIN" ]; then
  for c in "$TARGET_DIR/release/lin" "$TARGET_DIR/debug/lin"; do [ -x "$c" ] && { LIN="$c"; break; }; done
fi
[ -n "$LIN" ] && [ -x "$LIN" ] || die "no lin binary found; build one first: cargo build -p lin --features embedded-lld"
LIN="$(cd "$(dirname "$LIN")" && pwd)/$(basename "$LIN")"
LLD_VERSION="$("$LIN" __lin-lld --version 2>&1)" \
  || die "$LIN has no embedded linker ($LLD_VERSION); rebuild it with --features embedded-lld"
STAMP="$("$LIN" __toolchain-stamp)"
say "lin: $LIN"
say "embedded linker: $LLD_VERSION"
say "runtime stamp: $STAMP"

# ---- 2. musl target ----------------------------------------------------------------------------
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

# ---- 3. musl runtime ---------------------------------------------------------------------------
TARGET_ENV="$(printf '%s' "$TARGET" | tr '-' '_')"
export "CC_${TARGET_ENV}=musl-gcc"
say "building lin-runtime for $TARGET (release)"
# codegen-units=1 for every crate in the archive (the workspace profile sets it for the two runtime
# crates only) lets LLVM dedupe and inline across each whole crate, which shrinks the archive. Do NOT
# add `lto` (fat LTO roughly doubles the archive) or `panic=abort` (the runtime unwinds faults to the
# async boundary's catch_unwind).
# `lin-runtime-shared` is the same sources with atomic shared refcounts: `lin build` links it only for
# programs that spawn threads, so every other program runs on the plain archive unchanged.
CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 cargo build --release -p lin-runtime -p lin-runtime-shared --target "$TARGET"
RUNTIME="$TARGET_DIR/$TARGET/release/liblin_runtime.a"
RUNTIME_SHARED="$TARGET_DIR/$TARGET/release/liblin_runtime_shared.a"
[ -f "$RUNTIME" ] || die "cargo did not produce $RUNTIME"
[ -f "$RUNTIME_SHARED" ] || die "cargo did not produce $RUNTIME_SHARED"

# ---- 4. assemble -------------------------------------------------------------------------------
say "assembling toolchain in $OUT"
rm -rf "$OUT"
mkdir -p "$OUT/sysroot" "$OUT/LICENSES"
for f in crt1.o crti.o crtn.o crtbegin.o crtend.o libc.a libunwind.a; do
  src="$(find_sysroot_file "$f")" || die "missing $f in the $TARGET sysroot ($SELF_CONTAINED)"
  cp "$src" "$OUT/sysroot/$f"
done
cp "$RUNTIME" "$OUT/sysroot/liblin_runtime.a"
cp "$RUNTIME_SHARED" "$OUT/sysroot/liblin_runtime_shared.a"
# Trim size (best-effort). The prebuilt musl std/compiler_builtins members carry ~10 MB of embedded
# LLVM bitcode (.llvmbc) that a non-LTO native link never reads; drop it, plus the DWARF.
for archive in "$OUT/sysroot/liblin_runtime.a" "$OUT/sysroot/liblin_runtime_shared.a"; do
  if command -v objcopy >/dev/null 2>&1; then
    objcopy --remove-section=.llvmbc --strip-debug "$archive" \
      || { command -v strip >/dev/null 2>&1 && strip --strip-debug "$archive"; } \
      || printf 'warning: could not shrink %s\n' "$archive" >&2
  elif command -v strip >/dev/null 2>&1; then
    strip --strip-debug "$archive" || printf 'warning: could not strip %s\n' "$archive" >&2
  fi
done

# ---- 5. licences + stamp -----------------------------------------------------------------------
cp scripts/toolchain-NOTICE.txt "$OUT/LICENSES/NOTICE.txt"
for f in COPYRIGHT LICENSE-APACHE LICENSE-MIT; do
  if [ -f "$SYSROOT/share/doc/rust/$f" ]; then cp "$SYSROOT/share/doc/rust/$f" "$OUT/LICENSES/rust-$f"; fi
done
if [ -d "$SYSROOT/share/doc/rust/licenses" ]; then
  cp -R "$SYSROOT/share/doc/rust/licenses" "$OUT/LICENSES/rust-licenses"
fi
{
  echo "target: $TARGET"
  echo "rustc: $(rustc -V)"
  echo "linker: $LLD_VERSION (embedded in lin)"
  echo "lin: $(git describe --always --dirty 2>/dev/null || echo unknown)"
} > "$OUT/VERSION"
# Written LAST: a partially assembled directory has no STAMP and is rejected by lin.
printf '%s\n' "$STAMP" > "$OUT/STAMP"

# ---- 6. smoke test -----------------------------------------------------------------------------
# Link + run with an EMPTY PATH (no cc/ld reachable). The second program references std/http's
# TLS client, which pulls the runtime's C dependencies (ring) into the link — the code a
# glibc-built C object would break. The allocator (mimalloc, also C) is exercised by both.
say "smoke test: linking with the bundled toolchain and no C compiler or linker on PATH"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/empty-path"
printf 'import { print } from "std/io"\nprint("hello from a static lin binary")\n' > "$tmp/hello.lin"
cat > "$tmp/tls.lin" <<'EOF'
import { print } from "std/io"
import { fetch } from "std/http"

// Port 1 on loopback refuses immediately: the TLS client is linked in, no network is needed.
val response = fetch("https://127.0.0.1:1/")
print("tls client linked")
EOF
smoke() {
  local name="$1" expect="$2"
  ( cd "$tmp" && env PATH="$tmp/empty-path" LIN_TOOLCHAIN_DIR="$OUT" LIN_LINKER=bundled \
      LIN_LINK_VERBOSE=1 "$LIN" build "$name.lin" -o "$name" ) || die "smoke test: lin build $name.lin failed"
  local out
  out="$(env PATH="$tmp/empty-path" "$tmp/$name")" || die "smoke test: $name failed to run"
  [ "$out" = "$expect" ] || die "smoke test: $name printed '$out', expected '$expect'"
  if command -v readelf >/dev/null 2>&1 && readelf -l "$tmp/$name" | grep -q INTERP; then
    die "smoke test: $name is dynamically linked (has PT_INTERP)"
  fi
}
smoke hello "hello from a static lin binary"
smoke tls "tls client linked"
say "smoke test passed"

say "done: $(du -sh "$OUT" | cut -f1) in $OUT"
du -sh "$OUT"/sysroot/* 2>/dev/null || true
