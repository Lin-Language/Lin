// lists.rs — everyday list and iteration operations over numbers, strings and records,
// and in-place edits of lists.
// Prints "RESULT=<int>". See lists.lin for the definition.
use std::collections::{HashMap, HashSet};

const REPS: i32 = 570;
const SHORTS: i32 = 1000;
const NUMBERS: i32 = 5000;
const WORDS: i32 = 2000;
const ROUNDS: i32 = 88;
const PARTICLES: i32 = 50000;
const PRODUCTS: i32 = 20000;
const SHORT_RECORDS: usize = 1000;
const EDIT_REPS: i32 = 100;
const EDITS: usize = 4;
const SORTED: usize = 1000;
const QUEUE: usize = 3000;
const SYLLABLES: [&str; 8] = ["ka", "lo", "mi", "ne", "ru", "sa", "ti", "vo"];

#[derive(Clone, Copy)]
struct Particle {
    id: i32,
    x: i32,
    y: i32,
    weight: i32,
    score: i32,
    alive: bool,
}

#[derive(Clone)]
struct Product {
    id: i32,
    name: String,
    category: String,
    price: i32,
    stock: i32,
}

struct Rng(i64);

impl Rng {
    fn draw(&mut self, bound: i32) -> i32 {
        self.0 = (self.0 * 16807) % 2147483647;
        (self.0 % bound as i64) as i32
    }

    fn word(&mut self) -> String {
        let a = SYLLABLES[self.draw(8) as usize];
        let b = SYLLABLES[self.draw(8) as usize];
        let c = SYLLABLES[self.draw(8) as usize];
        format!("{a}{b}{c}")
    }
}

fn mix(h: i64, v: i32) -> i64 {
    (h * 31 + v as i64) % 1000000007
}

fn char_code(s: &str, i: usize) -> i32 {
    s.as_bytes()[i] as i32
}

// Short lists

fn short_chain(xs: &[i32], salt: i32) -> i32 {
    xs.iter().map(|&x| x * 3 + salt).filter(|x| x % 4 != 0).sum()
}

fn short_search(xs: &[i32], salt: i32) -> i32 {
    let any_low = xs.iter().any(|&x| (x + salt) % 1000 < 100) as i32;
    let all_low = xs.iter().all(|&x| (x + salt) % 1000 < 900) as i32;
    let first = xs.iter().copied().find(|&x| (x + salt) % 7 == 0).unwrap_or(1000);
    any_low + all_low * 2 + first * 4
}

fn short_indexed(xs: &[i32], salt: i32) -> i32 {
    xs.iter()
        .filter(|&&x| (x + salt) % 2 == 0)
        .enumerate()
        .map(|(i, &x)| x * (i as i32 + 1))
        .sum()
}

fn short_rotate(xs: &[i32], salt: i32) -> i32 {
    let cut = salt as usize % xs.len();
    let mut rotated = [&xs[cut..], &xs[..cut]].concat();
    rotated.reverse();
    let mut acc = 0;
    for (i, &x) in rotated.iter().enumerate() {
        acc += x * (i as i32 + 1);
    }
    acc
}

fn index_of(xs: &[i32], target: i32) -> i32 {
    xs.iter().position(|&x| x == target).map_or(-1, |i| i as i32)
}

fn short_lookup(xs: &[i32], salt: i32) -> i32 {
    let present = index_of(xs, xs[salt as usize % xs.len()]);
    let absent = if xs.contains(&salt) { 100 } else { 0 };
    present + absent
}

fn short_stats(xs: &[i32], salt: i32) -> i32 {
    let part = &xs[salt as usize % 4..];
    part.iter().min().unwrap() + part.iter().max().unwrap() * 1000 + part.iter().sum::<i32>()
}

fn short_zip(xs: &[i32], salt: i32) -> i32 {
    xs.iter()
        .zip(xs.iter().rev())
        .map(|(&a, &b)| (a * b + salt) % 1000)
        .sum()
}

// Medium number lists

