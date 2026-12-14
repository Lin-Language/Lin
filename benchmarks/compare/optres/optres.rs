// optres.rs — Option<i64> and Result<i64, &str> returned from small functions,
// forwarded through a second function and matched on every iteration.
// Prints "RESULT=<int>". See optres.lin for the definition.
const EVENTS: i64 = 150_000_000;
const M: i64 = 1000003;

const DIV_ZERO: &str = "division by zero";

fn halve(x: i64) -> Option<i64> {
    if x % 2 == 0 {
        Some(x / 2)
    } else {
        None
    }
}

fn divide(a: i64, b: i64) -> Result<i64, &'static str> {
    if b == 0 {
        Err(DIV_ZERO)
    } else {
        Ok(a / b)
    }
}

fn add_one(v: Result<i64, &'static str>) -> Result<i64, &'static str> {
    match v {
        Err(e) => Err(e),
        Ok(n) => Ok(n + 1),
    }
}

fn main() {
    let mut state: i64 = 99;
    let mut sum_a: i64 = 0;
    let mut sum_b: i64 = 0;
    let mut misses: i64 = 0;
    let mut errs: i64 = 0;

    for _ in 0..EVENTS {
        state = (state * 16807) % 2147483647;
        let x = state % M;
        let first = halve(x);
        let second = match first {
            Some(v) => halve(v),
            None => None,
        };
        match second {
            Some(v) => sum_a += v,
            None => misses += 1,
        }
        match add_one(divide(x, x % 7)) {
            Err(_) => errs += 1,
            Ok(v) => sum_b += v,
        }
    }

    let result = sum_a + sum_b + misses * 1000003 + errs * 1000000007;
    println!("RESULT={}", result);
}
