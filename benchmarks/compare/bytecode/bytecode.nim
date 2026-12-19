# bytecode.nim — stack-machine VM over a seq of a tagged-union instruction object,
# matched once per executed instruction. Prints "RESULT=<int>".
# See bytecode.lin for the program and the RESULT definition.
const N = 80_000_000

type
  Op = enum opPush, opLoad, opStore, opAdd, opSub, opMul, opModC, opJnz, opHalt
  Ins = object
    case op: Op
    of opPush: val: int
    of opLoad, opStore: slot: int
    of opModC: m: int
    of opJnz: target: int
    else: discard

proc main() =
  let program = @[
    Ins(op: opPush, val: N),
    Ins(op: opStore, slot: 0),
    Ins(op: opPush, val: 0),
    Ins(op: opStore, slot: 1),
    Ins(op: opLoad, slot: 1),
    Ins(op: opLoad, slot: 0),
    Ins(op: opLoad, slot: 0),
    Ins(op: opMul),
    Ins(op: opAdd),
    Ins(op: opPush, val: 7),
    Ins(op: opAdd),
    Ins(op: opModC, m: 1000003),
    Ins(op: opStore, slot: 1),
    Ins(op: opLoad, slot: 0),
    Ins(op: opPush, val: 1),
    Ins(op: opSub),
    Ins(op: opStore, slot: 0),
    Ins(op: opLoad, slot: 0),
    Ins(op: opJnz, target: 4),
    Ins(op: opHalt),
  ]

  var stack: array[16, int]
  var locals: array[4, int]
  var pc = 0
  var sp = 0
  var steps = 0
  var running = true

  while running:
    let ins = addr program[pc]
    inc pc
    inc steps
    case ins.op
    of opPush:
      stack[sp] = ins.val
      inc sp
    of opLoad:
      stack[sp] = locals[ins.slot]
      inc sp
    of opStore:
      dec sp
      locals[ins.slot] = stack[sp]
    of opAdd:
      dec sp
      stack[sp - 1] += stack[sp]
    of opSub:
      dec sp
      stack[sp - 1] -= stack[sp]
    of opMul:
      dec sp
      stack[sp - 1] *= stack[sp]
    of opModC:
      stack[sp - 1] = stack[sp - 1] mod ins.m
    of opJnz:
      dec sp
      if stack[sp] > 0:
        pc = ins.target
    of opHalt:
      running = false

  echo "RESULT=", locals[1] * 1000000007 + steps

main()
