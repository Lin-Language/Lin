#!/usr/bin/env bash
# The cheap CI checks, to run before pushing: formatting, the generated stdlib pages, the benchmark
# IR snapshots, the unit tests of every crate but `lin` (including the runtime's ABI manifest), the
# generic `Number` gate on a sample of its rows, and the corpus under the exact ownership and
# immutability verifiers.
# Runs every check and fails at the end if any failed. CI runs the full suites.
set -uo pipefail
cd "$(dirname "$0")/.."

cargo build --workspace || exit 1

failed=()
check() {
  local name=$1
  shift
  echo "==> $name"
  "$@" || failed+=("$name")
}

pages() {
  ./target/debug/lin run docs-site/builder/gen-stdlib.lin &&
    [ -z "$(git status --porcelain -- docs-site/content/stdlib | grep -v '^[MA] ')" ] || {
    echo "docs-site/content/stdlib was regenerated; commit it" >&2
    return 1
  }
}

check "formatting" ./target/debug/lin fmt --check stdlib/ examples/ crates/lin/tests/ benchmarks/ docs-site/builder/
check "stdlib reference pages" pages
check "benchmark IR snapshots" env LIN_CONV_DRIFT=1 python3 scripts/ir_snapshot.py --check
check "unit tests" cargo test --workspace --exclude lin --quiet
check "generic Number gate (sample)" env LIN_GATE_SAMPLE=1 cargo test -p lin --test generic_concrete_gate --quiet
check "corpus, exact ownership and immutability verifiers" env LIN_VERIFY_RC=exact LIN_VERIFY_IMMUT=1 ./target/debug/lin test stdlib/ examples/ crates/lin/tests/ --timeout 120 </dev/null

if [ ${#failed[@]} -gt 0 ]; then
  printf 'FAILED: %s\n' "${failed[@]}" >&2
  exit 1
fi
echo "all pre-push checks passed"
