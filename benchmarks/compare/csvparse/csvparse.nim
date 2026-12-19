# csvparse.nim — string processing: build a CSV document with string concatenation
# and join, split it into lines and fields, parse integers, scan a field byte by byte
# and build output strings. Prints "RESULT=<int>". See csvparse.lin for the definition.
import std/strutils

const
  ROWS = 20000
  ROUNDS = 300
  P = 1000000007

proc next(s: int): int {.inline.} = (s * 16807) mod 2147483647

proc main() =
  var state = 31
  var total = 0

  for _ in 0 ..< ROUNDS:
    var lines = newSeqOfCap[string](ROWS)
    for i in 0 ..< ROWS:
      let s1 = next(state)
      let s2 = next(s1)
      let s3 = next(s2)
      state = s3
      lines.add $i & ",item" & $(s1 mod 1000) & "," & $(s2 mod 97) & "," & $(s3 mod 10007)
    let text = lines.join("\n")

    for line in text.split('\n'):
      let f = line.split(',')
      let id = parseInt(f[0])
      let name = f[1]
      let qp = parseInt(f[2]) * parseInt(f[3])
      var h = 0
      for c in name:
        h = (h * 31 + c.int) mod P
      let output = name & ":" & $qp
      total = (total + h + qp + 3 * output.len + id) mod P

  echo "RESULT=", total

main()
