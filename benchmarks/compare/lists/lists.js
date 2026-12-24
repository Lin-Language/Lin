// lists.js — everyday list and iteration operations over numbers, strings and records,
// and in-place edits of lists.
// Prints "RESULT=<int>". See lists.lin for the definition. All intermediates are < 2^53.
const REPS = 570;
const SHORTS = 1000;
const NUMBERS = 5000;
const WORDS = 2000;
const ROUNDS = 88;
const PARTICLES = 50000;
const PRODUCTS = 20000;
const SHORT_RECORDS = 1000;
const EDIT_REPS = 100;
const EDITS = 4;
const SORTED = 1000;
const QUEUE = 3000;
const SYLLABLES = ["ka", "lo", "mi", "ne", "ru", "sa", "ti", "vo"];

let state = 4321;
const draw = (bound) => {
  state = (state * 16807) % 2147483647;
  return state % bound;
};
const word = () => {
  const a = SYLLABLES[draw(8)];
  const b = SYLLABLES[draw(8)];
  const c = SYLLABLES[draw(8)];
  return a + b + c;
};
const mix = (h, v) => (h * 31 + v) % 1000000007;
const add = (a, b) => a + b;
const sum = (xs) => xs.reduce(add, 0);
const minOf = (xs) => xs.reduce((a, b) => (b < a ? b : a));
const maxOf = (xs) => xs.reduce((a, b) => (b > a ? b : a));

// Short lists

const shortChain = (xs, salt) =>
  xs.map((x) => x * 3 + salt).filter((x) => x % 4 !== 0).reduce(add, 0);

const shortSearch = (xs, salt) => {
  const anyLow = xs.some((x) => (x + salt) % 1000 < 100) ? 1 : 0;
  const allLow = xs.every((x) => (x + salt) % 1000 < 900) ? 1 : 0;
  const first = xs.find((x) => (x + salt) % 7 === 0) ?? 1000;
  return anyLow + allLow * 2 + first * 4;
};

const shortIndexed = (xs, salt) =>
  sum(xs.filter((x) => (x + salt) % 2 === 0).map((x, i) => x * (i + 1)));

const shortRotate = (xs, salt) => {
  const cut = salt % xs.length;
  const rotated = xs.slice(cut).concat(xs.slice(0, cut)).reverse();
  let acc = 0;
  rotated.forEach((x, i) => {
    acc += x * (i + 1);
  });
  return acc;
};

const shortLookup = (xs, salt) => {
  const present = xs.indexOf(xs[salt % xs.length]);
  const absent = xs.includes(salt) ? 100 : 0;
  return present + absent;
};

const shortStats = (xs, salt) => {
  const part = xs.slice(salt % 4);
  return minOf(part) + maxOf(part) * 1000 + sum(part);
};

const shortZip = (xs, salt) => {
  const back = xs.toReversed();
  return sum(xs.map((x, i) => (x * back[i] + salt) % 1000));
};

// Medium number lists

const refresh = (base, salt) => base.map((b, i) => (b * 7 + salt + i) % 10000);

const chain = (xs, salt) =>
  xs.map((x) => x + salt).filter((x) => x % 3 === 0).reduce((acc, x) => (acc + x) % 1000003, 0);

const filterIndexed = (xs, salt) =>
  sum(xs.filter((x) => (x + salt) % 5 < 3).map((x, i) => (x + i) % 1000));

const forIndexed = (xs, salt) => {
  let acc = 0;
  xs.forEach((x, i) => {
    acc = (acc + x * ((i % 7) + 1) + salt) % 1000003;
  });
  return acc;
};

const search = (xs, salt) => {
  let acc = 0;
  for (let k = 0; k < 8; k++) {
    const stop = (salt * 37 + k * 631) % xs.length;
    const value = xs.find((x, i) => i >= stop && x % 2 === 0) ?? 0;
    const anyBig = xs.some((x) => x > 9990 - k * 10) ? 1 : 0;
    const allSmall = xs.every((x) => x < 9000 + salt + k * 100) ? 1 : 0;
    acc += value + anyBig * 3 + allSmall * 5;
  }
  const none = xs.some((x) => x < 0) ? 1 : 0;
  const all = xs.every((x) => x >= 0) ? 1 : 0;
  return acc + none * 7 + all * 11;
};

const stats = (xs) => sum(xs) + minOf(xs) * 3 + maxOf(xs) * 5;

const sortNumbers = (xs, salt) => {
  const sorted = xs
    .slice(salt % 100, (salt % 100) + 1000)
    .sort((a, b) => ((a * 13 + salt) % 10007) - ((b * 13 + salt) % 10007));
  return sorted[0] + sorted[500] * 3 + sorted[999] * 7;
};

const distinctNumbers = (xs, salt) => {
  const distinct = [...new Set(xs.map((x) => x % (500 + salt)))];
  return distinct.length * 10000 + distinct[distinct.length - 1];
};