fn refresh(base: &[i32], salt: i32) -> Vec<i32> {
    (0..base.len())
        .map(|i| (base[i] * 7 + salt + i as i32) % 10000)
        .collect()
}

fn chain(xs: &[i32], salt: i32) -> i32 {
    xs.iter()
        .map(|&x| x + salt)
        .filter(|x| x % 3 == 0)
        .fold(0, |acc, x| (acc + x) % 1000003)
}

fn filter_indexed(xs: &[i32], salt: i32) -> i32 {
    xs.iter()
        .filter(|&&x| (x + salt) % 5 < 3)
        .enumerate()
        .map(|(i, &x)| (x + i as i32) % 1000)
        .sum()
}

fn for_indexed(xs: &[i32], salt: i32) -> i32 {
    let mut acc = 0;
    for (i, &x) in xs.iter().enumerate() {
        acc = (acc + x * (i as i32 % 7 + 1) + salt) % 1000003;
    }
    acc
}

fn search(xs: &[i32], salt: i32) -> i32 {
    let mut acc = 0;
    for k in 0..8 {
        let stop = (salt * 37 + k * 631) as usize % xs.len();
        let value = xs
            .iter()
            .enumerate()
            .find(|&(i, &x)| i >= stop && x % 2 == 0)
            .map_or(0, |(_, &x)| x);
        let any_big = xs.iter().any(|&x| x > 9990 - k * 10) as i32;
        let all_small = xs.iter().all(|&x| x < 9000 + salt + k * 100) as i32;
        acc += value + any_big * 3 + all_small * 5;
    }
    let none = xs.iter().any(|&x| x < 0) as i32;
    let all = xs.iter().all(|&x| x >= 0) as i32;
    acc + none * 7 + all * 11
}

fn stats(xs: &[i32]) -> i32 {
    xs.iter().sum::<i32>() + xs.iter().min().unwrap() * 3 + xs.iter().max().unwrap() * 5
}

fn sort_numbers(xs: &[i32], salt: i32) -> i32 {
    let off = salt as usize % 100;
    let mut sorted = xs[off..off + 1000].to_vec();
    sorted.sort_by_key(|&x| (x * 13 + salt) % 10007);
    sorted[0] + sorted[500] * 3 + sorted[999] * 7
}

fn unique<T: std::hash::Hash + Eq + Copy>(xs: impl Iterator<Item = T>) -> Vec<T> {
    let mut seen = HashSet::new();
    xs.filter(|&x| seen.insert(x)).collect()
}

fn distinct_numbers(xs: &[i32], salt: i32) -> i32 {
    let distinct = unique(xs.iter().map(|&x| x % (500 + salt)));
    distinct.len() as i32 * 10000 + distinct[distinct.len() - 1]
}

fn zip_numbers(a: &[i32], b: &[i32]) -> i32 {
    a.iter().zip(b).map(|(&p, &q)| (p + q * 3) % 1000).sum()
}

fn windows(xs: &[i32], salt: i32) -> i32 {
    let sliding: i32 = xs[..1000 + salt as usize % 100]
        .windows(8)
        .map(|w| w[0] + w[7] * 3)
        .sum();
    let chunked: i32 = xs
        .chunks(8 + salt as usize % 9)
        .map(|c| c.iter().sum::<i32>() % 1000)
        .sum();
    sliding + chunked
}

fn rearrange(a: &[i32], b: &[i32], salt: i32) -> i32 {
    let cut = salt as usize * 4 % a.len();
    let joined = [&a[cut..], &b[..cut]].concat();
    let back: Vec<i32> = joined.iter().rev().copied().collect();
    let middle = &back[1000..3000];
    middle[salt as usize] + back[0] * 3 + joined.len() as i32 * 7
}

fn lookup(xs: &[i32], salt: i32) -> i32 {
    let mut acc = 0;
    for k in 0..16 {
        let target = if k % 2 == 0 {
            xs[(salt * 53 + k * 311) as usize % xs.len()]
        } else {
            10000 + k
        };
        acc += index_of(xs, target) + 1;
    }
    acc
}

