// Generic-vs-concrete numeric typing gate (#525).
//
// A `Number` body specialised at a type must compute what the equivalent concrete program
// computes. For every shape below and every instantiation type, the shape is built twice — once
// with `Number` parameters (the generic) and once with the concrete type — and the outputs are
// compared. The rule for a row:
//
// - both build and run: the outputs must be equal;
// - the concrete program is rejected: the generic must be rejected too, or produce the row's
//   entry in `GENERIC_ACCEPTED` (a value master's generic already produced correctly);
// - the generic is rejected but the concrete program is not: only allowed for a row listed in
//   `KNOWN_GENERIC_REJECTIONS`, which the PR documents;
// - the concrete program has a known bug (a wrong value or a crash on master): the row's entry in
//   `CONCRETE_BUGS` gives the correct output, which the generic must produce.
//
// Every failing row is reported together, so a change shows all of its regressions at once.
//
// Run with: cargo test -p lin --test generic_concrete_gate (LIN_GATE_SHAPES=a,b for a subset,
// LIN_GATE_VERBOSE=1 to print every row)

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf()
}

/// `Ok(lines)` or `Err(first error line)`.
fn build_and_run(source: &str) -> Result<String, String> {
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join("target/generic_gate");
    let _ = fs::create_dir_all(&dir);
    let src = dir.join(format!("g{}_{}.lin", std::process::id(), id));
    let bin = dir.join(format!("g{}_{}", std::process::id(), id));
    fs::write(&src, source).unwrap();
    let out = Command::new(ws.join("target/debug/lin"))
        .env("LIN_NO_OPT", "1")
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("run `cargo build -p lin` first");
    let _ = fs::remove_file(&src);
    if !out.status.success() {
        let text = format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
        let first = text
            .lines()
            .map(|l| l.replace("\u{1b}[31m", "").replace("\u{1b}[0m", ""))
            .find(|l| l.contains("rror"))
            .unwrap_or_else(|| text.lines().next().unwrap_or("").to_string());
        return Err(first.chars().take(140).collect());
    }
    let run = Command::new(&bin).output().expect("run binary");
    let _ = fs::remove_file(&bin);
    if !run.status.success() {
        return Err(format!("runtime failure: {}", String::from_utf8_lossy(&run.stderr).lines().next().unwrap_or("")));
    }
    Ok(String::from_utf8_lossy(&run.stdout).lines().filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" | "))
}

const TYPES: &[&str] = &["UInt8", "Int8", "Int16", "UInt32", "Int64", "UInt64", "Float32", "Float64"];

/// Three scalar probe values for a type: zero, a small one (negative when signed), and a large one.
fn scalars(t: &str) -> [&'static str; 3] {
    match t {
        "UInt8" => ["0", "4", "255"],
        "Int8" => ["0", "-3", "127"],
        "Int16" => ["0", "-3", "32767"],
        "UInt32" => ["0", "4", "4294967295"],
        "Int64" => ["0", "-3", "9000000000"],
        "UInt64" => ["0", "4", "10000000000"],
        "Float32" | "Float64" => ["0.0", "-3.0", "2.5"],
        _ => unreachable!(),
    }
}

/// A two-element array probe for a type.
fn array(t: &str) -> &'static str {
    match t {
        "Int8" => "[100, 100]",
        "Int64" => "[9000000000, 1]",
        "UInt64" => "[10000000000, 1]",
        "Float32" | "Float64" => "[2.5, 1.5]",
        _ => "[200, 100]",
    }
}

