// analytics.rs — record-array analytics: partition, sort, take, group-by and min-by
// over a Vec of structs, each stage materialising a new collection of row references.
// Prints "RESULT=<int>". See analytics.lin for the definition.
use std::collections::HashMap;

const ROWS: i32 = 60000;
const ROUNDS: i32 = 20;
const TOP: usize = 500;

struct Row {
    id: i32,
    region: String,
    qty: i32,
    price: i64,
    score: i32,
}

fn next(s: i64) -> i64 {
    (s * 16807) % 2147483647
}

fn main() {
    let mut rows: Vec<Row> = Vec::with_capacity(ROWS as usize);
    let mut state: i64 = 2024;
    for i in 0..ROWS {
        let s1 = next(state);
        let s2 = next(s1);
        let s3 = next(s2);
        let s4 = next(s3);
        state = s4;
        rows.push(Row {
            id: i,
            region: format!("r{}", s1 % 16),
            qty: (s2 % 50) as i32 + 1,
            price: s3 % 100000 + 100,
            score: (s4 % 100) as i32,
        });
    }

    let mut total: i64 = 0;
    for r in 0..ROUNDS {
        let t = (r * 7) % 100;
        let (hi, lo): (Vec<&Row>, Vec<&Row>) = rows.iter().partition(|row| row.score >= t);

        let mut sorted = hi.clone();
        sorted.sort_by_key(|row| row.price * 100000 + row.id as i64);
        let top = &sorted[..TOP.min(sorted.len())];
        let top_sum: i64 = top.iter().fold(0, |acc, row| acc + row.qty as i64 * row.price);

        let mut groups: HashMap<&str, Vec<&Row>> = HashMap::new();
        for row in &lo {
            groups.entry(row.region.as_str()).or_default().push(row);
        }
        let mut group_acc: i64 = 0;
        for g in groups.values() {
            let cheapest = g.iter().min_by_key(|row| row.price).unwrap();
            group_acc += g.len() as i64 * 31 + cheapest.price;
        }

        let cheapest = hi
            .iter()
            .min_by_key(|row| row.qty * 100000 + row.id)
            .unwrap();
        total += top_sum + group_acc + cheapest.id as i64;
    }

    println!("RESULT={}", total);
}
