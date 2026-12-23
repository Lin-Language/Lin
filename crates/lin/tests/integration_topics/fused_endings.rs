use super::chain_order::builds_a_list;
use super::*;

const ENDINGS: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, filter, for, some, every, find, while } from "std/iter"
import { sum, product, length, min, max, push } from "std/array"
type R = { "a": Int32, "tag": String }
var calls = 0
val count = (x: Int32): Int32 =>
  calls = calls + 1
  return x
val run = (n: Int32, xs: Int32[], fs: Float64[], rs: R[], empty: Int32[]): Null =>
  print(xs.map(x => x * 2).filter(x => x > 2).sum())
  print(xs.map(x => x * 2).product())
  print(empty.map(x => x * 2).sum())
  print(length(xs.filter(x => x > 1)))
  print(length(rs.filter(r => r["a"] > 1)))
  print(length(empty.map(x => x)))
  print(length(range(0, n).map(x => x * 2).filter(x => x % 3 == 0)))
  print(xs.map(x => 10 - x).min())
  print(xs.map(x => 10 - x).max())
  print(min(range(0, n).filter(x => x > 4)))
  val nan = 0.0 / 0.0
  print(fs.map(f => if f > 2.0 then nan else f).min())
  print(fs.map(f => if f < 2.0 then nan else f).min())
  print(fs.map(f => if f < 2.0 then nan else f).max())
  print(xs.map(x => x * 2).some(x => x == 4))
  print(xs.map(x => x * 2).some(x => x == 5))
  print(empty.map(x => x * 2).some(x => x == 5))
  print(xs.map(x => x * 2).every(x => x > 0))
  print(xs.map(x => x * 2).every(x => x < 4))
  print(empty.map(x => x * 2).every(x => x < 4))
  print(xs.map(x => x * 2).find(x => x > 2))
  print(xs.map(x => x * 2).find(x => x > 200))
  print(rs.filter(r => r["a"] > 1).find(r => r["tag"] == "c"))
  print(rs.filter(r => r["a"] > 1).find((r, i) => i == 1))
  print(rs.map(r => r["a"]).find(a => a == 2))
  print(xs.filter(x => x > 1).find((x, i) => i == 1))
  print(xs.filter(x => x > 1).map((x, i) => x * 100 + i).find((x, i) => i == 1))
  print(rs.filter(r => r["a"] > 1).some(r => r["tag"] == "b"))
  var seen: Int32[] = []
  xs.map(x => x * 3).while(x =>
    seen.push(x)
    return x < 6
  )
  print(seen)
  calls = 0
  print(xs.map(x => count(x)).some(x => x == 1))
  print(calls)
  print(xs.map(x => 12 / (x - 9)).every(x => x > 0))
  calls = 0
  print(xs.map(x => count(x)).filter(x => x > 0).sum())
  print(calls)
  return null
var i = 0
while(() =>
  run(20, [1, 2, 3, 4], [1.5, 3.0, 2.0], [{ "a": 1, "tag": "a" }, { "a": 2, "tag": "b" }, { "a": 3, "tag": "c" }], [])
  i = i + 1
  return i < 3
)
"#;

const ENDINGS_ROUND: &str = r#"18
384
0
3
2
0
7
6
9
5
1.5
NaN
NaN
true
false
false
true
false
true
4
null
{"a": 3, "tag": "c"}
{"a": 3, "tag": "c"}
2
3
301
true
[3, 6]
true
4
false
10
4
"#;