const zipNumbers = (a, b) => sum(a.map((p, i) => (p + b[i] * 3) % 1000));

const windows = (xs, salt) => {
  const length = 1000 + (salt % 100);
  let sliding = 0;
  for (let i = 0; i + 8 <= length; i++) sliding += xs[i] + xs[i + 7] * 3;
  const size = 8 + (salt % 9);
  let chunked = 0;
  for (let start = 0; start < xs.length; start += size) {
    chunked += sum(xs.slice(start, start + size)) % 1000;
  }
  return sliding + chunked;
};

const rearrange = (a, b, salt) => {
  const cut = (salt * 4) % a.length;
  const joined = a.slice(cut).concat(b.slice(0, cut));
  const back = joined.toReversed();
  const middle = back.slice(1000, 3000);
  return middle[salt] + back[0] * 3 + joined.length * 7;
};

const lookup = (xs, salt) => {
  let acc = 0;
  for (let k = 0; k < 16; k++) {
    const target = k % 2 === 0 ? xs[(salt * 53 + k * 311) % xs.length] : 10000 + k;
    acc += xs.indexOf(target) + 1;
  }
  return acc;
};

// Strings

const joinWords = (ws, salt) => {
  const line = ws.filter((w, i) => (i + salt) % 3 !== 0).map((w) => `${w}-${salt}`).join(",");
  return line.length * 100 + line.charCodeAt((salt * 7) % line.length);
};

const sortWords = (ws, salt) => {
  const sorted = [...new Set(ws.slice(salt, salt + 500))].sort();
  return (
    sorted.length * 1000 +
    sorted[salt % sorted.length].charCodeAt(0) +
    sorted[sorted.length - 1].charCodeAt(2)
  );
};

const searchWords = (ws, salt) => {
  let acc = 0;
  for (let k = 0; k < 8; k++) {
    const target = ws[(salt * 29 + k * 233) % ws.length];
    const prefix = String(target.charCodeAt(0) % 10);
    acc += ws.indexOf(target);
    const found = ws.find((w, i) => i > k * 200 && w.startsWith(SYLLABLES[(salt + k) % 8]));
    const size = found === undefined ? 0 : found.length;
    const digits = ws.some((w) => w.includes(prefix)) ? 1 : 0;
    const long = ws.every((w) => w.length === 6) ? 1 : 0;
    acc += size + digits * 3 + long * 5;
  }
  return acc;
};

const expandWords = (ws, salt) => {
  const expanded = ws.flatMap((w, i) => ((i + salt) % 4 === 0 ? [w, `${w}s`] : [w]));
  return expanded.reduce((acc, w, i) => (acc + w.length * ((i % 5) + 1)) % 1000003, 0);
};

// Records

const buildParticles = (rows, salt) =>
  rows.map((p, i) => ({
    id: i,
    x: (p.x + salt) % 10000,
    y: p.y,
    weight: p.weight,
    score: 0,
    alive: (i + salt) % 7 !== 0,
  }));

const sumX = (rows, salt) => rows.reduce((acc, p) => (acc + p.x) % 1000003, salt);

const weighted = (rows, salt) =>
  rows.reduce((acc, p) => (p.alive ? (acc + p.x * p.weight + p.y + salt) % 1000003 : acc), 0);

const extremes = (rows, salt) => {
  const lowKey = (p) => ((p.x + salt) % 10000) * 100000 + p.id;
  const highKey = (p) => p.weight * 100000 + p.id;
  const low = rows.reduce((a, b) => (lowKey(b) < lowKey(a) ? b : a));
  const high = rows.reduce((a, b) => (highKey(b) > highKey(a) ? b : a));
  return low.id + high.id * 3;
};

const totalWeight = (rows) => sum(rows.map((p) => p.weight)) + rows.length;

const selected = (rows, salt) => totalWeight(rows.filter((p) => p.alive && p.x > salt * 5));

const searchParticles = (rows, salt) => {
  let acc = 0;
  for (let k = 0; k < 4; k++) {
    const wanted = (salt * 41 + k * 12503) % rows.length;
    const found = rows.find((p) => p.id === wanted);
    const x = found === undefined ? 0 : found.x;
    const heavy = rows.some((p) => p.weight > 98 && p.x > 9000 + k * 200 + (salt % 100)) ? 1 : 0;
    const inRange = rows.every((p) => p.x < 9999 - k && p.weight > 0) ? 1 : 0;
    acc += x + heavy * 3 + inRange * 5;
  }
  return acc;
};

const sortParticles = (rows, salt) => {
  const off = (salt * 7) % (rows.length - 2000);
  const sorted = rows.slice(off, off + 2000).sort((a, b) => a.x * 100000 + a.id - (b.x * 100000 + b.id));
  return sorted.slice(0, 50).reduce((acc, p, i) => (acc + p.id * (i + 1)) % 1000003, 0);
};

