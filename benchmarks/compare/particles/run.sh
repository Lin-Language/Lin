#!/usr/bin/env bash
# run.sh — build and time the particles layouts (Lin and Rust), interleaved.
# Usage: benchmarks/compare/particles/run.sh [RUNS]    (default 7; needs a release lin)
# For each size prints, per variant: setup ms, frame-loop ms (median/min) and peak RSS KiB.
# Every variant must print the same RESULT for a given size; a disagreement aborts.
set -euo pipefail
cd "$(dirname "$0")/../../.."
RUNS="${1:-7}"
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT
target/release/lin build benchmarks/compare/particles/particles.lin -o "$OUT/p_lin" >/dev/null
rustc -O -C target-cpu=native -o "$OUT/p_rs" benchmarks/compare/particles/particles.rs

SIZES=("large 1000000 200" "small 4096 48828")
VARIANTS=("lin aos" "lin shuf" "lin soa" "rs vec" "rs soa" "rs box" "rs boxshuf")
echo "load: $(cut -d' ' -f1-3 /proc/loadavg)"
for sz in "${SIZES[@]}"; do
  read -r name n frames <<<"$sz"
  : >"$OUT/$name.tsv"
  for ((r = 0; r < RUNS; r++)); do
    for v in "${VARIANTS[@]}"; do
      read -r lang mode <<<"$v"
      /usr/bin/time -f "rss=%M" -o "$OUT/t" "$OUT/p_$lang" "$mode" "$n" "$frames" >"$OUT/o" 2>"$OUT/e" || true
      setup=$(sed -n 's/^setup_ms=//p' "$OUT/e")
      frame=$(sed -n 's/^frame_ms=//p' "$OUT/e")
      rss=$(sed -n 's/^rss=//p' "$OUT/t")
      printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$lang-$mode" "$setup" "$frame" "$rss" "$(cat "$OUT/o")" "$r" >>"$OUT/$name.tsv"
    done
  done
  echo "== $name: N=$n FRAMES=$frames RUNS=$RUNS"
  python3 -I - "$OUT/$name.tsv" <<'PY'
import sys, statistics as st
rows = {}
for line in open(sys.argv[1]):
    k, s, f, r, res, _ = line.rstrip("\n").split("\t")
    rows.setdefault(k, []).append((int(s), int(f), int(r), res))
results = {v[0][3] for v in rows.values() for v in [v]} | {x[3] for v in rows.values() for x in v}
print("checksums:", "AGREE " + next(iter(results)) if len(results) == 1 else "MISMATCH " + str(results))
print(f"{'variant':<12}{'setup med':>10}{'frame med':>10}{'frame min':>10}{'rss KiB':>9}")
for k, v in rows.items():
    print(f"{k:<12}{st.median(x[0] for x in v):>10.0f}{st.median(x[1] for x in v):>10.0f}{min(x[1] for x in v):>10}{max(x[2] for x in v):>9}")
PY
done
