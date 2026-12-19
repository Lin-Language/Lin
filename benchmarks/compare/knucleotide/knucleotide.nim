# knucleotide.nim — k-mer frequency count: Table[string,int] throughput + per-window
# substring. A deterministic Park-Miller MINSTD generator builds an N-base ACGT
# sequence; a sliding K-wide window is counted into a string-keyed table. Each window
# allocates an owned string key (matching the other languages' per-window substring).
# Prints exactly one stdout line "RESULT=<int>".
#
# RESULT = (sum over keys of count^2) + (number of distinct keys) — order-independent.
# Parameters (identical across all languages): N=40000000, K=8.
import std/tables

const
  N = 40000000
  K = 8
  CODES = "ACGT"

proc main() =
  var state = 42
  var seq = newString(N)
  for i in 0 ..< N:
    state = (state * 16807) mod 2147483647
    seq[i] = CODES[state mod 4]

  var counts = initTable[string, int]()
  let last = N - K + 1
  for i in 0 ..< last:
    inc counts.mgetOrPut(seq[i ..< i + K], 0)

  var sumsq = 0
  for v in counts.values:
    sumsq += v * v
  echo "RESULT=", sumsq + counts.len

main()