const moved = (rows, salt) => {
  const swapped = rows.slice(0, 5000).map((p) => ({
    id: p.id,
    x: p.y,
    y: p.x,
    weight: p.weight + (salt % 10),
    score: p.score,
    alive: !p.alive,
  }));
  return weighted(swapped, salt);
};

const split = (rows, salt) => {
  const parts = rows.slice(0, 5000).flatMap((p) =>
    p.alive
      ? [p, { id: p.id, x: Math.trunc(p.x / 2), y: p.y, weight: 1, score: salt, alive: false }]
      : [],
  );
  return sumX(parts, salt) + parts.length;
};

const shortRecords = (lists, salt) =>
  lists.reduce((total, rows) => {
    const xw = sum(rows.map((p) => p.x + p.weight));
    const hit = rows.find((p) => (p.x + salt) % 5 === 0);
    const id = hit === undefined ? 1 : hit.id;
    const kept = rows.filter((p) => p.alive).length;
    return (total + xw + id + kept * 7) % 1000003;
  }, 0);

const update = (rows, salt) => {
  for (const p of rows) p.score = (p.score + p.x + salt) % 100000;
};

const sumScore = (rows) => rows.reduce((acc, p) => (acc + p.score) % 1000003, 0);

const stockValue = (rows, salt) =>
  rows.reduce((acc, p) => (acc + p.price * p.stock + salt) % 1000003, 0);

const searchProducts = (rows, salt) => {
  const wanted = rows[(salt * 17) % rows.length].name;
  const found = rows.find((p) => p.name === wanted);
  const id = found === undefined ? 0 : found.id;
  const cheap = rows.some((p) => p.price < salt % 3) ? 1 : 0;
  const named = rows.every((p) => p.name.length === 6) ? 1 : 0;
  return id + cheap * 3 + named * 5;
};

const byCategory = (rows, salt) => {
  let acc = 0;
  for (const group of Map.groupBy(rows, (p) => p.category).values()) {
    acc += group.length + (stockValue(group, salt) % 10007);
  }
  return acc;
};

const labels = (rows, salt) => {
  const text = rows
    .filter((p, i) => (i + salt) % 20 === 0)
    .map((p, i) => `${i}:${p.name}`)
    .join(";");
  return text.length * 100 + text.charCodeAt(salt % text.length);
};

// Stacks, edits by index and queues

const brackets = (xs, salt) => {
  const open = [];
  let matched = 0;
  let unmatched = 0;
  for (const x of xs) {
    const token = (x + salt) % 6;
    if (token < 3) open.push(token);
    else if (open.pop() === token - 3) matched++;
    else unmatched++;
  }
  return matched * 10000 + open.length * 100 + unmatched;
};

const undo = (xs, salt) => {
  const history = [];
  let total = 0;
  for (const x of xs) {
    if ((x + salt) % 4 === 0) {
      const last = history.pop();
      if (last !== undefined) total -= last;
    } else {
      history.push(x);
      total += x;
    }
  }
  const top = history.pop() ?? 0;
  return (total + top * 7 + history.length) % 1000003;
};

// Removes and reinserts EDITS items by index, then drops one.
const editList = (work, salt, bump) => {
  for (let k = 0; k < EDITS; k++) {
    const [item] = work.splice((salt + k * 5) % work.length, 1);
    work.splice((salt * 3 + k * 7) % work.length, 0, bump(item, k));
  }
  work.splice(salt % work.length, 1);
  return work;
};

const same = (item) => item;

const editNumbers = (xs, salt) => {
  const work = editList(xs.slice(), salt, (item, k) => item + k);
  return work[0] + work[salt % work.length] * 3 + work[work.length >> 1] * 7;
};

const editWords = (ws, salt) => {
  const work = editList(ws.slice(), salt, same);
  return (
    work[0].charCodeAt(1) +
    work[salt % work.length].charCodeAt(3) * 128 +
    work[work.length >> 1].charCodeAt(5) * 16384
  );
};

const editParticles = (rows, salt) => {
  const work = editList(rows.slice(), salt, same);
  const at = salt % work.length;
  return (work[0].id + work[at].x * 3 + work[work.length >> 1].id * 7) % 1000003;
};

const lowerBound = (xs, item) => {
  let lo = 0;
  let hi = xs.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (xs[mid] < item) lo = mid + 1;
    else hi = mid;
  }
  return lo;
};

const sortedInsert = (xs, salt) => {
  const sorted = [];
  for (let i = 0; i < SORTED; i++) {
    const item = (xs[i] * 7 + salt + i) % 10000;
    sorted.splice(lowerBound(sorted, item), 0, item);
  }
  return sorted[0] + sorted[SORTED / 2] * 3 + sorted[salt % SORTED] * 7 + sorted[SORTED - 1] * 11;
};

