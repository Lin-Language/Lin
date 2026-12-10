// csvparse.js — string processing: build a CSV document with template strings and
// join, split it into lines and fields, parse integers, scan a field with charCodeAt
// and build output strings. Prints "RESULT=<int>". See csvparse.lin for the
// definition. Every intermediate is < 2^53 (h*31 < 3.2e10), so Numbers are exact.
'use strict';

const ROWS = 20000;
const ROUNDS = 300;
const P = 1000000007;

const next = (s) => (s * 16807) % 2147483647;

function main() {
  let state = 31;
  let total = 0;

  for (let r = 0; r < ROUNDS; r++) {
    const lines = [];
    for (let i = 0; i < ROWS; i++) {
      const s1 = next(state);
      const s2 = next(s1);
      const s3 = next(s2);
      state = s3;
      lines.push(`${i},item${s1 % 1000},${s2 % 97},${s3 % 10007}`);
    }
    const text = lines.join('\n');

    for (const line of text.split('\n')) {
      const f = line.split(',');
      const id = parseInt(f[0], 10);
      const name = f[1];
      const qp = parseInt(f[2], 10) * parseInt(f[3], 10);
      let h = 0;
      for (let k = 0; k < name.length; k++) h = (h * 31 + name.charCodeAt(k)) % P;
      const out = `${name}:${qp}`;
      total = (total + h + qp + 3 * out.length + id) % P;
    }
  }

  console.log(`RESULT=${total}`);
}

main();
