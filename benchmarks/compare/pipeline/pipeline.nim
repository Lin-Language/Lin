# pipeline.nim — range -> map -> filter -> reduce, materializing each stage into
# an explicit seq (no lazy iterator fusion). Prints "RESULT=<int>".
const
  N = 20_000_000
  REPS = 40

proc main() =
  var total = 0
  for r in 0 ..< REPS:
    var a = newSeqUninit[int](N)
    for i in 0 ..< N: a[i] = r + i
    var b = newSeqUninit[int](N)
    for i in 0 ..< N: b[i] = a[i] * 2
    var c: seq[int]
    for x in b:
      if x mod 3 == 0: c.add x
    for x in c: total += x
  echo "RESULT=", total

main()
