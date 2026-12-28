S=/tmp/claude-1000/-home-linus-Work-linusnorton-lin-lang/a1ffb57c-92ff-45fa-b51c-f4cb76ba649e/scratchpad
F=$S/planar/feed/gtfs.zip; M=$S/planar/ref/node_modules; T=$S/tp; G=$T/transfer-pattern-planner-lin/test/compare/generate.mjs
export TZ=UTC
run() { tag=$1; shift; echo "== $tag load $(cut -d' ' -f1 /proc/loadavg)"; timeout 900 /usr/bin/time -f "wall $tag %e peak %M" "$@" 2>&1; }
for i in 1 2 3 4 5; do
  for alg in raptor csa; do
    run gen-$alg-node node --max-old-space-size=8000 $G $M $F 2027-01-12 $alg 8 $T/out/original-$alg.gz
    run gen-$alg-lin $T/bin/transfer-pattern-planner-generate $F 2027-01-12 $alg 8 $T/out/port-$alg.gz
  done
  run tp-node node --max-old-space-size=8000 $T/node/planner-times.mjs $M $F $T/out/original-raptor.gz
  run tp-lin $T/bin/transfer-pattern-planner-query-times $F $T/out/original-raptor.gz
  run raptor-node node --max-old-space-size=8000 $T/node/raptor-times.mjs $M $F 2027-01-12
  run raptor-lin $T/bin/raptor-query-times $F 2027-01-12
  run csa-node node --max-old-space-size=8000 $T/node/csa-times.mjs $M $F
  run csa-lin $T/bin/connection-scan-algorithm-query-times $F
done
