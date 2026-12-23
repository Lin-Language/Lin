//! The order of callbacks in a combinator chain (#1138): each step finishes before the next starts,
//! and a chain is one loop only where that cannot be told apart.

#[allow(unused_imports)]
use super::*;

const LIB: &str = r#"import { print } from "std/io"
import { push } from "std/array"

export val log = (tag: String, x: Int32): Int32 =>
  print("${tag} ${x}")
  return x

export val double = (x: Int32): Int32 => x * 2

var seen = 0
export val count = (x: Int32): Int32 =>
  seen = seen + 1
  return x

export val counted = (x: Int32): Int32 => seen
"#;

const CHAINS: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { for, map, filter, reduce, flatMap, range } from "std/iter"
import { log, double, count, counted } from "./{LIB}"

val xs = [1, 2, 3]

print("-- for")
xs.map(x => log("f", x)).for(y => print("g ${y}"))
print("-- reduce")
print(toString(xs.map(x => log("f", x)).reduce(0, (a, y) => a + log("g", y))))
print("-- filter")
print(toString(xs.map(x => log("f", x)).filter(y => log("g", y) > 1)))
print("-- map")
print(toString(xs.filter(x => log("f", x) > 0).map(y => log("g", y))))
print("-- flatMap")
print(toString(xs.map(x => log("f", x)).flatMap(y => [log("g", y), 0])))
print("-- nested")
xs.map(x => log("f", x)).filter(y => log("g", y) > 0).map(z => z + 1).for(w => print("h ${w}"))

print("-- var read by one, written by another")
var total = 0
xs.map(x => x + total).for(x => total = total + x)
print(toString(total))
var limit = 10
xs.map(x => limit + x).for(x => limit = x)
print(toString(limit))

print("-- named functions of another module")
xs.map(x => count(x)).map(x => counted(x)).for(x => print("${x}"))
xs.map(x => double(x)).map(x => log("g", x)).for(x => print("h ${x}"))

print("-- writes to the source")
val ys = [1, 2, 3]
ys.map(y => y * 10).for(y => push(ys, y))
print("${ys}")

print("-- records")
val rs = [{ "n": 1 }, { "n": 2 }]
rs.map(r => r["n"]).for(n => rs[1]["n"] = n + 100)
print("${rs}")

print("-- initial value read after the stages")
var seed = 0
print(toString(xs.map(x =>
  seed = seed + x
  return x
).reduce(seed, (a, x) => a + x)))

print("-- pure chain")
val zs: Int32[] = []
range(0, 5).map(i => i * i).filter(i => i % 2 == 0).for(i => push(zs, i))
print("${zs}")
"#;

#[test]
fn chained_and_named_intermediates_run_one_step_at_a_time() {
    let want: Vec<String> = [
            r#"-- for"#,
            r#"f 1"#,
            r#"f 2"#,
            r#"f 3"#,
            r#"g 1"#,
            r#"g 2"#,
            r#"g 3"#,
            r#"-- reduce"#,
            r#"f 1"#,
            r#"f 2"#,
            r#"f 3"#,
            r#"g 1"#,
            r#"g 2"#,
            r#"g 3"#,
            r#"6"#,
            r#"-- filter"#,
            r#"f 1"#,
            r#"f 2"#,
            r#"f 3"#,
            r#"g 1"#,
            r#"g 2"#,
            r#"g 3"#,
            r#"[2, 3]"#,
            r#"-- map"#,
            r#"f 1"#,
            r#"f 2"#,
            r#"f 3"#,
            r#"g 1"#,
            r#"g 2"#,
            r#"g 3"#,
            r#"[1, 2, 3]"#,
            r#"-- flatMap"#,
            r#"f 1"#,
            r#"f 2"#,
            r#"f 3"#,
            r#"g 1"#,
            r#"g 2"#,
            r#"g 3"#,
            r#"[1, 0, 2, 0, 3, 0]"#,
            r#"-- nested"#,
            r#"f 1"#,
            r#"f 2"#,
            r#"f 3"#,
            r#"g 1"#,
            r#"g 2"#,
            r#"g 3"#,
            r#"h 2"#,
            r#"h 3"#,
            r#"h 4"#,
            r#"-- var read by one, written by another"#,
            r#"6"#,
            r#"13"#,
            r#"-- named functions of another module"#,
            r#"3"#,
            r#"3"#,
            r#"3"#,
            r#"g 2"#,
            r#"g 4"#,
            r#"g 6"#,
            r#"h 2"#,
            r#"h 4"#,
            r#"h 6"#,
            r#"-- writes to the source"#,
            r#"[1, 2, 3, 10, 20, 30]"#,
            r#"-- records"#,
            r#"[{"n": 1}, {"n": 102}]"#,
            r#"-- initial value read after the stages"#,
            r#"12"#,
            r#"-- pure chain"#,
            r#"[0, 4, 16]"#,
    ]
    .map(String::from)
    .to_vec();
    assert_eq!(run_asan_case_lib(CHAINS, Some(LIB), false, false).expect("build"), want, "plain build");
    if let Some(instrumented) = run_asan_case_lib(CHAINS, Some(LIB), true, true) {
        assert_eq!(instrumented, want, "ASan + leak detector");
    }
}

