#!/usr/bin/env bash
# bench_ab.sh -- interleaved A/B performance comparison of two git refs.
#
#   scripts/bench_ab.sh <base-ref> <new-ref>
#
# Builds both refs in release mode in separate worktrees, compiles every benchmark program with
# each compiler, then times them interleaved A/B/A/B and keeps the MIN of N runs per program.
# Prints a table (min ms for each side, microsecond resolution, delta %) and flags anything more than THRESHOLD % slower.
# Exit status: 0 = no regression flagged, 1 = at least one regression flagged, 2 = usage/build error.
#
# Programs timed (all compiled from the NEW ref's sources, so both compilers see identical programs):
#   benchmarks/*.lin                 micro and macro benchmarks
#   benchmarks/compare/*/<name>.lin  the cross-language workloads (Lin side)
#   raptor_load                      RAPTOR GTFS load (short run: no PREP/GROUP/RANGE), if the feed
#                                    (benchmarks/compare/raptor/gtfs.tar.gz) is present
#
# Environment:
#   RUNS=7           timed runs per side per program (min is reported)
#   THRESHOLD=3      flag a program when the new ref is more than this many % slower
#   FILTER=<substr>  only programs whose name contains this
#   MIN_MS=30        programs faster than this (on either side) are too short for a % to mean
#                    anything at ms resolution: reported but never flagged
#   CONFIRM=1        re-time every program that looks slower with 2x RUNS and merge the mins before
#                    flagging it (a single noisy sample otherwise gives false alarms)
#   WORK=<dir>          scratch dir for the two worktrees and compiled binaries (default: a fresh
#                       mktemp -d /tmp/bench_ab.XXXXXX, removed on exit unless KEEP=1; an explicit
#                       WORK is never removed and may be reused with REUSE=1)
#   KEEP=1           keep the worktrees afterwards (reuse them with REUSE=1 to skip the builds)
#   NO_RAPTOR=1      skip the RAPTOR workload
#   PIN_PATTERN      programs matching this glob alternation are timed pinned (default: worker, async or thread
#                    in the name); PIN_CPUS=2,3 the CPUs they are pinned to; PIN_RUNS=21 their sample count
#                    (they report the 25th percentile, not the min; see below); NO_PIN=1 turns it off
#   CARGO_BUILD_JOBS (default 8)
#
# Thread-heavy programs (worker/async/thread in the name) are bimodal when the scheduler is free to place
# the cooperating threads: the same binary ranges 150-240 ms. They are therefore run under `taskset -c 2,3`
# with PIN_RUNS interleaved samples and compared on the 25th percentile (the min of a bimodal sample is a
# coin flip). Their rows are marked "(pin,p25)". Pinned this way `worker_roundtrip` is stable to about 1%.
#
# Resource etiquette (this repo's multi-agent setup): builds run under lin-orch/heavy and the timed
# phase holds lin-orch/bench (an exclusive lock), when those wrappers exist. Comparing a ref with
# itself measures the noise floor (two separate builds of the same source).
set -uo pipefail

if [[ "${1:-}" == "--timed" ]]; then MODE=timed; shift; else MODE=full; fi

HEAVY=/home/vscode/.cache/lin-orch/heavy
BENCH=/home/vscode/.cache/lin-orch/bench
RUNS="${RUNS:-7}"
THRESHOLD="${THRESHOLD:-3}"
MIN_MS="${MIN_MS:-30}"
PIN_CPUS="${PIN_CPUS:-2,3}"
PIN_RUNS="${PIN_RUNS:-21}"
CONFIRM="${CONFIRM:-1}"
FILTER="${FILTER:-}"
if [[ -z "${WORK:-}" ]]; then
  WORK="$(mktemp -d /tmp/bench_ab.XXXXXX)"
  if [[ "${KEEP:-}" != "1" ]]; then
    cleanup_work() {
      git -C "${REPO:-.}" worktree remove --force "$WORK/wtA" 2>/dev/null || true
      git -C "${REPO:-.}" worktree remove --force "$WORK/wtB" 2>/dev/null || true
      rm -rf "$WORK"
      git -C "${REPO:-.}" worktree prune 2>/dev/null || true
    }
    trap cleanup_work EXIT
  fi
fi
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-8}"

is_pinned() { # name -> 0 when it should be timed pinned with p25
  [[ "${NO_PIN:-}" == "1" ]] && return 1
  command -v taskset >/dev/null 2>&1 || return 1
  [[ "$(nproc 2>/dev/null || echo 1)" -ge 4 ]] || return 1
  case "$1" in
    *worker*|*async*|*thread*) return 0 ;;
  esac
  [[ -n "${PIN_PATTERN:-}" && "$1" == $PIN_PATTERN ]]
}

p25() { # microsecond samples on stdin -> 25th percentile
  sort -n | awk '{ a[NR] = $1 } END { print a[int(NR / 4) + 1] }'
}

