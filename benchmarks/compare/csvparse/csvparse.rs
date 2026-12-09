// csvparse.rs — string processing: build a CSV document with format! and join, split
// it into lines and fields, parse integers, scan a field byte by byte and build output
// strings. Prints "RESULT=<int>". See csvparse.lin for the definition.
const ROWS: i64 = 20000;
const ROUNDS: i32 = 150;
const P: i64 = 1000000007;

fn next(s: i64) -> i64 {
    (s * 16807) % 2147483647
}

fn main() {
    let mut state: i64 = 31;
    let mut total: i64 = 0;

    for _ in 0..ROUNDS {
        let mut lines: Vec<String> = Vec::new();
        for i in 0..ROWS {
            let s1 = next(state);
            let s2 = next(s1);
            let s3 = next(s2);
            state = s3;
            lines.push(format!("{},item{},{},{}", i, s1 % 1000, s2 % 97, s3 % 10007));
        }
        let text = lines.join("\n");

        for line in text.split('\n') {
            let f: Vec<&str> = line.split(',').collect();
            let id: i64 = f[0].parse().unwrap();
            let name = f[1];
            let qp: i64 = f[2].parse::<i64>().unwrap() * f[3].parse::<i64>().unwrap();
            let mut h: i64 = 0;
            for c in name.bytes() {
                h = (h * 31 + c as i64) % P;
            }
            let out = format!("{}:{}", name, qp);
            total = (total + h + qp + 3 * out.len() as i64 + id) % P;
        }
    }

    println!("RESULT={}", total);
}