const ACCUMULATORS: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, filter, reduce, while } from "std/iter"
import { push, length } from "std/array"
type R = { "a": Int32, "b": Int32 }
type S = { "name": String, "seen": Int32[] }
val run = (n: Int32, xs: Int32[], words: String[]): Null =>
  val init: R = { "a": 0, "b": 0 }
  val n0: Int32 | String = "n"
  print(range(0, n).map(x => x * 2).filter(x => x % 3 == 0).reduce(init, (s, x) => { "a": s["b"], "b": x }))
  print(init)
  print(range(0, 0).map(x => x * 2).reduce(init, (s, x) => { "a": s["b"], "b": x }))
  print(xs.filter(x => x > 1).reduce("", (a, x) => "${a}${x}"))
  print("[${xs.filter(x => x > 100).reduce("", (a, x) => "${a}${x}")}]")
  val start: Int32[] = [9]
  val got = xs.map(x => x + 1).reduce(start, (a, x) =>
    a.push(x)
    return a
  )
  print(got)
  print(start)
  print(xs.map(x => x + 1).reduce([], (a: Int32[], x) => if x > 2 then [x] else a))
  print(xs.map(x => x * 2).reduce(null, (a: Int32 | Null, x) => if a == null || x > a then x else a))
  print(xs.filter(x => x > 100).reduce(null, (a: Int32 | Null, x) => x))
  print(words.map(w => length(w)).reduce(n0, (a: Int32 | String, x) => x))
  print(words.filter(w => length(w) > 1).reduce("", (a, w) => w))
  print(words.filter(w => length(w) > 1).reduce({ "name": "", "seen": [] }, (s: S, w) => { "name": w, "seen": s["seen"] }))
  val m0: { String: Int32 } = {}
  print(xs.map(x => x % 2).reduce(m0, (m, x) =>
    m["k${x}"] = (m["k${x}"] ?? 0) + 1
    return m
  ))
  print(xs.map(x => x % 2).reduce(0, (a: AnyVal, x) => if x == 0 then "even" else x))
  return null
var i = 0
while(() =>
  run(20, [1, 2, 3, 4], ["a", "bb", "ccc"])
  i = i + 1
  return i < 3
)
"#;

const ACCUMULATORS_ROUND: &str = r#"{"a": 30, "b": 36}
{"a": 0, "b": 0}
{"a": 0, "b": 0}
234
[]
[9, 2, 3, 4, 5]
[9, 2, 3, 4, 5]
[5]
8
null
3
ccc
{"name": "ccc", "seen": []}
{"k1": 2, "k0": 2}
even
"#;

const FLATMAPS: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, filter, flatMap, for, reduce, some, every, find, while } from "std/iter"
import { sum, product, length, min, max, push, reverse } from "std/array"
type R = { "n": Int32 }
var log: Int32[] = []
val note = (x: Int32): Int32 =>
  log.push(x)
  return x
val run = (xs: Int32[], rs: R[], words: String[], fs: Float64[]): Null =>
  print(xs.flatMap(x => [x, x + 10]).sum())
  print(xs.flatMap(x => [x, x + 10]).product())
  print(length(xs.flatMap(x => [x, x, x])))
  print(length(xs.flatMap((x): Int32[] => [])))
  print(xs.flatMap((x): Int32[] => []).sum())
  print(length(xs.flatMap(x => if x > 2 then [x] else [])))
  print(xs.flatMap(x => if x > 2 then [x] else []).sum())
  print(xs.flatMap(x => if x > 2 then [] else [x, x]).max())
  print(xs.flatMap(x => if x > 2 then [x] else if x > 1 then [x * 100, x * 200] else []).sum())
  print(xs.flatMap(x => reverse([x, x + 1])).sum())
  print(length(xs.flatMap(x => reverse([x, x + 1]))))
  print(xs.flatMap(x => [x, x + 1]).flatMap(y => [y * 10, y]).sum())
  print(xs.flatMap(x => [x, x + 1]).flatMap(y => if y > 2 then [y] else []).min())
  print(xs.flatMap(x => [x, x, x, x]).flatMap(y => [y, y, y]).sum())
  print(xs.flatMap(x => reverse([x])).flatMap(y => [y, y]).sum())
  print(xs.flatMap((x, i) => [x, i]).map((v, i) => v * 100 + i).sum())
  print(xs.flatMap(x => [x, x + 10]).filter((v, i) => i > 1).map((v, i) => v * 10 + i).max())
  print(xs.flatMap(x => [x, x + 10]).reduce(0, (a, v) => a * 3 + v))
  print(xs.flatMap(x => if x > 1 then [x] else []).reduce(0, (a, v, i) => a * 10 + v + i))
  print(xs.flatMap(x => [x, x + 10]).some(v => v == 12))
  print(xs.flatMap(x => [x, x + 10]).every(v => v > 0))
  print(xs.flatMap(x => [x, x + 10]).find(v => v > 3))
  print(xs.flatMap(x => if x > 2 then [x] else []).find((v, i) => i == 1))
  print(xs.flatMap(x => [x, x + 10]).find(v => v > 300))
  print(rs.flatMap(r => [r, r]).find(r => r["n"] > 1))
  print(rs.flatMap(r => if r["n"] > 1 then [r] else []).map(r => r["n"]).sum())
  print(length(rs.flatMap(r => [r, r])))
  print(words.flatMap(w => [w, "${w}!"]).find(w => length(w) > 2))
  print(words.flatMap(w => if length(w) > 1 then [w] else []).reduce("", (a, w) => "${a}${w}"))
  print(words.flatMap(w => [w, w]).some(w => w == "bb"))
  print(fs.flatMap(f => [f, f + 0.5]).min())
  print(xs.flatMap((x): Float64[] => [x, 1.5]).sum())
  var seen: Int32[] = []
  xs.flatMap(x => [x, x + 10]).for(v => seen.push(v))
  print(seen)
  print(xs.flatMap(x => [x, x + 10]).filter(v => v > 2))
  print(xs.flatMap(x => if x > 2 then [x] else []).map(v => v * 2))
  log = []
  print(xs.flatMap(x => [note(x), note(x + 10)]).sum())
  print(log)
  log = []
  print(xs.flatMap(x => [note(x), note(x + 10)]).map(v => note(v + 100)).sum())
  print(log)
  log = []
  print(xs.flatMap(x => [x, x + 10]).map(v => note(v)).some(v => v == 2))
  print(log)
  log = []
  xs.flatMap(x => if note(x) > 2 then [x] else []).for(v => log.push(v + 1000))
  print(log)
  print(xs.flatMap(x => [x, x + 1]).reduce(0, (a, v) => [a].flatMap(q => [q + v]).sum()))
  return null