/// (name, definitions with `P` for a parameter type, takes an array).
/// Each shape defines `f`; scalar shapes call `f(v)` for the three probe values, array shapes call
/// `f(xs)` once.
const SHAPES: &[(&str, &str, bool)] = &[
    ("if_lit", "val f = (n: P) => if n > 0 then n else 300", false),
    ("if_lit_declP", "val f = (n: P): P => if n > 0 then n else 7", false),
    ("if_lit_declP_wrap", "val h = (n: P): P => if n > 0 then n else 0\nval f = (n: P) => h(n) + 1", false),
    ("if_lit_declP_big", "val f = (n: P): P => if n > 0 then n else 300", false),
    ("if_lit_declI32", "val f = (n: P): Int32 => if n > 0 then n else 300", false),
    ("match_arms", "val f = (n: P) => match n > 0\n  is true => n\n  else => 300", false),
    ("match_arms3", "val f = (n: P) => match n\n  is 0 => 11\n  is 4 => n\n  else => 12", false),
    ("nested_if", "val f = (n: P) => if n > 10 then n else if n > 0 then 1 else 500", false),
    ("nested_if_inner", "val f = (n: P) => if n > 0 then (if n > 10 then 2 else n) else 500", false),
    ("plus_lit", "val f = (n: P) => n + 1", false),
    ("lit_minus", "val f = (n: P) => 1 - n", false),
    ("mul_lit_chain", "val f = (n: P) => (n + 1) * 2", false),
    ("lit_lit_n", "val f = (n: P) => 1 + 5 + n", false),
    ("compound_n", "val f = (n: P) =>\n  var acc = n\n  acc = acc + 1\n  acc", false),
    ("compound_0", "val f = (n: P) =>\n  var acc = 0\n  acc = acc + n\n  acc", false),
    ("assign_if", "val f = (n: P) =>\n  var acc = n\n  acc = if acc > 10 then acc else 0\n  acc", false),
    ("cmp_lit", "val f = (n: P) => n > 3", false),
    ("cmp_eq_big", "val f = (n: P) => n == 300", false),
    ("cmp_lt_big", "val f = (n: P) => n < 1000000", false),
    ("rec_ret", "val f = (n: P): { \"b\": Int32 } => { \"b\": if n > 0 then n else 999 }", false),
    ("rec_arg", "val take = (o: { \"b\": Int32 }): Int32 => o[\"b\"]\nval f = (n: P): Int32 => take({ \"b\": if n > 0 then n else 999 })", false),
    ("rec_ret_P", "val f = (n: P) => { \"b\": if n > 0 then n else 9 }", false),
    ("arr_ret", "val f = (n: P): Int32[] => [if n > 0 then n else 999, 5]", false),
    ("arr_arg", "val first = (xs: Int32[]): Int32 => xs[0]\nval f = (n: P): Int32 => first([if n > 0 then n else 999])", false),
    ("reduce0", "val f = (xs: P[]) => xs.reduce(0, (a, b, i) => a + b)", true),
    ("reduce0f", "val f = (xs: P[]) => xs.reduce(0.0, (a, b, i) => a + b)", true),
    ("reduce_count", "val f = (xs: P[]) => xs.reduce(0, (c, x, i) => if x > 0 then c + 1 else c)", true),
    ("map_lit", "val f = (xs: P[]) => xs.map(x => 7)", true),
    ("map_iflit", "val f = (xs: P[]) => xs.map(x => if x > 50 then x else 0)", true),
    ("map_plus", "val f = (xs: P[]) => xs.map(x => x + 1)", true),
    ("float_branch", "val f = (n: P) => if n > 0 then n else 2.5", false),
    ("float_op", "val f = (n: P) => n + 0.5", false),
    ("float_op_mul", "val f = (n: P) => n * 2.0", false),
    ("neg_branch", "val f = (n: P) => if n > 0 then n else -1", false),
    ("neg_op", "val f = (n: P) => n + -1", false),
    ("neg_op_declP", "val f = (n: P): P => n - -1", false),
    ("litonly", "val f = (n: P) => if n > 0 then 1 else 2", false),
    ("litonly_declP", "val f = (n: P): P => if n > 0 then 1 else 2", false),
    ("litonly_declP_use", "val h = (n: P): P => if n > 0 then 1 else 2\nval f = (n: P) => h(n) + n", false),
    ("litonly_match", "val f = (n: P) => match n > 0\n  is true => 1\n  else => 2", false),
    ("under_plus", "val f = (n: P) => (if n > 3 then n else 1000) + 1", false),
    ("ret_lit_declP", "val f = (n: P): P => 5", false),
    // `apply`'s `Number`s are independent variables, so it is written with `Number` in both
    // programs: the callback's parameter is bound by the call (#525 round 8).
    ("callback_top", "val apply = (x: Number, g: (Number) => Number) => g(x)\nprint(apply(3, y => y * 2))\nval f = (n: P) => n", false),
    ("callback", "val apply = (x: Number, g: (Number) => Number) => g(x)\nval f = (n: P) => apply(n, y => y * 2)", false),
];

/// Rows whose concrete program is wrong or crashes (pre-existing bugs, not this PR's subject), with
/// the correct output the generic must produce.
const CONCRETE_BUGS: &[(&str, &str, &str)] = &[
    // The concrete `match` joining `UInt64` with `Int32` arms panics in lin-ir (repr.rs, a
    // pre-existing bug); the union's values are these.
    ("match_arms", "UInt64", "300 | 4 | 10000000000"),
    ("match_arms3", "UInt64", "11 | 4 | 12"),
];

