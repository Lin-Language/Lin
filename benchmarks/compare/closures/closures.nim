# closures.nim — closure-heavy event pipeline: capturing closures stored in an
# object inside a seq, folded by a user-defined higher-order proc and composed into
# one nested closure. Prints "RESULT=<int>". See closures.lin for the definition.
const
  EVENTS = 6_000_000
  HANDLERS = 16
  M = 1000003

type
  Fun = proc (x: int): int {.closure.}
  Handler = object
    kind: int
    run: Fun

proc makeHandler(kind, k: int): Handler =
  let run: Fun =
    case kind
    of 0:
      proc (x: int): int = (x + k) mod M
    of 1:
      proc (x: int): int = (x * (k + 1)) mod M
    of 2:
      proc (x: int): int =
        if x mod 2 == 0: x div 2
        else: (3 * x + k) mod M
    else:
      proc (x: int): int = (x * x + k) mod M
  Handler(kind: kind, run: run)

proc applyAll(handlers: openArray[Handler], x: int): int =
  result = x
  for h in handlers:
    result = h.run(result)

proc compose(f, g: Fun): Fun =
  proc (x: int): int = f(g(x))

proc main() =
  var handlers: seq[Handler]
  for i in 0 ..< HANDLERS:
    handlers.add makeHandler(i mod 4, i + 1)

  var chain: Fun = proc (x: int): int = x
  for h in handlers:
    chain = compose(chain, h.run)

  var state = 7
  var total = 0
  for _ in 0 ..< EVENTS:
    state = (state * 16807) mod 2147483647
    let x = state mod M
    total += applyAll(handlers, x) + chain(x)
  echo "RESULT=", total

main()