var i = 0
while(() =>
  run([1, 2, 3, 4], [{ "n": 1 }, { "n": 2 }, { "n": 3 }], ["a", "bb", "ccc"], [1.5, 3.0])
  i = i + 1
  return i < 3
)
"#;

const FLATMAPS_ROUND: &str = r#"60
576576
12
0
0
2
7
2
607
24
8
264
3
120
20
1628
145
11888
246
true
true
11
4
null
{"n": 2}
5
6
bb!
bbccc
true
1.5
16.0
[1, 11, 2, 12, 3, 13, 4, 14]
[11, 12, 3, 13, 4, 14]
[6, 8]
60
[1, 11, 2, 12, 3, 13, 4, 14]
860
[1, 11, 2, 12, 3, 13, 4, 14, 101, 111, 102, 112, 103, 113, 104, 114]
true
[1, 11, 2, 12, 3, 13, 4, 14]
[1, 2, 3, 4, 1003, 1004]
24
"#;

#[test]
fn endings_after_flat_map_give_the_same_values_in_step_order() {
    let want: Vec<String> = FLATMAPS_ROUND.repeat(3).lines().map(String::from).collect();
    assert_eq!(run(FLATMAPS), want, "plain build");
    if let Some(instrumented) = run_asan_case(FLATMAPS, true, true) {
        assert_eq!(instrumented, want, "ASan + leak detector");
    }
}

#[test]
fn a_written_out_inner_list_is_never_built() {
    for (ty, ending) in [
        ("Int32", ".sum()"),
        ("Int32", ".product()"),
        ("Int32", ".length()"),
        ("Boolean", ".some(x => x == 4)"),
        ("Int32 | Null", ".find(x => x == 4)"),
        ("Int32", ".reduce(0, (a, x) => a + x)"),
    ] {
        for inner in ["x => [x, x + 1]", "x => if x > 1 then [x] else []"] {
            let ending = format!(".flatMap({inner}){ending}");
            let source = ending_program(ty, &ending);
            let source = source.replace("while, range }", "while, range, flatMap }");
            assert!(!builds_a_list(&source), "{ending}");
        }
    }
}

