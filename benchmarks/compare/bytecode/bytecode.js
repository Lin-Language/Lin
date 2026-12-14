// bytecode.js — stack-machine VM over an array of tagged instruction objects,
// switched on `op` once per executed instruction. Prints "RESULT=<int>".
// See bytecode.lin for the program and the RESULT definition. The largest value is
// i*i = 2.25e12 and the result is acc*1000000007 + steps < 1.1e15 (< 2^53): exact.
'use strict';

const N = 80000000;

function main() {
  const program = [
    { op: 'push', arg: N },
    { op: 'store', slot: 0 },
    { op: 'push', arg: 0 },
    { op: 'store', slot: 1 },
    { op: 'load', slot: 1 },
    { op: 'load', slot: 0 },
    { op: 'load', slot: 0 },
    { op: 'mul' },
    { op: 'add' },
    { op: 'push', arg: 7 },
    { op: 'add' },
    { op: 'mod', arg: 1000003 },
    { op: 'store', slot: 1 },
    { op: 'load', slot: 0 },
    { op: 'push', arg: 1 },
    { op: 'sub' },
    { op: 'store', slot: 0 },
    { op: 'load', slot: 0 },
    { op: 'jnz', target: 4 },
    { op: 'halt' },
  ];

  const stack = new Array(16).fill(0);
  const locals = new Array(4).fill(0);
  let pc = 0;
  let sp = 0;
  let steps = 0;
  let running = true;

  while (running) {
    const ins = program[pc];
    pc += 1;
    steps += 1;
    switch (ins.op) {
      case 'push':
        stack[sp] = ins.arg;
        sp += 1;
        break;
      case 'load':
        stack[sp] = locals[ins.slot];
        sp += 1;
        break;
      case 'store':
        sp -= 1;
        locals[ins.slot] = stack[sp];
        break;
      case 'add':
        sp -= 1;
        stack[sp - 1] = stack[sp - 1] + stack[sp];
        break;
      case 'sub':
        sp -= 1;
        stack[sp - 1] = stack[sp - 1] - stack[sp];
        break;
      case 'mul':
        sp -= 1;
        stack[sp - 1] = stack[sp - 1] * stack[sp];
        break;
      case 'mod':
        stack[sp - 1] = stack[sp - 1] % ins.arg;
        break;
      case 'jnz':
        sp -= 1;
        if (stack[sp] > 0) pc = ins.target;
        break;
      case 'halt':
        running = false;
        break;
    }
  }

  console.log(`RESULT=${locals[1] * 1000000007 + steps}`);
}

main();
