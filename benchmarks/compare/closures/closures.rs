// closures.rs — closure-heavy event pipeline: boxed capturing closures stored in a
// struct inside a Vec, folded by a user-defined higher-order fn and composed into one
// nested closure. Prints "RESULT=<int>". See closures.lin for the definition.
const EVENTS: i64 = 1_500_000;
const HANDLERS: i64 = 16;
const M: i64 = 1000003;

type Fun = Box<dyn Fn(i64) -> i64>;

struct Handler {
    #[allow(dead_code)]
    kind: i32,
    run: Fun,
}

fn make_handler(kind: i32, k: i64) -> Handler {
    let run: Fun = match kind {
        0 => Box::new(move |x| (x + k) % M),
        1 => Box::new(move |x| (x * (k + 1)) % M),
        2 => Box::new(move |x| if x % 2 == 0 { x / 2 } else { (3 * x + k) % M }),
        _ => Box::new(move |x| (x * x + k) % M),
    };
    Handler { kind, run }
}

fn apply_all(handlers: &[Handler], x: i64) -> i64 {
    handlers.iter().fold(x, |acc, h| (h.run)(acc))
}

fn compose(f: Fun, g: Fun) -> Fun {
    Box::new(move |x| f(g(x)))
}

fn main() {
    let mut handlers: Vec<Handler> = Vec::new();
    for i in 0..HANDLERS {
        handlers.push(make_handler((i % 4) as i32, i + 1));
    }

    let mut chain: Fun = Box::new(|x| x);
    for i in 0..HANDLERS {
        let h = make_handler((i % 4) as i32, i + 1);
        chain = compose(chain, h.run);
    }

    let mut state: i64 = 7;
    let mut total: i64 = 0;
    for _ in 0..EVENTS {
        state = (state * 16807) % 2147483647;
        let x = state % M;
        total += apply_all(&handlers, x) + chain(x);
    }
    println!("RESULT={}", total);
}
