#!/bin/sh
# The part of CI's cargo cache key that follows the Rust toolchain: the LLVM version and a hash of
# Cargo.lock without the workspace crates' own version numbers, so that a release bump keeps the
# cache.
set -e
cd "$(dirname "$0")/.."
llvm=$("$LLVM_SYS_221_PREFIX"/bin/llvm-config --version)
deps=$(awk -v RS= -v ORS='\n\n' '
  /^\[\[package\]\]/ && !/\nsource = / { sub(/\nversion = "[^"]*"/, "") }
  { print }' Cargo.lock | git hash-object --stdin)
echo "llvm$llvm-$deps"
