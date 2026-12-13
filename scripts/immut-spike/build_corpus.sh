#!/usr/bin/env bash
# usage: build_corpus.sh <worktree> <outdir>   -- builds every entry program with the report + check on
W=$1; OUT=$2
L=$W/target/debug/lin
mkdir -p $OUT/bin; : > $OUT/report.jsonl; : > $OUT/build.log
cd $W
progs=$( (ls examples/*/main.lin; ls benchmarks/*.lin; ls benchmarks/multifile/*.lin benchmarks/multifile_val_read/*.lin 2>/dev/null; ls benchmarks/compare/*/*.lin; ls benchmarks/compare/raptor/lin-manually-typed/src/bench*.lin) | sort -u)
build_one() {
  p=$1; n=$(echo $p | tr '/' '_' | sed 's/\.lin$//')
  if LIN_IMMUT_REPORT=$OUT/report.jsonl LIN_IMMUT_CHECK=${IMMUT_MODE:-1} timeout 300 $L build $p -o $OUT/bin/$n > $OUT/bin/$n.buildlog 2>&1; then echo "OK $p $n"; else echo "FAIL $p $n"; fi
}
export -f build_one; export L OUT
echo "$progs" | xargs -P 16 -I{} bash -c 'build_one {}' >> $OUT/build.log
grep -c OK $OUT/build.log; grep FAIL $OUT/build.log