/// Rows where the concrete program is rejected but master's generic was accepted with the correct
/// value: the generic may keep that value.
const GENERIC_ACCEPTED: &[(&str, &str, &str)] = &[];

/// Rows where the generic is rejected although the concrete program is accepted. Documented in the
/// PR body.
const KNOWN_GENERIC_REJECTIONS: &[(&str, &str)] = &[
    // `if n > 0 then n else -1`: the concrete join of `UInt32`/`UInt64` with `Int32` is a union,
    // which holds the `-1`. The specialisation of `(n: Number) => …` returns its `Number` type
    // (callers were checked against that), which cannot hold `-1`, so it is rejected with "a
    // branch has type Int32, expected UInt32" instead of silently wrapping (master panicked at
    // `UInt32` and truncated at `UInt64`).
    ("neg_branch", "UInt32"),
    ("neg_branch", "UInt64"),
];

fn program(def: &str, param: &str, t: &str, takes_array: bool) -> String {
    let mut src = String::from("import { print } from \"std/io\"\nimport { reduce, map } from \"std/iter\"\n");
    // A bare `Number` return is not tied to a `Number` parameter (each `Number` is its own
    // variable, and the return is the body's type, spec §28), so the concrete equivalent of
    // `(n: Number): Number => …` at `UInt8` is `(n: UInt8) => …`, not `(n: UInt8): UInt8 => …`.
    let def = if param == "Number" { def.to_string() } else { def.replace("): P =>", ") =>") };
    src.push_str(&def.replace('P', param));
    src.push('\n');
    if takes_array {
        src.push_str(&format!("val xs: {t}[] = {}\nprint(f(xs))\n", array(t)));
    } else {
        for (i, v) in scalars(t).iter().enumerate() {
            src.push_str(&format!("val v{i}: {t} = {v}\nprint(f(v{i}))\n"));
        }
    }
    src
}

#[test]
fn generic_number_bodies_compute_what_concrete_code_computes() {
    // `LIN_GATE_SHAPES=a,b` runs only the named shapes (to split the grid into short runs).
    let only: Option<Vec<String>> =
        std::env::var("LIN_GATE_SHAPES").ok().map(|v| v.split(',').map(|s| s.trim().to_string()).collect());
    let rows: Vec<(&str, &str, &str, bool)> = SHAPES
        .iter()
        .filter(|(n, _, _)| only.as_ref().is_none_or(|o| o.iter().any(|x| x == n)))
        .flat_map(|(n, d, a)| TYPES.iter().map(move |t| (*n, *d, *t, *a)))
        .collect();
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<(String, String, Result<String, String>, Result<String, String>)>> = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).min(3);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(&(name, def, t, arr)) = rows.get(i) else { break };
                let generic = build_and_run(&program(def, "Number", t, arr));
                let concrete = build_and_run(&program(def, t, t, arr));
                results.lock().unwrap().push((name.to_string(), t.to_string(), generic, concrete));
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort();
    fn lookup3(tab: &[(&'static str, &'static str, &'static str)], n: &str, t: &str) -> Option<&'static str> {
        tab.iter().find(|(a, b, _)| *a == n && *b == t).map(|r| r.2)
    }
    let mut failures = Vec::new();
    let mut passed = 0;
    let verbose = std::env::var_os("LIN_GATE_VERBOSE").is_some();
    for (name, t, generic, concrete) in &results {
        let ok = if let Some(want) = lookup3(CONCRETE_BUGS, name, t) {
            generic.as_deref() == Ok(want)
        } else {
            match (generic, concrete) {
                (Ok(g), Ok(c)) => g == c,
                (Err(_), Err(_)) => true,
                (Ok(g), Err(_)) => lookup3(GENERIC_ACCEPTED, name, t) == Some(g.as_str()),
                (Err(_), Ok(_)) => KNOWN_GENERIC_REJECTIONS.iter().any(|(a, b)| a == name && b == t),
            }
        };
        let line = format!("{name}/{t}: generic={generic:?} concrete={concrete:?}");
        if verbose {
            println!("{} {line}", if ok { "ok  " } else { "FAIL" });
        }
        if ok {
            passed += 1;
        } else {
            failures.push(line);
        }
    }
    println!("generic/concrete gate: {passed}/{} rows pass", results.len());
    assert!(failures.is_empty(), "{} of {} rows fail:\n{}", failures.len(), results.len(), failures.join("\n"));
}
