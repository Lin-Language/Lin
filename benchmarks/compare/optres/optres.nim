# optres.nim — Option[int] and an ok/err variant returned from small procs,
# forwarded through a second proc and matched on every iteration.
# Prints "RESULT=<int>". See optres.lin for the definition.
import std/options

const
  EVENTS = 150_000_000
  M = 1000003

const DIV_ZERO = cstring"division by zero"

type Res = object
  case ok: bool
  of true: val: int
  of false: err: cstring

proc halve(x: int): Option[int] {.inline.} =
  if x mod 2 == 0: some(x div 2)
  else: none(int)

proc divide(a, b: int): Res {.inline.} =
  if b == 0: Res(ok: false, err: DIV_ZERO)
  else: Res(ok: true, val: a div b)

proc addOne(v: Res): Res {.inline.} =
  if v.ok: Res(ok: true, val: v.val + 1)
  else: Res(ok: false, err: v.err)

proc main() =
  var state = 99
  var sumA, sumB, misses, errs = 0

  for _ in 0 ..< EVENTS:
    state = (state * 16807) mod 2147483647
    let x = state mod M
    let first = halve(x)
    let second = if first.isSome: halve(first.unsafeGet) else: none(int)
    if second.isSome: sumA += second.unsafeGet
    else: inc misses
    let r = addOne(divide(x, x mod 7))
    if r.ok: sumB += r.val
    else: inc errs

  echo "RESULT=", sumA + sumB + misses * 1000003 + errs * 1000000007

main()