// Strings

fn join_words(ws: &[String], salt: i32) -> i32 {
    let line = ws
        .iter()
        .enumerate()
        .filter(|&(i, _)| (i as i32 + salt) % 3 != 0)
        .map(|(_, w)| format!("{w}-{salt}"))
        .collect::<Vec<_>>()
        .join(",");
    line.len() as i32 * 100 + char_code(&line, salt as usize * 7 % line.len())
}

fn sort_words(ws: &[String], salt: i32) -> i32 {
    let off = salt as usize;
    let mut sorted = unique(ws[off..off + 500].iter().map(String::as_str));
    sorted.sort();
    sorted.len() as i32 * 1000
        + char_code(sorted[off % sorted.len()], 0)
        + char_code(sorted[sorted.len() - 1], 2)
}

fn search_words(ws: &[String], salt: i32) -> i32 {
    let mut acc = 0;
    for k in 0..8 {
        let target = &ws[(salt * 29 + k * 233) as usize % ws.len()];
        let prefix = (char_code(target, 0) % 10).to_string();
        acc += ws.iter().position(|w| w == target).map_or(-1, |i| i as i32);
        let size = ws
            .iter()
            .enumerate()
            .find(|&(i, w)| i as i32 > k * 200 && w.starts_with(SYLLABLES[(salt + k) as usize % 8]))
            .map_or(0, |(_, w)| w.len() as i32);
        let digits = ws.iter().any(|w| w.contains(&prefix)) as i32;
        let long = ws.iter().all(|w| w.len() == 6) as i32;
        acc += size + digits * 3 + long * 5;
    }
    acc
}

fn expand_words(ws: &[String], salt: i32) -> i32 {
    let expanded: Vec<String> = ws
        .iter()
        .enumerate()
        .flat_map(|(i, w)| {
            if (i as i32 + salt) % 4 == 0 {
                vec![w.clone(), format!("{w}s")]
            } else {
                vec![w.clone()]
            }
        })
        .collect();
    expanded
        .iter()
        .enumerate()
        .fold(0, |acc, (i, w)| (acc + w.len() as i32 * (i as i32 % 5 + 1)) % 1000003)
}

// Records

fn build_particles(rows: &[Particle], salt: i32) -> Vec<Particle> {
    rows.iter()
        .enumerate()
        .map(|(i, p)| Particle {
            id: i as i32,
            x: (p.x + salt) % 10000,
            y: p.y,
            weight: p.weight,
            score: 0,
            alive: (i as i32 + salt) % 7 != 0,
        })
        .collect()
}

fn sum_x(rows: &[Particle], salt: i32) -> i32 {
    rows.iter().fold(salt, |acc, p| (acc + p.x) % 1000003)
}

fn weighted(rows: &[Particle], salt: i32) -> i32 {
    rows.iter().fold(0, |acc, p| {
        if p.alive {
            (acc + p.x * p.weight + p.y + salt) % 1000003
        } else {
            acc
        }
    })
}

fn extremes(rows: &[Particle], salt: i32) -> i32 {
    let low = rows.iter().min_by_key(|p| (p.x + salt) % 10000 * 100000 + p.id).unwrap();
    let high = rows.iter().max_by_key(|p| p.weight * 100000 + p.id).unwrap();
    low.id + high.id * 3
}

fn total_weight(rows: &[Particle]) -> i32 {
    rows.iter().map(|p| p.weight).sum::<i32>() + rows.len() as i32
}

fn selected(rows: &[Particle], salt: i32) -> i32 {
    let picked: Vec<Particle> = rows.iter().copied().filter(|p| p.alive && p.x > salt * 5).collect();
    total_weight(&picked)
}

fn search_particles(rows: &[Particle], salt: i32) -> i32 {
    let mut acc = 0;
    for k in 0..4 {
        let wanted = (salt * 41 + k * 12503) % rows.len() as i32;
        let x = rows.iter().find(|p| p.id == wanted).map_or(0, |p| p.x);
        let heavy = rows.iter().any(|p| p.weight > 98 && p.x > 9000 + k * 200 + salt % 100) as i32;
        let in_range = rows.iter().all(|p| p.x < 9999 - k && p.weight > 0) as i32;
        acc += x + heavy * 3 + in_range * 5;
    }
    acc
}

