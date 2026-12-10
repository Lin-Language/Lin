// hashjoin.rs — hash-map heavy: join an event stream against a customer table using
// integer-keyed and string-keyed HashMaps with read-modify-write updates.
// Prints "RESULT=<int>". See hashjoin.lin for the definition.
use std::collections::HashMap;

const CUSTOMERS: i32 = 60000;
const EVENTS: i32 = 32_000_000;

fn next(s: i64) -> i64 {
    (s * 16807) % 2147483647
}

fn main() {
    let mut customers: HashMap<i32, i32> = HashMap::new();
    for i in 0..CUSTOMERS {
        customers.insert(i * 5 + 1, i % 16);
    }

    let mut totals: HashMap<String, i64> = HashMap::new();
    let mut misses: HashMap<i32, i32> = HashMap::new();
    let mut state: i64 = 5;

    for _ in 0..EVENTS {
        state = next(state);
        let id = (state % 300000) as i32;
        let amount = (state / 1000) % 1000;
        match customers.get(&id) {
            Some(_) => {
                *totals.entry(format!("c{}", id)).or_insert(0) += amount;
            }
            None => {
                *misses.entry(id % 1024).or_insert(0) += 1;
            }
        }
    }

    let mut result: i64 = 0;
    for i in 0..CUSTOMERS {
        let id = i * 5 + 1;
        if let (Some(t), Some(region)) = (totals.get(&format!("c{}", id)), customers.get(&id)) {
            result += t * (*region as i64 + 1);
        }
    }
    for b in 0..1024 {
        if let Some(m) = misses.get(&b) {
            result += *m as i64 * (b as i64 + 1);
        }
    }

    println!("RESULT={}", result);
}
