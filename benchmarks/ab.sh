#!/usr/bin/env bash
# A/B benchmark runner: build each benchmark with a given `lin` binary and report
# min wall ms (of RUNS), max RSS KB (of the min-time run's /usr/bin/time -v) and binary size.
#
#   benchmarks/ab.sh <lin-binary> <out-tsv> [name-filter] [src-dir ...]
#
# Output TSV columns: name  min_ms  max_rss_kb  bin_bytes  (BUILD_FAIL on compile error).
# Benchmark sources default to benchmarks/*.lin. Runs under `ulimit -v 8000000`.
# Build all programs first, THEN time them, so compilation never overlaps timing.
set -uo pipefail
LIN="$(readlink -f "$1")"; OUT="$2"; FILTER="${3:-}"
RUNS="${RUNS:-5}"
cd "$(dirname "$0")/.."
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
srcs=(${SRCS:-benchmarks/*.lin})
for src in "${srcs[@]}"; do
  name="$(basename "$src" .lin)"
  [[ -n "$FILTER" && "$name" != *"$FILTER"* ]] && continue
  "$LIN" build "$src" -o "$WORK/$name" >"$WORK/$name.log" 2>&1 || echo "$name" >> "$WORK/failed"
done
: > "$OUT"
ulimit -v 8000000
for src in "${srcs[@]}"; do
  name="$(basename "$src" .lin)"
  [[ -n "$FILTER" && "$name" != *"$FILTER"* ]] && continue
  if [[ ! -x "$WORK/$name" ]]; then printf '%s\tBUILD_FAIL\t-\t-\n' "$name" >> "$OUT"; continue; fi
  size=$(stat -c %s "$WORK/$name")
  "$WORK/$name" >/dev/null 2>&1 || true
  best=999999999; rss=0
  for ((i = 0; i < RUNS; i++)); do
    s=$EPOCHREALTIME
    /usr/bin/time -f "%M" -o "$WORK/rss" "$WORK/$name" >/dev/null 2>&1
    e=$EPOCHREALTIME
    ms=$(( (${e/./} - ${s/./}) / 1000 ))
    r=$(tail -1 "$WORK/rss")
    if (( ms < best )); then best=$ms; fi
    if (( r > rss )); then rss=$r; fi
  done
  printf '%s\t%s\t%s\t%s\n' "$name" "$best" "$rss" "$size" >> "$OUT"
done
