# analytics.nim — record-array analytics: partition, sort, take, group-by and min-by
# over a seq of objects, each stage materialising a new collection of row handles
# (int32 indices into the row table, standing in for Rust's &Row).
# Prints "RESULT=<int>". See analytics.lin for the definition.
import std/[tables, algorithm]

const
  ROWS = 60000
  ROUNDS = 600
  TOP = 500

type
  Row = object
    id: int32
    region: string
    qty: int32
    price: int
    score: int32
  RowRef = int32

proc next(s: int): int {.inline.} = (s * 16807) mod 2147483647

proc main() =
  var rows = newSeqOfCap[Row](ROWS)
  var state = 2024
  for i in 0 ..< ROWS:
    let s1 = next(state)
    let s2 = next(s1)
    let s3 = next(s2)
    let s4 = next(s3)
    state = s4
    rows.add Row(id: i.int32, region: "r" & $(s1 mod 16), qty: int32(s2 mod 50) + 1,
                 price: s3 mod 100000 + 100, score: int32(s4 mod 100))

  var total = 0
  for r in 0 ..< ROUNDS:
    let t = int32((r * 7) mod 100)
    var hi, lo: seq[RowRef]
    for i in 0 ..< ROWS:
      if rows[i].score >= t: hi.add i.int32
      else: lo.add i.int32

    template sortKey(h: RowRef): int = rows[h].price * 100000 + rows[h].id.int
    var sorted = hi
    sorted.sort(proc (a, b: RowRef): int = cmp(sortKey(a), sortKey(b)))
    var topSum = 0
    for k in 0 ..< min(TOP, sorted.len):
      let row = addr rows[sorted[k]]
      topSum += row.qty.int * row.price

    var groups = initTable[string, seq[RowRef]]()
    for h in lo:
      groups.mgetOrPut(rows[h].region, @[]).add h
    var groupAcc = 0
    for g in groups.values:
      var cheapest = rows[g[0]].price
      for h in g:
        cheapest = min(cheapest, rows[h].price)
      groupAcc += g.len * 31 + cheapest

    var best = hi[0]
    var bestKey = rows[best].qty.int * 100000 + rows[best].id.int
    for h in hi:
      let k = rows[h].qty.int * 100000 + rows[h].id.int
      if k < bestKey:
        bestKey = k
        best = h
    total += topSum + groupAcc + rows[best].id.int

  echo "RESULT=", total

main()
