// optres.js — optional values as `number | null` and results as `number | Error
// object`, returned from small functions, forwarded through a second function and
// tested on every iteration. Prints "RESULT=<int>". See optres.lin for the
// definition. The result (~1.7e16) exceeds 2^53, so the final combination is done in BigInt
// (each running sum is < 2^53).
'use strict';

const EVENTS = 150000000;
const M = 1000003;

const DIV_ZERO = { type: 'error', message: 'division by zero' };

function halve(x) {
  return x % 2 === 0 ? x / 2 : null;
}

function divide(a, b) {
  return b === 0 ? DIV_ZERO : Math.trunc(a / b);
}

function addOne(v) {
  return typeof v === 'number' ? v + 1 : v;
}

function main() {
  let state = 99;
  let sumA = 0;
  let sumB = 0;
  let misses = 0;
  let errs = 0;

  for (let e = 0; e < EVENTS; e++) {
    state = (state * 16807) % 2147483647;
    const x = state % M;
    const first = halve(x);
    const second = first !== null ? halve(first) : null;
    if (second !== null) sumA += second;
    else misses += 1;
    const r = addOne(divide(x, x % 7));
    if (typeof r === 'number') sumB += r;
    else errs += 1;
  }

  console.log(
    `RESULT=${BigInt(sumA) + BigInt(sumB) + BigInt(misses) * 1000003n + BigInt(errs) * 1000000007n}`,
  );
}

main();
