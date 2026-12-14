// analytics.js — record-array analytics: filter-partition, sort, slice, group-by and
// min-by over an array of row objects, each stage materialising a new array or Map.
// Prints "RESULT=<int>". See analytics.lin for the definition. All keys and sums are
// < 2^53 (price*100000 + id < 1.1e10), so Numbers are exact.
'use strict';

const ROWS = 60000;
const ROUNDS = 600;
const TOP = 500;

const next = (s) => (s * 16807) % 2147483647;

function main() {
  const rows = [];
  let state = 2024;
  for (let i = 0; i < ROWS; i++) {
    const s1 = next(state);
    const s2 = next(s1);
    const s3 = next(s2);
    const s4 = next(s3);
    state = s4;
    rows.push({
      id: i,
      region: `r${s1 % 16}`,
      qty: (s2 % 50) + 1,
      price: (s3 % 100000) + 100,
      score: s4 % 100,
    });
  }

  let total = 0;
  for (let r = 0; r < ROUNDS; r++) {
    const t = (r * 7) % 100;
    const hi = [];
    const lo = [];
    for (const row of rows) (row.score >= t ? hi : lo).push(row);

    const top = [...hi]
      .sort((a, b) => a.price * 100000 + a.id - (b.price * 100000 + b.id))
      .slice(0, TOP);
    const topSum = top.reduce((acc, row) => acc + row.qty * row.price, 0);

    const groups = new Map();
    for (const row of lo) {
      const g = groups.get(row.region);
      if (g === undefined) groups.set(row.region, [row]);
      else g.push(row);
    }
    let groupAcc = 0;
    for (const g of groups.values()) {
      let cheapest = g[0];
      for (const row of g) if (row.price < cheapest.price) cheapest = row;
      groupAcc += g.length * 31 + cheapest.price;
    }

    let best = hi[0];
    for (const row of hi) {
      if (row.qty * 100000 + row.id < best.qty * 100000 + best.id) best = row;
    }
    total += topSum + groupAcc + best.id;
  }

  console.log(`RESULT=${total}`);
}

main();