const drain = (xs, salt) => {
  const queue = xs.slice(salt, salt + QUEUE);
  let acc = 0;
  for (let i = 0; i < QUEUE; i++) {
    const item = queue.shift();
    acc = (acc + item * ((i % 7) + 1)) % 1000003;
  }
  return acc;
};

const shorts = Array.from({ length: SHORTS }, () => {
  const n = 8 + draw(9);
  return Array.from({ length: n }, () => draw(1000));
});
const numbers = Array.from({ length: NUMBERS }, () => draw(10000));
const words = Array.from({ length: WORDS }, word);
const particles = Array.from({ length: PARTICLES }, (_, i) => {
  const x = draw(10000);
  const y = draw(10000);
  const weight = draw(100) + 1;
  const alive = draw(8) !== 0;
  return { id: i, x, y, weight, score: 0, alive };
});
const particlesByY = particles.toSorted((a, b) => a.y * 100000 + a.id - (b.y * 100000 + b.id));
const shortParticles = Array.from({ length: SHORT_RECORDS }, (_, g) =>
  particlesByY.slice(g * 37, g * 37 + 8 + (g % 9)),
);
const products = Array.from({ length: PRODUCTS }, (_, i) => {
  const name = word();
  const category = `c${draw(32)}`;
  const price = draw(10000);
  const stock = draw(100);
  return { id: i, name, category, price, stock };
});
const productsByPrice = products.toSorted((a, b) => a.price * 100000 + a.id - (b.price * 100000 + b.id));

let check = 0;
const folds = [shortChain, shortSearch, shortIndexed, shortRotate, shortLookup, shortStats, shortZip];
for (let r = 0; r < REPS; r++) {
  const salt = draw(1000);

  for (const f of folds) check = shorts.reduce((h, xs) => mix(h, f(xs, salt)), check);
  check = mix(check, sum(shorts.flatMap((xs) => xs.slice(0, 3)).map((x) => x + salt)));

  const fresh = refresh(numbers, salt);
  check = mix(check, chain(fresh, salt));
  check = mix(check, filterIndexed(fresh, salt));
  check = mix(check, forIndexed(fresh, salt));
  check = mix(check, search(fresh, salt));
  check = mix(check, stats(fresh));
  check = mix(check, sortNumbers(fresh, salt));
  check = mix(check, distinctNumbers(fresh, salt));
  check = mix(check, zipNumbers(fresh, numbers));
  check = mix(check, windows(fresh, salt));
  check = mix(check, rearrange(fresh, numbers, salt));
  check = mix(check, lookup(fresh, salt));

  check = mix(check, joinWords(words, salt));
  check = mix(check, sortWords(words, salt));
  check = mix(check, searchWords(words, salt));
  check = mix(check, expandWords(words, salt));
}

for (let r = 0; r < ROUNDS; r++) {
  const salt = draw(1000);

  const built = buildParticles(particles, salt);
  check = mix(check, sumX(built, salt));
  check = mix(check, sumX(particles, salt));
  check = mix(check, sumX(particlesByY, salt));
  check = mix(check, weighted(particles, salt));
  check = mix(check, weighted(particlesByY, salt));
  check = mix(check, extremes(particles, salt));
  check = mix(check, selected(particles, salt));
  check = mix(check, selected(particlesByY, salt));
  check = mix(check, searchParticles(particles, salt));
  check = mix(check, sortParticles(particles, salt));
  check = mix(check, moved(particles, salt));
  check = mix(check, split(particlesByY, salt));
  check = mix(check, shortRecords(shortParticles, salt));
  update(particles, salt);
  check = mix(check, sumScore(particles));

  check = mix(check, stockValue(products, salt));
  check = mix(check, stockValue(productsByPrice, salt));
  check = mix(check, searchProducts(productsByPrice, salt));
  check = mix(check, byCategory(products, salt));
  check = mix(check, labels(productsByPrice, salt));
}

const shortWords = Array.from({ length: SHORTS }, (_, g) => words.slice(g, g + 8 + (g % 9)));
for (let r = 0; r < EDIT_REPS; r++) {
  const salt = draw(1000);

  check = shorts.reduce((h, xs) => mix(h, brackets(xs, salt)), check);
  check = mix(check, undo(numbers, salt));
  check = shorts.reduce((h, xs) => mix(h, editNumbers(xs, salt)), check);
  check = shortWords.reduce((h, ws) => mix(h, editWords(ws, salt)), check);
  check = shortParticles.reduce((h, rows) => mix(h, editParticles(rows, salt)), check);
  check = mix(check, sortedInsert(numbers, salt));
  check = mix(check, drain(numbers, salt));
}

console.log(`RESULT=${check}`);
