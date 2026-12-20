#!/bin/bash
# usage: run8.sh <lin-dir> <dir> <from> <to>  -> writes <dir>/tNNNN.got ; prints a summary via judge8.py
N=$1; D=$2   # N: directory holding lin and liblin_runtime.a
for i in $(seq $3 $4); do n=$(printf "t%04d" $i); f=$D/$n.lin; [ -f $f ] || continue
  m=$(LIN_RUNTIME_LIB=$N/liblin_runtime.a LIN_NO_OPT=1 timeout 120 $N/lin build $f -o $D/$n.bin </dev/null 2>&1 | sed "s/\x1b\[[0-9;]*m//g")
  if [ -x $D/$n.bin ]; then timeout 10 $D/$n.bin </dev/null > $D/$n.got 2>&1; echo "rc=$?" >> $D/$n.got; else echo "ERR: $(echo "$m" | grep -m1 '^Error\|error')" > $D/$n.got; fi
  rm -f $D/$n.bin
done