timed_phase() {
  # args: none; uses $WORK (binaries in $WORK/bin/{A,B}/<name>, program list in $WORK/progs)
  ulimit -v 8000000 2>/dev/null || true
  local rows="${ROWS:-$WORK/rows.tsv}"; : > "$rows"
  local plist="${PROGS:-$WORK/progs}"
  local name a b ms s e i runs pin mark
  while read -r name; do
    [[ -x "$WORK/bin/A/$name" && -x "$WORK/bin/B/$name" ]] || { printf '%s\tSKIP\tSKIP\t-\n' "$name" >> "$rows"; continue; }
    pin=(); mark="-"; runs="$RUNS"
    if is_pinned "$name"; then
      pin=(taskset -c "$PIN_CPUS"); mark="pin,p25"; (( runs < PIN_RUNS )) && runs="$PIN_RUNS"
    fi
    # warm-up (page cache, dynamic loader) for both sides
    timeout 120 "${pin[@]}" "$WORK/bin/A/$name" >/dev/null 2>&1 || true
    timeout 120 "${pin[@]}" "$WORK/bin/B/$name" >/dev/null 2>&1 || true
    a=999999999999; b=999999999999
    local sa="" sb=""
    for ((i = 0; i < runs; i++)); do
      s=$EPOCHREALTIME; timeout 120 "${pin[@]}" "$WORK/bin/A/$name" >/dev/null 2>&1; e=$EPOCHREALTIME
      ms=$(( ${e/./} - ${s/./} )); (( ms < a )) && a=$ms; sa+="$ms "
      s=$EPOCHREALTIME; timeout 120 "${pin[@]}" "$WORK/bin/B/$name" >/dev/null 2>&1; e=$EPOCHREALTIME
      ms=$(( ${e/./} - ${s/./} )); (( ms < b )) && b=$ms; sb+="$ms "
    done
    if [[ "$mark" != "-" ]]; then
      a=$(echo "$sa" | tr ' ' '\n' | grep -v '^$' | p25); b=$(echo "$sb" | tr ' ' '\n' | grep -v '^$' | p25)
    fi
    printf '%s\t%s\t%s\t%s\n' "$name" "$a" "$b" "$mark" >> "$rows"
    echo "  timed $name: A=$((a / 1000))ms B=$((b / 1000))ms ${mark/#-/}" >&2
  done < "$plist"
}

if [[ "$MODE" == "timed" ]]; then timed_phase; exit 0; fi