/// Whether `chain` builds a list in `source`'s unoptimised IR.
pub(super) fn builds_a_list(source: &str) -> bool {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let [path, ll] = ["lin", "ll"].map(|ext| ws.join(format!("target/lin_test_chain_{id}.{ext}")));
    let bin = ll.with_extension("");
    fs::write(&path, source).unwrap();
    let out = lin_cmd()
        .args(["build", path.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .env_remove("LIN_SANITIZE")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let ir = fs::read_to_string(&ll).unwrap_or_default();
    for path in [&path, &bin, &ll] {
        let _ = fs::remove_file(path);
    }
    assert!(out.status.success(), "build failed:\n{}", String::from_utf8_lossy(&out.stderr));
    let chain = ir.split("\ndefine ").find(|f| f.lines().next().is_some_and(|l| l.contains("@chain("))).expect("chain");
    let body = chain.split("\n}").next().unwrap_or(chain);
    body.contains("@lin_flat_array_alloc") || body.contains("@lin_array_alloc")
}

fn chain_program(source: &str, callback: &str, terminal: &str) -> String {
    format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ push, length }} from "std/array"
import {{ for, map, range }} from "std/iter"
val out: Int32[] = []
var total = 0
val chain = (n: Int32, xs: Int32[]): Null =>
  {source}.map({callback}).for({terminal})
chain(10, [1, 2, 3])
print("${{total}} ${{length(out)}}")
"#
    )
}

#[test]
fn a_chain_with_one_effectful_step_stays_one_loop() {
    // The `map` result is built only where the chain may not be fused: a step reads what
    // another writes, or the list the loop would read could be the one the last step appends to.
    for (source, callback, terminal, builds) in [
        ("range(0, n)", "x => x * 2", "x => total = total + x", false),
        ("range(0, n)", "x => x * 2", "x => push(out, x)", false),
        ("range(0, n)", "x => x * 2", "x => print(toString(x))", false),
        ("xs", "x => x * 2", "x => total = total + x", false),
        ("range(0, n)", "x => x + total", "x => total = total + x", true),
        ("xs", "x => x * 2", "x => push(out, x)", true),
    ] {
        assert_eq!(builds_a_list(&chain_program(source, callback, terminal)), builds, "{source}: {callback} then {terminal}");
    }
}

#[test]
fn a_total_after_two_effectful_steps_runs_one_step_at_a_time() {
    let source = r#"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
import { sum, product } from "std/array"

val log = (tag: String, x: Int32): Int32 =>
  print("${tag} ${x}")
  return x

print(toString([1, 2, 3].map(x => log("f", x)).map(x => log("g", x)).sum()))
print(toString([1, 2, 3].map(x => log("f", x)).map(x => log("g", x)).product()))
"#;
    let steps = ["f 1", "f 2", "f 3", "g 1", "g 2", "g 3"];
    let want: Vec<String> = steps.iter().chain(["6"].iter()).chain(steps.iter()).chain(["6"].iter()).map(|s| s.to_string()).collect();
    assert_eq!(run(source), want);
}
