#!/bin/sh
# Long run of the differential boundary fuzzer (crates/lin/tests/boundary_fuzz.rs).
#
#   scripts/fuzz-boundaries.sh [count] [start-seed]     (defaults: 200 seeds from 1000)
#
# Builds the compiler and the leak-count runtime, then runs `boundary_fuzz_long` with all oracles.
# Add LIN_SANITIZE=address (after scripts/build-asan-runtime.sh) to put the whole run under ASan, and
# LIN_FUZZ_KNOWN_LEAKS=1 / LIN_FUZZ_KNOWN_CRASHES=1 to include the pairs that are known to be broken
# (see the tables at the top of the test). A failing seed's program is saved in target/fuzz-failures/.
# Suitable for a nightly job; the CI smoke run is `cargo test -p lin --test boundary_fuzz`.
set -e
cd "$(dirname "$0")/.."
cargo build -p lin
scripts/build-leakcount-runtime.sh
LIN_FUZZ_COUNT="${1:-200}" LIN_FUZZ_START="${2:-1000}" \
  cargo test -p lin --test boundary_fuzz boundary_fuzz_long -- --ignored --nocapture --test-threads=1