fn sort_particles(rows: &[Particle], salt: i32) -> i32 {
    let off = salt as usize * 7 % (rows.len() - 2000);
    let mut sorted = rows[off..off + 2000].to_vec();
    sorted.sort_by_key(|p| p.x * 100000 + p.id);
    sorted
        .iter()
        .take(50)
        .enumerate()
        .fold(0, |acc, (i, p)| (acc + p.id * (i as i32 + 1)) % 1000003)
}

fn moved(rows: &[Particle], salt: i32) -> i32 {
    let swapped: Vec<Particle> = rows
        .iter()
        .take(5000)
        .map(|p| Particle {
            id: p.id,
            x: p.y,
            y: p.x,
            weight: p.weight + salt % 10,
            score: p.score,
            alive: !p.alive,
        })
        .collect();
    weighted(&swapped, salt)
}

fn split(rows: &[Particle], salt: i32) -> i32 {
    let parts: Vec<Particle> = rows
        .iter()
        .take(5000)
        .flat_map(|p| {
            let half = Particle {
                id: p.id,
                x: p.x / 2,
                y: p.y,
                weight: 1,
                score: salt,
                alive: false,
            };
            p.alive.then(|| [*p, half]).into_iter().flatten()
        })
        .collect();
    sum_x(&parts, salt) + parts.len() as i32
}

fn short_records(lists: &[Vec<Particle>], salt: i32) -> i32 {
    lists.iter().fold(0, |total, rows| {
        let xw: i32 = rows.iter().map(|p| p.x + p.weight).sum();
        let id = rows.iter().find(|p| (p.x + salt) % 5 == 0).map_or(1, |p| p.id);
        let kept: Vec<&Particle> = rows.iter().filter(|p| p.alive).collect();
        (total + xw + id + kept.len() as i32 * 7) % 1000003
    })
}

fn update(rows: &mut [Particle], salt: i32) {
    for p in rows {
        p.score = (p.score + p.x + salt) % 100000;
    }
}

fn sum_score(rows: &[Particle]) -> i32 {
    rows.iter().fold(0, |acc, p| (acc + p.score) % 1000003)
}

fn stock_value<'a>(rows: impl IntoIterator<Item = &'a Product>, salt: i32) -> i32 {
    rows.into_iter()
        .fold(0, |acc, p| (acc + p.price * p.stock + salt) % 1000003)
}

fn search_products(rows: &[Product], salt: i32) -> i32 {
    let wanted = &rows[salt as usize * 17 % rows.len()].name;
    let id = rows.iter().find(|p| &p.name == wanted).map_or(0, |p| p.id);
    let cheap = rows.iter().any(|p| p.price < salt % 3) as i32;
    let named = rows.iter().all(|p| p.name.len() == 6) as i32;
    id + cheap * 3 + named * 5
}

fn by_category(rows: &[Product], salt: i32) -> i32 {
    let mut groups: HashMap<&str, Vec<&Product>> = HashMap::new();
    for p in rows {
        groups.entry(p.category.as_str()).or_default().push(p);
    }
    groups
        .values()
        .map(|group| group.len() as i32 + stock_value(group.iter().copied(), salt) % 10007)
        .sum()
}

fn labels(rows: &[Product], salt: i32) -> i32 {
    let text = rows
        .iter()
        .enumerate()
        .filter(|&(i, _)| (i as i32 + salt) % 20 == 0)
        .enumerate()
        .map(|(i, (_, p))| format!("{i}:{}", p.name))
        .collect::<Vec<_>>()
        .join(";");
    text.len() as i32 * 100 + char_code(&text, salt as usize % text.len())
}

// Stacks, edits by index and queues

