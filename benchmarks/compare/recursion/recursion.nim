# recursion.nim — naive recursive fib + iterative sumTo. Prints "RESULT=<int>".
const
  FIB_N = 44'i32
  SUM_N = 50_000_000'i64

proc fib(n: int32): int64 =
  if n < 2: n.int64
  else: fib(n - 1) + fib(n - 2)

proc sumTo(n: int64): int64 =
  var acc = 0'i64
  var i = 1'i64
  while i <= n:
    acc += i
    inc i
  acc

let f = fib(FIB_N)
let s = sumTo(SUM_N)
echo "RESULT=", f * 1_000_000_007 + s
