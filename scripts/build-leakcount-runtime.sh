#!/bin/sh
# Build the leak-counting lin-runtime used by the boundary fuzzer's leak oracle
# (crates/lin/tests/boundary_fuzz.rs, docs/TESTING.md). Output:
# target/leakcount-runtime/debug/liblin_runtime.a ; select it with LIN_RUNTIME_LIB=<that path>.
# Programs linked against it print `LEAK_COUNT: live_allocs=N live_bytes=N` to stderr at exit.
set -e
cd "$(dirname "$0")/.."
cargo build -p lin-runtime --no-default-features --features leak-count --target-dir target/leakcount-runtime
