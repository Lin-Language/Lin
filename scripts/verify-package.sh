#!/usr/bin/env bash
# Verify Linux release packages the way a user receives them (COMPILER.md § Bundled linker). Run by build-binaries.yml
# after packaging and BEFORE anything is published.
#
# Usage: scripts/verify-package.sh <lin-linux-*.tar.gz> <lin-lang-*.vsix> <vsix platform, e.g. linux-x64>
#
# For both the tarball and the VSIX layout (extension/bin/<platform>/): checks the files, exec bits
# and toolchain STAMP; then, with `env -i PATH=/nonexistent` (no cc/ld reachable at all), runs
# `lin build` + the produced binary and `lin test` on a *.test.lin. Also runs lin through a
# symlink in another directory (the ~/.local/bin layout of install.sh / the VS Code "Install on
# PATH" command) and installs the tarball with install.sh from a file:// URL.

set -euo pipefail

[ "$#" -eq 3 ] || { echo "usage: $0 <tarball> <vsix> <vsix-platform>" >&2; exit 2; }
abspath() { (cd "$(dirname "$1")" && printf '%s/%s\n' "$(pwd)" "$(basename "$1")"); }
TARBALL="$(abspath "$1")"
VSIX="$(abspath "$2")"
PLATFORM="$3"
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"

say()  { printf '==> %s\n' "$*"; }
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

say "package sizes"
ls -l "$TARBALL" "$VSIX"

mkdir -p "$work/tar" "$work/vsix" "$work/home" "$work/proj"
tar -xzf "$TARBALL" -C "$work/tar"
unzip -q "$VSIX" -d "$work/vsix"

check_layout() {
  local label="$1" dir="$2"
  say "[$label] layout: $dir"
  for f in lin lin-lsp; do
    [ -f "$dir/$f" ] || fail "[$label] missing $f"
    [ -x "$dir/$f" ] || fail "[$label] $f is not executable ($(ls -l "$dir/$f"))"
  done
  [ -f "$dir/liblin_runtime.a" ] || fail "[$label] missing liblin_runtime.a"
  [ -f "$dir/liblin_runtime_shared.a" ] || fail "[$label] missing liblin_runtime_shared.a"
  [ -f "$dir/toolchain/STAMP" ] || fail "[$label] missing toolchain/STAMP"
  for f in crt1.o crti.o crtn.o crtbegin.o crtend.o libc.a libunwind.a liblin_runtime.a liblin_runtime_shared.a; do
    [ -f "$dir/toolchain/sysroot/$f" ] || fail "[$label] missing toolchain/sysroot/$f"
  done
  [ -f "$dir/toolchain/LICENSES/NOTICE.txt" ] || fail "[$label] missing toolchain/LICENSES/NOTICE.txt"
  local want have
  want="$(env -i PATH=/nonexistent "$dir/lin" __toolchain-stamp)"
  have="$(tr -d '[:space:]' < "$dir/toolchain/STAMP")"
  [ "$want" = "$have" ] || fail "[$label] toolchain STAMP '$have' does not match lin's '$want'"
  env -i PATH=/nonexistent "$dir/lin" __lin-lld --version >/dev/null || fail "[$label] lin has no embedded linker"
  ls -l "$dir/lin" "$dir/lin-lsp"
  du -sh "$dir/toolchain"
}

check_layout tarball "$work/tar"
check_layout vsix "$work/vsix/extension/bin/$PLATFORM"

cat > "$work/proj/hello.lin" <<'EOF'
import { print } from "std/io"
import { map } from "std/iter"
import { toUpper } from "std/string"

print(["static", "lin"].map(w => w.toUpper()))
EOF
cat > "$work/proj/smoke.test.lin" <<'EOF'
import { expect, toBe, test, suite, run } from "std/test"

run(suite("package smoke", [test("adds", () => [expect(1 + 1).toBe(2)])]))
EOF

cat > "$work/proj/args.lin" <<'EOF'
import { args, print } from "std/io"

print(args())
EOF

# Build, run and test with `lin` (any path, incl. a symlink) in an environment with nothing on PATH.
exercise() {
  local label="$1" lin="$2"
  say "[$label] lin build/run/test with env -i PATH=/nonexistent ($lin)"
  ( cd "$work/proj" && env -i PATH=/nonexistent HOME="$work/home" "$lin" build hello.lin -o "hello-$label" ) \
    || fail "[$label] lin build failed"
  if readelf -l "$work/proj/hello-$label" | grep -q INTERP; then
    fail "[$label] built program is dynamically linked (has PT_INTERP)"
  fi
  local out
  out="$(env -i PATH=/nonexistent HOME="$work/home" "$work/proj/hello-$label")" || fail "[$label] built program failed"
  case "$out" in *STATIC*LIN*) ;; *) fail "[$label] unexpected program output: $out" ;; esac
  ( cd "$work/proj" && env -i PATH=/nonexistent HOME="$work/home" "$lin" build args.lin -o "args-$label" ) \
    || fail "[$label] lin build of args.lin failed"
  out="$(env -i PATH=/nonexistent "$work/proj/args-$label" one "two words")" || fail "[$label] args program failed"
  [ "$out" = '["one", "two words"]' ] || fail "[$label] args() returned $out for two arguments"
  ( cd "$work/proj" && env -i PATH=/nonexistent HOME="$work/home" "$lin" test smoke.test.lin ) \
    || fail "[$label] lin test failed"
}

exercise tarball "$work/tar/lin"
exercise vsix "$work/vsix/extension/bin/$PLATFORM/lin"

# The symlinked layout: ~/.local/bin/lin -> <extension>/bin/<platform>/lin. lin must still find its
# toolchain next to the REAL binary.
mkdir -p "$work/home/.local/bin"
ln -s "$work/vsix/extension/bin/$PLATFORM/lin" "$work/home/.local/bin/lin"
exercise symlink "$work/home/.local/bin/lin"

# install.sh against the tarball (file:// URL), with a PATH holding only the tools install.sh needs
# — no cc/gcc/clang — so the "no C linker found" warning must NOT fire (the toolchain is present).
say "install.sh from file://$TARBALL"
mkdir -p "$work/tools"
for t in sh curl tar gzip mktemp rm mkdir cp chmod ln dirname uname; do
  p="$(command -v "$t")" || fail "verification host lacks $t"
  ln -s "$p" "$work/tools/$t"
done
install_log="$work/install.log"
env -i PATH="$work/tools" HOME="$work/home" \
  LIN_DOWNLOAD_URL="file://$TARBALL" \
  LIN_LIB_DIR="$work/inst/lib/lin" LIN_BIN_DIR="$work/inst/bin" \
  sh "$REPO_ROOT/install.sh" > "$install_log" 2>&1 || { cat "$install_log"; fail "install.sh failed"; }
cat "$install_log"
if grep -q "no C linker found" "$install_log"; then
  fail "install.sh warned about a missing C linker although the bundled toolchain was installed"
fi
check_layout installed "$work/inst/lib/lin"
exercise installed "$work/inst/bin/lin"

say "package verification passed"
