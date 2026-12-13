#!/usr/bin/env bash
# Publish a verified VSIX to the VS Code Marketplace.
#
# Usage: VSCE_PAT=... scripts/publish-vsix.sh <extension dir> <vsix> <sha256 file>
#
# <sha256 file> holds the sha256 recorded right after packaging, before the VSIX was verified; the
# VSIX is re-hashed here and refused if it changed, so the Marketplace gets exactly the verified
# bytes. --skip-duplicate makes a re-run (or a version that is already up) a no-op.
# Used by build-binaries.yml and vscode-extension.yml.

set -euo pipefail

[ "$#" -eq 3 ] || { echo "usage: $0 <extension dir> <vsix> <sha256 file>" >&2; exit 2; }
EXT_DIR="$1"
VSIX="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"
SHA_FILE="$3"
[ -n "${VSCE_PAT:-}" ] || { echo "::error::VSCE_PAT is not set" >&2; exit 1; }

expected="$(cat "$SHA_FILE")"
actual="$(shasum -a 256 "$VSIX" | awk '{print $1}')"
if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
  echo "::error::VSIX changed since verification (expected sha256 '$expected', got '$actual'); refusing to publish" >&2
  exit 1
fi
echo "VSIX sha256 matches the recorded package hash: $actual"
cd "$EXT_DIR"
npx @vscode/vsce publish --no-dependencies --skip-duplicate --packagePath "$VSIX"
