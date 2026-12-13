#!/usr/bin/env bash
# Package the platform-specific VS Code extension (VSIX) around a set of Lin release binaries.
#
# Usage: scripts/package-vsix.sh <extension dir> <vsix platform> <binaries dir> <version> <bundled lin> <out.vsix>
#
#   <extension dir>  the extension sources, normally editors/vscode
#   <vsix platform>  vsce target: linux-x64 | linux-arm64 | darwin-arm64
#   <binaries dir>   a directory laid out like a release tarball: lin, lin-lsp, liblin_runtime.a,
#                    liblin_runtime_shared.a and (Linux) toolchain/. Its whole content is bundled.
#   <version>        the VSIX version: <major>.<minor> of editors/vscode/package.json (the
#                    extension's own version, independent of Lin's) + "." + git rev-list --count of
#                    the commit built. Computed by the calling workflow; see CLAUDE.md "Releasing".
#   <bundled lin>    which Lin the binaries are, e.g. "2.0.0" or "2.0.0 (master build 1a2b3c4)".
#                    Appended to the extension's description ("Bundles Lin ..."), since the VSIX
#                    version doesn't say which Lin is inside.
#   <out.vsix>       where to write the VSIX
#
# Used by build-binaries.yml (binaries it just built) and vscode-extension.yml (binaries
# downloaded from the latest stable GitHub release), so both produce the same layout:
# extension/bin/<platform>/{lin,lin-lsp,liblin_runtime*.a,toolchain/}. `vsce package --target`
# only stamps the target into the manifest, so any host OS can package any platform.
#
# After packaging, the VSIX is unpacked again and checked: bundled files byte-identical to
# <binaries dir> (exec bits kept on lin/lin-lsp), version + description stamped as asked, target
# platform. This check is OS-independent; running the bundled binaries is
# scripts/verify-package.sh's job (Linux only).
#
# Kept bash-3.2 compatible (macOS runners run it too).

set -euo pipefail

[ "$#" -eq 6 ] || { echo "usage: $0 <extension dir> <vsix platform> <binaries dir> <version> <bundled lin> <out.vsix>" >&2; exit 2; }
EXT_DIR="$(cd "$1" && pwd)"
PLATFORM="$2"
SRC="$(cd "$3" && pwd)"
VERSION="$4"
BUNDLED_LIN="$5"
OUT="$(cd "$(dirname "$6")" && pwd)/$(basename "$6")"

fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }

case "$PLATFORM" in
  linux-x64|linux-arm64|darwin-arm64) ;;
  *) fail "unsupported vsix platform '$PLATFORM'" ;;
esac
printf '%s' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || fail "version must be X.Y.Z (got '$VERSION')"
[ -n "$BUNDLED_LIN" ] || fail "the bundled Lin version must not be empty"
for f in lin lin-lsp; do
  [ -x "$SRC/$f" ] || fail "$SRC/$f is missing or not executable"
done
[ -f "$SRC/liblin_runtime.a" ] || fail "$SRC/liblin_runtime.a is missing"

# Only this platform's binaries: start from an empty bin/ so nothing from another target leaks in.
BIN="$EXT_DIR/bin/$PLATFORM"
rm -rf "${EXT_DIR:?}/bin"
mkdir -p "$BIN"
cp -R "$SRC"/. "$BIN"/
echo "Bundling into bin/$PLATFORM:"
ls -l "$BIN"

# The repository logo is the Marketplace icon.
LOGO="$EXT_DIR/../../logo.png"
if [ -f "$LOGO" ]; then cp "$LOGO" "$EXT_DIR/icon.png"; fi

cd "$EXT_DIR"
npm install
# Stamp the version (unique per commit, so the Marketplace never sees a duplicate) and say which
# Lin is bundled in the description (shown in the Extensions view and on the Marketplace page).
VERSION_STAMP="$VERSION" BUNDLED_LIN="$BUNDLED_LIN" node -e "
  const fs = require('fs');
  const p = JSON.parse(fs.readFileSync('package.json'));
  p.version = process.env.VERSION_STAMP;
  p.description = p.description.replace(/\.?\s*$/, '') + '. Bundles Lin ' + process.env.BUNDLED_LIN + '.';
  fs.writeFileSync('package.json', JSON.stringify(p, null, 2) + '\n');
"
npx @vscode/vsce package --target "$PLATFORM" -o "$OUT"

# Check what was packaged.
check="$(mktemp -d)"
trap 'rm -rf "$check"' EXIT
unzip -q "$OUT" -d "$check"
diff -r "$SRC" "$check/extension/bin/$PLATFORM" \
  || fail "extension/bin/$PLATFORM in the VSIX differs from $SRC"
for f in lin lin-lsp; do
  [ -x "$check/extension/bin/$PLATFORM/$f" ] || fail "VSIX lost the exec bit on bin/$PLATFORM/$f"
done
for d in "$check/extension/bin"/* "$check/extension/bin"/.[!.]*; do
  [ -e "$d" ] || continue
  [ "$(basename "$d")" = "$PLATFORM" ] || fail "VSIX bundles something besides bin/$PLATFORM: bin/$(basename "$d")"
done
packaged="$(node -p "require('$check/extension/package.json').version")"
[ "$packaged" = "$VERSION" ] || fail "VSIX version is '$packaged', expected '$VERSION'"
desc="$(node -p "require('$check/extension/package.json').description")"
case "$desc" in *"Bundles Lin $BUNDLED_LIN."*) ;; *) fail "VSIX description does not name the bundled Lin: $desc" ;; esac
grep -q "TargetPlatform=\"$PLATFORM\"" "$check/extension.vsixmanifest" \
  || fail "VSIX manifest does not target $PLATFORM"
echo "Packaged $OUT (lin-lang $VERSION, $PLATFORM, bundles Lin $BUNDLED_LIN)"
