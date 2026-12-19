# revcomp.nim — byte-buffer throughput (Computer Language Benchmarks Game
# "reverse-complement", checksum form). A deterministic Park-Miller MINSTD
# generator fills an N-base ACGT seq[byte]; it is reverse-complemented (A<->T, C<->G,
# read back-to-front) into a second buffer; then a rolling checksum is folded over
# the result. Prints exactly one stdout line "RESULT=<int>".
#
# RESULT = fold h = (h*31 + code) mod 1000000007 over the reverse-complement.
# Parameters (identical across all languages): N=100000000.
const N = 100000000

proc main() =
  let codes = [65'u8, 67, 71, 84]
  var comp: array[128, uint8]
  comp[65] = 84
  comp[84] = 65
  comp[67] = 71
  comp[71] = 67

  var state = 42
  var seq = newSeq[uint8](N)
  for i in 0 ..< N:
    state = (state * 16807) mod 2147483647
    seq[i] = codes[state mod 4]

  var outBuf = newSeq[uint8](N)
  for i in 0 ..< N:
    outBuf[i] = comp[seq[N - 1 - i]]

  var h = 0
  for j in 0 ..< N:
    h = (h * 31 + outBuf[j].int) mod 1000000007
  echo "RESULT=", h

main()
