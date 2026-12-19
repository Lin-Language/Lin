# binarytrees.nim — allocation churn (Computer Language Benchmarks Game
# "binary-trees"). Bottom-up allocate many short-lived 2-pointer tree nodes (each
# child a heap ref), traverse each to a node count, and let ORC reclaim them.
# Prints exactly one stdout line "RESULT=<int>".
#
# RESULT = stretchCheck + (sum of all iteration checks) + longLivedCheck.
# Parameters (identical across all languages): MIN_DEPTH=4, MAX_DEPTH=19.
const
  MIN_DEPTH = 4
  MAX_DEPTH = 19

type Tree = ref object
  l, r: Tree

proc make(d: int): Tree =
  if d == 0:
    Tree()
  else:
    Tree(l: make(d - 1), r: make(d - 1))

proc check(t: Tree): int =
  if t.l == nil: 1
  else: 1 + check(t.l) + check(t.r)

proc main() =
  let maxDepth = max(MAX_DEPTH, MIN_DEPTH + 2)
  let stretchCheck = check(make(maxDepth + 1))
  let longLived = make(maxDepth)

  var total = stretchCheck
  var depth = MIN_DEPTH
  while depth <= maxDepth:
    let iterations = 1 shl (maxDepth - depth + MIN_DEPTH)
    var s = 0
    for _ in 0 ..< iterations:
      s += check(make(depth))
    total += s
    depth += 2

  total += check(longLived)
  echo "RESULT=", total

main()
