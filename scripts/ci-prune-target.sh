#!/bin/sh
# Delete every workspace member's build artifacts from target/, leaving third-party dependency
# artifacts alone. CI caches target/ and runs this before saving and after restoring: a restored
# workspace artifact can carry an mtime newer than the freshly checked-out sources, so cargo
# would treat the crate as fresh and test stale code instead of the PR's.
set -e
cd "$(dirname "$0")/.."
[ -d target ] || exit 0

# Standalone runtime builds: always rebuilt by their scripts, and made entirely of workspace code.
rm -rf target/asan-runtime target/leakcount-runtime

members="lin lin-common lin-lex lin-parse lin-check lin-ir lin-codegen lin-runtime lin-runtime-shared lin-compile lin-lsp"

find target -type d -name .fingerprint | while read -r fp; do
  prof=$(dirname "$fp")
  for m in $members; do
    u=$(echo "$m" | tr - _)
    rm -rf "$prof"/.fingerprint/"$m"-[0-9a-f]*  "$prof"/build/"$m"-[0-9a-f]*  "$prof"/incremental/"$u"-*
    rm -f "$prof"/deps/"$u"-[0-9a-f]* "$prof"/deps/lib"$u"-[0-9a-f]* "$prof"/deps/"$m"-[0-9a-f]*
    rm -f "$prof"/"$m" "$prof"/"$m".d "$prof"/lib"$u".* "$prof"/lib"$u"
  done
  rm -f "$prof"/liblin_runtime*
  rm -rf "$prof"/incremental/lin*
done
