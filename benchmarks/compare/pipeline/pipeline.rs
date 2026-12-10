// pipeline.rs — range -> map -> filter -> reduce, materializing each stage into
// an explicit Vec (no lazy iterator fusion). Prints "RESULT=<int>".
const N: i64 = 20_000_000;
const REPS: i64 = 40;

fn main() {
    let mut total: i64 = 0;
    for r in 0..REPS {
        let a: Vec<i64> = (r..r + N).collect();
        let b: Vec<i64> = a.iter().map(|x| x * 2).collect();
        let c: Vec<i64> = b.iter().cloned().filter(|x| x % 3 == 0).collect();
        for x in &c {
            total += x;
        }
    }
    println!("RESULT={}", total);
}
