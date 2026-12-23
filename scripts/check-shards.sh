#!/usr/bin/env bash
# check-shards.sh <dir> <count>: <dir> holds one directory per shard, as written by test-shard.sh
# under TEST_SHARD_DIR. Fails unless there are <count> of them, they saw the same test list, and
# their selections are that list with every name exactly once.
set -euo pipefail

dir=$1
count=$2
shards=("$dir"/*/)
[ "${#shards[@]}" = "$count" ] || { echo "expected $count shards, found ${#shards[@]}" >&2; exit 1; }
for s in "${shards[@]}"; do
  cmp "${shards[0]}all" "${s}all"
done
cat "$dir"/*/shard | LC_ALL=C sort | diff "${shards[0]}all" - || {
  echo "the shards did not run each test exactly once (< never run, > run twice or unknown)" >&2
  exit 1
}
echo "$count shards ran $(wc -l < "${shards[0]}all") tests, each exactly once"
