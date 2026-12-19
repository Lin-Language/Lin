# interp.nim — arithmetic expression interpreter (tokenize -> recursive-descent
# parse -> tree-walking eval) over 8 fixed expressions, REPS times. Faithful port
# of the Lin/calc algorithm: same grammar, same AST shape, truncating integer
# division. Prints exactly one stdout line "RESULT=<int>".
#
# Parameters (identical across all languages): REPS=600000 over 8 fixed exprs.
import std/parseutils

const REPS = 600000

const EXPRS = [
  "2 + 3 * 4",
  "(2 + 3) * 4",
  "100 / 5 / 2",
  "2 * (3 + (4 - 1)) * 2",
  "1 + 2 + 3 + 4 + 5 + 6",
  "((8 - 2) * (4 + 1)) / 3",
  "9 * 9 - 8 * 7 + 6",
  "1000 - 7 * (11 + 13) / 2",
]

type
  TokKind = enum tkNum, tkOp, tkLParen, tkRParen
  Tok = object
    case kind: TokKind
    of tkNum: num: int
    of tkOp: op: char
    else: discard

  Ast = ref object
    case isNum: bool
    of true: num: int
    of false:
      op: char
      l, r: Ast

proc tokenize(src: string): seq[Tok] =
  let n = src.len
  var i = 0
  while i < n:
    let c = src[i]
    if c == ' ' or c == '\t' or c == '\n' or c == '\r':
      inc i
    elif c in {'0' .. '9'}:
      var v: int
      i += parseInt(src, v, i)
      result.add(Tok(kind: tkNum, num: v))
    elif c == '(':
      result.add(Tok(kind: tkLParen))
      inc i
    elif c == ')':
      result.add(Tok(kind: tkRParen))
      inc i
    else:
      result.add(Tok(kind: tkOp, op: c))
      inc i

proc parseExpr(toks: openArray[Tok], pos: var int): Ast

proc parseFactor(toks: openArray[Tok], pos: var int): Ast =
  if pos < toks.len and toks[pos].kind == tkNum:
    result = Ast(isNum: true, num: toks[pos].num)
    inc pos
  else:
    inc pos
    result = parseExpr(toks, pos)
    inc pos

proc parseTerm(toks: openArray[Tok], pos: var int): Ast =
  result = parseFactor(toks, pos)
  while pos < toks.len and toks[pos].kind == tkOp and
      (toks[pos].op == '*' or toks[pos].op == '/'):
    let op = toks[pos].op
    inc pos
    let right = parseFactor(toks, pos)
    result = Ast(isNum: false, op: op, l: result, r: right)

proc parseExpr(toks: openArray[Tok], pos: var int): Ast =
  result = parseTerm(toks, pos)
  while pos < toks.len and toks[pos].kind == tkOp and
      (toks[pos].op == '+' or toks[pos].op == '-'):
    let op = toks[pos].op
    inc pos
    let right = parseTerm(toks, pos)
    result = Ast(isNum: false, op: op, l: result, r: right)

proc evalNode(node: Ast): int =
  if node.isNum:
    node.num
  else:
    let a = evalNode(node.l)
    let b = evalNode(node.r)
    case node.op
    of '+': a + b
    of '-': a - b
    of '*': a * b
    else: a div b

proc eval1(src: string): int =
  let toks = tokenize(src)
  var pos = 0
  evalNode(parseExpr(toks, pos))

proc main() =
  var total = 0
  for _ in 0 ..< REPS:
    for e in EXPRS:
      total += eval1(e)
  echo "RESULT=", total

main()
