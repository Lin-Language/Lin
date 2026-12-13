#!/usr/bin/env bash
OUT=$1; W=$2
cd $W
: > $OUT/run.log
run_one() { b=$1; n=$(basename $b); LIN_IMMUT_LOG=$OUT/viol.log timeout 120 $b > $OUT/bin/$n.out 2>&1 < /dev/null; echo "$? $n" >> $OUT/run.log; }
export -f run_one; export OUT
ls $OUT/bin/* | grep -v "\.buildlog$\|\.out$" | xargs -P 8 -I{} bash -c 'run_one {}'
awk '{print $1}' $OUT/run.log | sort | uniq -c