if [[ $# -ne 2 ]]; then echo "usage: $0 <base-ref> <new-ref>" >&2; exit 2; fi
BASE_REF="$1"; NEW_REF="$2"
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO"
git rev-parse --verify -q "$BASE_REF^{commit}" >/dev/null || { echo "unknown ref: $BASE_REF" >&2; exit 2; }
git rev-parse --verify -q "$NEW_REF^{commit}" >/dev/null || { echo "unknown ref: $NEW_REF" >&2; exit 2; }

wrap_heavy() { if [[ -x "$HEAVY" ]]; then "$HEAVY" "$@"; else "$@"; fi; }

mkdir -p "$WORK"
for side in A B; do
  ref="$BASE_REF"; [[ $side == B ]] && ref="$NEW_REF"
  wt="$WORK/wt$side"
  if [[ "${REUSE:-}" != "1" || ! -d "$wt" ]]; then
    git worktree remove --force "$wt" 2>/dev/null || true
    rm -rf "$wt"
    git worktree add --detach "$wt" "$ref" >/dev/null || { echo "worktree add failed for $ref" >&2; exit 2; }
    echo "Building $side = $ref ($(git rev-parse --short "$ref")) ..." >&2
    # Force a fresh runtime archive: cargo staleness across worktrees/commits once linked a stale one.
    rm -f "$wt"/target/release/liblin_runtime.a "$wt"/target/release/deps/liblin_runtime-*.a
    (cd "$wt" && wrap_heavy cargo build --release -p lin-runtime -p lin-runtime-shared -p lin >&2) || { echo "build of $ref failed" >&2; exit 2; }
  fi
done

SRC="$WORK/wtB"   # program sources come from the NEW ref
progs=()
for f in "$SRC"/benchmarks/*.lin; do progs+=("$(basename "$f" .lin)|$f"); done
for f in "$SRC"/benchmarks/compare/*/*.lin; do
  d="$(basename "$(dirname "$f")")"; b="$(basename "$f" .lin)"
  [[ "$d" == "$b" ]] && progs+=("cmp_$d|$f")
done
if [[ "${NO_RAPTOR:-}" != "1" && -f "$SRC/benchmarks/compare/raptor/gtfs.tar.gz" ]]; then
  rd="$SRC/benchmarks/compare/raptor/lin-manually-typed/src"
  if [[ -f "$rd/bench-load.lin" ]]; then
    sed "s#^val DATA_DIR = .*#val DATA_DIR = \"$SRC/benchmarks/compare/raptor/gtfs.tar.gz\"#" "$rd/bench-load.lin" > "$rd/bench-load-ab.lin"
    progs+=("raptor_load|$rd/bench-load-ab.lin")
  fi
fi

rm -rf "$WORK/bin"; mkdir -p "$WORK/bin/A" "$WORK/bin/B"; : > "$WORK/progs"
echo "Compiling programs with both compilers ..." >&2
for p in "${progs[@]}"; do
  name="${p%%|*}"; src="${p#*|}"
  [[ -n "$FILTER" && "$name" != *"$FILTER"* ]] && continue
  echo "$name" >> "$WORK/progs"
  for side in A B; do
    ( cd "$WORK/wt$side" && ./target/release/lin build "$src" -o "$WORK/bin/$side/$name" >"$WORK/bin/$side/$name.log" 2>&1 ) || rm -f "$WORK/bin/$side/$name"
  done
done

run_timed() { # $1=runs $2=progs file $3=rows file
  if [[ -x "$BENCH" ]]; then
    WORK="$WORK" RUNS="$1" PROGS="$2" ROWS="$3" "$BENCH" bash "${BASH_SOURCE[0]}" --timed
  else
    WORK="$WORK" RUNS="$1" PROGS="$2" ROWS="$3" bash "${BASH_SOURCE[0]}" --timed
  fi
}
slower() { # a b -> exit 0 when B is flaggably slower than A
  awk -v a="$1" -v b="$2" -v t="$THRESHOLD" -v m="$MIN_MS" 'BEGIN { m *= 1000; exit !(a >= m && b >= m && (b - a) * 100 / a > t) }'
}

echo "Timing (RUNS=$RUNS, interleaved A/B) ..." >&2
run_timed "$RUNS" "$WORK/progs" "$WORK/rows.tsv"

if [[ "$CONFIRM" == "1" ]]; then
  : > "$WORK/progs2"
  while IFS=$'\t' read -r name a b _; do
    [[ "$a" == SKIP ]] && continue
    slower "$a" "$b" && echo "$name" >> "$WORK/progs2"
  done < "$WORK/rows.tsv"
  if [[ -s "$WORK/progs2" ]]; then
    echo "Confirming $(wc -l < "$WORK/progs2") suspect program(s) with $((RUNS * 2)) runs ..." >&2
    run_timed "$((RUNS * 2))" "$WORK/progs2" "$WORK/rows2.tsv"
    awk -F'\t' 'NR==FNR { a2[$1]=$2; b2[$1]=$3; next }
      { if ($1 in a2) { if (a2[$1] < $2) $2 = a2[$1]; if (b2[$1] < $3) $3 = b2[$1] } print $1 "\t" $2 "\t" $3 "\t" $4 }' \
      "$WORK/rows2.tsv" "$WORK/rows.tsv" > "$WORK/rows3.tsv" && mv "$WORK/rows3.tsv" "$WORK/rows.tsv"
  fi
fi

printf '\nA = %s (%s)\nB = %s (%s)\nmin of %s interleaved runs; flag threshold +%s%% (programs under %sms are not flagged)\n\n' \
  "$BASE_REF" "$(git -C "$WORK/wtA" rev-parse --short HEAD)" "$NEW_REF" "$(git -C "$WORK/wtB" rev-parse --short HEAD)" "$RUNS" "$THRESHOLD" "$MIN_MS"
printf '%-34s %10s %10s %9s  %s\n' program A_ms B_ms delta% flag
flagged=0; n=0; sum=0; maxabs=0
while IFS=$'\t' read -r name a b mark; do
  if [[ "$a" == SKIP ]]; then printf '%-34s %10s %10s %9s  %s\n' "$name" - - - "skipped (build failed on a side)"; continue; fi
  d=$(awk -v a="$a" -v b="$b" 'BEGIN { if (a <= 0) print "0.0"; else printf "%.1f", (b - a) * 100 / a }')
  flag=""
  if slower "$a" "$b"; then flag="SLOWER"; flagged=$((flagged + 1)); fi
  if awk -v a="$a" -v b="$b" -v m="$MIN_MS" 'BEGIN { m *= 1000; exit !(a < m || b < m) }'; then flag="(short)"; fi
  [[ -z "$flag" && "$mark" == "pin,p25" ]] && flag="(pin,p25)"
  [[ "$flag" == "SLOWER" && "$mark" == "pin,p25" ]] && flag="SLOWER (pin,p25)"
  printf '%-34s %10.1f %10.1f %8s%%  %s\n' "$name" "$(awk -v a="$a" 'BEGIN { print a / 1000 }')" "$(awk -v b="$b" 'BEGIN { print b / 1000 }')" "$d" "$flag"
  n=$((n + 1))
  sum=$(awk -v s="$sum" -v d="$d" 'BEGIN { print s + d }')
  maxabs=$(awk -v m="$maxabs" -v d="$d" 'BEGIN { if (d < 0) d = -d; print (d > m ? d : m) }')
done < "$WORK/rows.tsv"
awk -v s="$sum" -v n="$n" -v m="$maxabs" 'BEGIN { if (n) printf "\nprograms: %d  mean delta: %+.2f%%  max |delta|: %.1f%%\n", n, s / n, m }'
echo "flagged (> +${THRESHOLD}% slower): $flagged"

if [[ "${KEEP:-}" != "1" ]]; then
  git worktree remove --force "$WORK/wtA" 2>/dev/null || true
  git worktree remove --force "$WORK/wtB" 2>/dev/null || true
fi
[[ $flagged -eq 0 ]]