fn brackets(xs: &[i32], salt: i32) -> i32 {
    let mut open = Vec::new();
    let mut matched = 0;
    let mut unmatched = 0;
    for &x in xs {
        let token = (x + salt) % 6;
        if token < 3 {
            open.push(token);
        } else if open.pop() == Some(token - 3) {
            matched += 1;
        } else {
            unmatched += 1;
        }
    }
    matched * 10000 + open.len() as i32 * 100 + unmatched
}

fn undo(xs: &[i32], salt: i32) -> i32 {
    let mut history = Vec::new();
    let mut total = 0;
    for &x in xs {
        if (x + salt) % 4 == 0 {
            if let Some(last) = history.pop() {
                total -= last;
            }
        } else {
            history.push(x);
            total += x;
        }
    }
    let top = history.pop().unwrap_or(0);
    (total + top * 7 + history.len() as i32) % 1000003
}

// Removes and reinserts EDITS items by index, then drops one.
fn edit_list<T>(work: &mut Vec<T>, salt: usize, bump: impl Fn(T, usize) -> T) {
    for k in 0..EDITS {
        let item = work.remove((salt + k * 5) % work.len());
        work.insert((salt * 3 + k * 7) % work.len(), bump(item, k));
    }
    work.remove(salt % work.len());
}

fn edit_numbers(xs: &[i32], salt: i32) -> i32 {
    let mut work = xs.to_vec();
    edit_list(&mut work, salt as usize, |item, k| item + k as i32);
    work[0] + work[salt as usize % work.len()] * 3 + work[work.len() / 2] * 7
}

fn edit_words(ws: &[&str], salt: i32) -> i32 {
    let mut work = ws.to_vec();
    edit_list(&mut work, salt as usize, |item, _| item);
    char_code(work[0], 1)
        + char_code(work[salt as usize % work.len()], 3) * 128
        + char_code(work[work.len() / 2], 5) * 16384
}

fn edit_particles(rows: &[Particle], salt: i32) -> i32 {
    let mut work = rows.to_vec();
    edit_list(&mut work, salt as usize, |item, _| item);
    let at = salt as usize % work.len();
    (work[0].id + work[at].x * 3 + work[work.len() / 2].id * 7) % 1000003
}

fn sorted_insert(xs: &[i32], salt: i32) -> i32 {
    let mut sorted: Vec<i32> = Vec::new();
    for i in 0..SORTED {
        let item = (xs[i] * 7 + salt + i as i32) % 10000;
        let at = sorted.partition_point(|&x| x < item);
        sorted.insert(at, item);
    }
    sorted[0] + sorted[SORTED / 2] * 3 + sorted[salt as usize % SORTED] * 7 + sorted[SORTED - 1] * 11
}

fn drain(xs: &[i32], salt: i32) -> i32 {
    let mut queue = xs[salt as usize..salt as usize + QUEUE].to_vec();
    (0..QUEUE as i32).fold(0, |acc, i| {
        let item = queue.remove(0);
        (acc + item * (i % 7 + 1)) % 1000003
    })
}

