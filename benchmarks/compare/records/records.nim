# records.nim — record-access-bound stateful simulation. A single value-semantics
# object threaded through field-read + reconstruct cycles. Prints "RESULT=<int>".
#
# Parameters (identical across all languages): N=400000000, MOD=2147483647.
const
  N = 400_000_000
  MOD = 2147483647

type State = object
  a, b, c, d, e, f: int

proc step(s: State): State {.inline.} =
  State(
    a: (s.a * 1103515245 + s.f + 12345) mod MOD,
    b: (s.b + s.a * 3) mod MOD,
    c: (s.c * 5 + s.b) mod MOD,
    d: (s.d + s.c * 7) mod MOD,
    e: (s.e * 9 + s.d) mod MOD,
    f: (s.f + s.e * 11) mod MOD)

var s = State(a: 1, b: 2, c: 3, d: 4, e: 5, f: 6)
for _ in 0 ..< N:
  s = step(s)
echo "RESULT=", (s.a + s.b + s.c + s.d + s.e + s.f) mod MOD