#[test]
fn endings_after_stages_give_the_same_values() {
    let want: Vec<String> = ENDINGS_ROUND.repeat(3).lines().map(String::from).collect();
    assert_eq!(run(ENDINGS), want, "plain build");
    if let Some(instrumented) = run_asan_case(ENDINGS, true, true) {
        assert_eq!(instrumented, want, "ASan + leak detector");
    }
}

#[test]
fn a_reduce_with_a_heap_accumulator_after_stages_gives_the_same_values() {
    let want: Vec<String> = ACCUMULATORS_ROUND.repeat(3).lines().map(String::from).collect();
    assert_eq!(run(ACCUMULATORS), want, "plain build");
    if let Some(instrumented) = run_asan_case(ACCUMULATORS, true, true) {
        assert_eq!(instrumented, want, "ASan + leak detector");
    }
}

/// `chain` around `ending`, over lists whose length is only known at run time.
fn ending_program(ty: &str, ending: &str) -> String {
    format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ map, filter, reduce, some, every, find, while, range }} from "std/iter"
import {{ sum, product, length, min, max }} from "std/array"
val chain = (n: Int32): {ty} =>
  return range(0, n).map(x => x * 2).filter(x => x > 2){ending}
print(toString(chain(5)))
"#
    )
}

#[test]
fn no_ending_builds_the_list_it_consumes() {
    for (ty, ending) in [
        ("Int32", ".sum()"),
        ("Int32", ".product()"),
        ("Int32", ".length()"),
        ("Boolean", ".some(x => x == 4)"),
        ("Boolean", ".every(x => x > 4)"),
        ("Int32 | Null", ".find(x => x == 4)"),
        ("Null", ".while(x => x < 4)"),
        ("String", ".reduce(\"\", (a, x) => \"${{a}}${{x}}\")"),
        ("Int32 | Null", ".reduce(null, (a: Int32 | Null, x) => x)"),
    ] {
        assert!(!builds_a_list(&ending_program(ty, ending)), "{ending}");
    }
}

#[test]
fn a_search_over_a_stage_that_may_fail_still_runs_every_element() {
    let source = r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, some } from "std/iter"
val run = (xs: Int32[]): Boolean => xs.map(x => 10 / x).some(x => x == 10)
print("before")
print(toString(run([1, 0])))
"#;
    let err = run_expecting_fault(source);
    assert!(err.contains("zero"), "{err}");
}

#[test]
fn min_of_a_chain_that_keeps_nothing_fails() {
    let source = r#"import { print } from "std/io"
import { filter } from "std/iter"
import { min } from "std/array"
val run = (xs: Int32[]): Int32 => xs.filter(x => x > 100).min()
print(run([1, 2]))
"#;
    let err = run_expecting_fault(source);
    assert!(err.contains("out of bounds (len 0)"), "{err}");
}

#[test]
fn a_float_fold_is_not_taken_into_a_loop_that_skips_elements() {
    let program = |ty: &str, chain: &str| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ range, map, filter, flatMap, reduce }} from "std/iter"
import {{ sum, product }} from "std/array"
val chain = (xs: Float64[], t: Float64): {ty} =>
  return xs{chain}
print(toString(chain(range(0, 6).map(i => i * 0.5), 1.0)))
"#
        )
    };
    let record = r#".reduce({ "s": 0.0, "c": 0 }, (a, v) => { "s": a["s"] + v, "c": a["c"] + 1 })"#;
    let record_ty = r#"{ "s": Float64, "c": Int32 }"#;
    for keeps in [".filter(x => x > t)", ".flatMap(x => if x > t then [x] else [])"] {
        assert!(builds_a_list(&program("Float64", &format!("{keeps}.sum()"))), "{keeps} sum");
        assert!(builds_a_list(&program("Float64", &format!("{keeps}.product()"))), "{keeps} product");
        assert!(builds_a_list(&program(record_ty, &format!("{keeps}{record}"))), "{keeps} record");
    }
    assert!(!builds_a_list(&program("Float64", ".map(x => x * 2.0).sum()")));
    assert!(!builds_a_list(&program(record_ty, &format!(".map(x => x * 2.0){record}"))));
    assert_eq!(run(&program("Float64", ".filter(x => x > t).sum()")), ["6.0"]);
}