fn main() {
    let mut rng = Rng(4321);

    let shorts: Vec<Vec<i32>> = (0..SHORTS)
        .map(|_| {
            let n = 8 + rng.draw(9);
            (0..n).map(|_| rng.draw(1000)).collect()
        })
        .collect();
    let numbers: Vec<i32> = (0..NUMBERS).map(|_| rng.draw(10000)).collect();
    let words: Vec<String> = (0..WORDS).map(|_| rng.word()).collect();
    let mut particles: Vec<Particle> = (0..PARTICLES)
        .map(|i| Particle {
            id: i,
            x: rng.draw(10000),
            y: rng.draw(10000),
            weight: rng.draw(100) + 1,
            score: 0,
            alive: rng.draw(8) != 0,
        })
        .collect();
    let mut particles_by_y = particles.clone();
    particles_by_y.sort_by_key(|p| p.y * 100000 + p.id);
    let short_particles: Vec<Vec<Particle>> = (0..SHORT_RECORDS)
        .map(|g| particles_by_y[g * 37..g * 37 + 8 + g % 9].to_vec())
        .collect();
    let products: Vec<Product> = (0..PRODUCTS)
        .map(|i| Product {
            id: i,
            name: rng.word(),
            category: format!("c{}", rng.draw(32)),
            price: rng.draw(10000),
            stock: rng.draw(100),
        })
        .collect();
    let mut products_by_price = products.clone();
    products_by_price.sort_by_key(|p| p.price * 100000 + p.id);
    let short_words: Vec<Vec<&str>> = (0..SHORTS as usize)
        .map(|g| words[g..g + 8 + g % 9].iter().map(String::as_str).collect())
        .collect();

    let mut check: i64 = 0;
    let folds: [fn(&[i32], i32) -> i32; 7] = [
        short_chain,
        short_search,
        short_indexed,
        short_rotate,
        short_lookup,
        short_stats,
        short_zip,
    ];
    for _ in 0..REPS {
        let salt = rng.draw(1000);

        for f in folds {
            check = shorts.iter().fold(check, |h, xs| mix(h, f(xs, salt)));
        }
        let heads: Vec<i32> = shorts.iter().flat_map(|xs| xs.iter().take(3).copied()).collect();
        check = mix(check, heads.iter().map(|&x| x + salt).sum());

        let fresh = refresh(&numbers, salt);
        check = mix(check, chain(&fresh, salt));
        check = mix(check, filter_indexed(&fresh, salt));
        check = mix(check, for_indexed(&fresh, salt));
        check = mix(check, search(&fresh, salt));
        check = mix(check, stats(&fresh));
        check = mix(check, sort_numbers(&fresh, salt));
        check = mix(check, distinct_numbers(&fresh, salt));
        check = mix(check, zip_numbers(&fresh, &numbers));
        check = mix(check, windows(&fresh, salt));
        check = mix(check, rearrange(&fresh, &numbers, salt));
        check = mix(check, lookup(&fresh, salt));

        check = mix(check, join_words(&words, salt));
        check = mix(check, sort_words(&words, salt));
        check = mix(check, search_words(&words, salt));
        check = mix(check, expand_words(&words, salt));
    }

    for _ in 0..ROUNDS {
        let salt = rng.draw(1000);

        let built = build_particles(&particles, salt);
        check = mix(check, sum_x(&built, salt));
        check = mix(check, sum_x(&particles, salt));
        check = mix(check, sum_x(&particles_by_y, salt));
        check = mix(check, weighted(&particles, salt));
        check = mix(check, weighted(&particles_by_y, salt));
        check = mix(check, extremes(&particles, salt));
        check = mix(check, selected(&particles, salt));
        check = mix(check, selected(&particles_by_y, salt));
        check = mix(check, search_particles(&particles, salt));
        check = mix(check, sort_particles(&particles, salt));
        check = mix(check, moved(&particles, salt));
        check = mix(check, split(&particles_by_y, salt));
        check = mix(check, short_records(&short_particles, salt));
        update(&mut particles, salt);
        check = mix(check, sum_score(&particles));

        check = mix(check, stock_value(&products, salt));
        check = mix(check, stock_value(&products_by_price, salt));
        check = mix(check, search_products(&products_by_price, salt));
        check = mix(check, by_category(&products, salt));
        check = mix(check, labels(&products_by_price, salt));
    }

    for _ in 0..EDIT_REPS {
        let salt = rng.draw(1000);

        check = shorts.iter().fold(check, |h, xs| mix(h, brackets(xs, salt)));
        check = mix(check, undo(&numbers, salt));
        check = shorts.iter().fold(check, |h, xs| mix(h, edit_numbers(xs, salt)));
        check = short_words.iter().fold(check, |h, ws| mix(h, edit_words(ws, salt)));
        check = short_particles.iter().fold(check, |h, rows| mix(h, edit_particles(rows, salt)));
        check = mix(check, sorted_insert(&numbers, salt));
        check = mix(check, drain(&numbers, salt));
    }

    println!("RESULT={}", check);
}
