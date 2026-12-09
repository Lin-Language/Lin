// pipeline.js — range -> map -> filter -> reduce, materializing each stage via
// Array methods (no lazy fusion). The reduced sum (~5.3e15 over all reps) is < 2^53 so it is
// exact in a Number; printed as an integer. Prints "RESULT=<int>".
'use strict';

const N = 20000000;
const REPS = 40;

function main() {
  let total = 0;
  for (let r = 0; r < REPS; r++) {
    const a = new Array(N);
    for (let i = 0; i < N; i++) a[i] = r + i;
    const b = a.map((x) => x * 2);
    const c = b.filter((x) => x % 3 === 0);
    for (const x of c) total += x;
  }
  console.log(`RESULT=${total}`);
}

main();
