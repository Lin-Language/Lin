# hashjoin.nim — hash-map heavy: join an event stream against a customer table using
# integer-keyed and string-keyed Tables with read-modify-write updates.
# Prints "RESULT=<int>". See hashjoin.lin for the definition.
import std/tables

const
  CUSTOMERS = 60000'i32
  EVENTS = 32_000_000

proc next(s: int): int {.inline.} = (s * 16807) mod 2147483647

proc main() =
  var customers = initTable[int32, int32]()
  for i in 0'i32 ..< CUSTOMERS:
    customers[i * 5 + 1] = i mod 16

  var totals = initTable[string, int]()
  var misses = initTable[int32, int32]()
  var state = 5

  for _ in 0 ..< EVENTS:
    state = next(state)
    let id = int32(state mod 300000)
    let amount = (state div 1000) mod 1000
    if id in customers:
      inc totals.mgetOrPut("c" & $id, 0), amount
    else:
      inc misses.mgetOrPut(id mod 1024, 0)

  var result = 0
  for i in 0'i32 ..< CUSTOMERS:
    let id = i * 5 + 1
    let key = "c" & $id
    if key in totals and id in customers:
      result += totals[key] * (customers[id].int + 1)
  for b in 0'i32 ..< 1024:
    if b in misses:
      result += misses[b].int * (b.int + 1)

  echo "RESULT=", result

main()
