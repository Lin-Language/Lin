// closures.js — closure-heavy event pipeline: capturing closures stored in objects
// inside an array, folded by a user-defined higher-order function and composed into
// one nested closure. Prints "RESULT=<int>". See closures.lin for the definition.
// Every intermediate is < 2^53 (x < 1000003, so x*x + k < 1.1e12): exact in a Number.
'use strict';

const EVENTS = 1500000;
const HANDLERS = 16;
const M = 1000003;

function makeHandler(kind, k) {
  let run;
  if (kind === 0) run = (x) => (x + k) % M;
  else if (kind === 1) run = (x) => (x * (k + 1)) % M;
  else if (kind === 2) run = (x) => (x % 2 === 0 ? x / 2 : (3 * x + k) % M);
  else run = (x) => (x * x + k) % M;
  return { kind, run };
}

function applyAll(handlers, x) {
  return handlers.reduce((acc, h) => h.run(acc), x);
}

function compose(f, g) {
  return (x) => f(g(x));
}

function main() {
  const handlers = [];
  for (let i = 0; i < HANDLERS; i++) handlers.push(makeHandler(i % 4, i + 1));

  const chain = handlers.reduce((acc, h) => compose(acc, h.run), (x) => x);

  let state = 7;
  let total = 0;
  for (let e = 0; e < EVENTS; e++) {
    state = (state * 16807) % 2147483647;
    const x = state % M;
    total += applyAll(handlers, x) + chain(x);
  }
  console.log(`RESULT=${total}`);
}

main();
