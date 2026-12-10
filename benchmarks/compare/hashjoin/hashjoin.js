// hashjoin.js — hash-map heavy: join an event stream against a customer table using
// integer-keyed and string-keyed Maps with read-modify-write updates.
// Prints "RESULT=<int>". See hashjoin.lin for the definition. All sums are < 2^53.
'use strict';

const CUSTOMERS = 60000;
const EVENTS = 32000000;

const next = (s) => (s * 16807) % 2147483647;

function main() {
  const customers = new Map();
  for (let i = 0; i < CUSTOMERS; i++) customers.set(i * 5 + 1, i % 16);

  const totals = new Map();
  const misses = new Map();
  let state = 5;

  for (let e = 0; e < EVENTS; e++) {
    state = next(state);
    const id = state % 300000;
    const amount = Math.floor(state / 1000) % 1000;
    if (customers.has(id)) {
      const key = `c${id}`;
      const cur = totals.get(key);
      totals.set(key, cur === undefined ? amount : cur + amount);
    } else {
      const bucket = id % 1024;
      const cur = misses.get(bucket);
      misses.set(bucket, cur === undefined ? 1 : cur + 1);
    }
  }

  let result = 0;
  for (let i = 0; i < CUSTOMERS; i++) {
    const id = i * 5 + 1;
    const t = totals.get(`c${id}`);
    if (t !== undefined) result += t * (customers.get(id) + 1);
  }
  for (let b = 0; b < 1024; b++) {
    const m = misses.get(b);
    if (m !== undefined) result += m * (b + 1);
  }

  console.log(`RESULT=${result}`);
}

main();
