#!/usr/bin/env bash
# Run one shard of a `lin` test target: test-shard.sh <index> <count> <target> [--skip FILTER]...
# The shards of one <count> partition the target's tests (every <count>th name of the sorted list),
# so together they run each test exactly once. --skip drops the names containing FILTER, as
# libtest's --skip does.
set -euo pipefail

index=$1
count=$2
target=$3
shift 3
skips=()
while [ $# -gt 0 ]; do
  [ "$1" = --skip ] || { echo "unknown argument: $1" >&2; exit 2; }
  skips+=("$2")
  shift 2
done
[ "$index" -ge 1 ] && [ "$index" -le "$count" ] || { echo "shard $index of $count" >&2; exit 2; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cargo test -p lin --test "$target" -- --list --format terse > "$work/list"
sed -n 's/: test$//p' "$work/list" | LC_ALL=C sort > "$work/all"
for s in ${skips[@]+"${skips[@]}"}; do
  grep -vF -- "$s" "$work/all" > "$work/kept" || true
  mv "$work/kept" "$work/all"
done
awk -v i="$index" -v n="$count" '(NR - 1) % n == i - 1' "$work/all" > "$work/shard"

# For the check that the shards together ran every test (scripts/check-shards.sh).
if [ -n "${TEST_SHARD_DIR:-}" ]; then
  mkdir -p "$TEST_SHARD_DIR"
  cp "$work/all" "$work/shard" "$TEST_SHARD_DIR/"
fi

selected=$(wc -l < "$work/shard")
echo "shard $index/$count: $selected of $(wc -l < "$work/all") tests"
[ "$selected" -gt 0 ] || { echo "no tests selected" >&2; exit 1; }

# shellcheck disable=SC2046
cargo test -p lin --test "$target" --no-fail-fast -- --exact $(cat "$work/shard") 2>&1 | tee "$work/log"

# A name libtest does not match is silently not run, so count what was.
ran=$(awk '/^test result:/ { print $4 + $6 + $8 }' "$work/log")
[ "$ran" = "$selected" ] || { echo "shard $index/$count ran ${ran:-0} of $selected selected tests" >&2; exit 1; }
