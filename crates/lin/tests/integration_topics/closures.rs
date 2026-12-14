//! Closures, captured vars, and function values.

#[allow(unused_imports)]
use super::*;

const STRING_RETURN_CLOSURE_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { length } from "std/array"
import { async, await } from "std/async"
val mk = (prefix: String): (Int64) => String => (x: Int64): String => "${prefix}${toString(x % 10)}"
val echo = (s: String): () => String => (): String => s
val pick = (a: String, b: String): (Boolean) => String => (c: Boolean): String => if c then a else b
val fs: ((Int64) => String)[] = [mk("a"), mk("bb")]
val opaque = (g: Function, v: Int64): Int64 => g(v).length()
val e = echo("kept")
val p = pick("yes", "no")
var total: Int64 = 0
range(0, 600).for(i =>
  total = total + fs[i % 2](i).length() + e().length() + p(i % 2 == 0).length()
)
print(toString(total))
print(e())
print(fs[1](37))
print(toString(opaque(fs[0], 5)))
val f1 = fs[1]
print(await(async(() => f1(9))))
print(toString(e() == "kept"))
"#;

#[test]
fn test_string_returning_anonymous_closure_returns_the_owned_string() {
    let out = run(STRING_RETURN_CLOSURE_SRC);
    assert_eq!(out.len(), 6);
    assert_eq!(out[0], "5400");
    assert_eq!(&out[1..], ["kept", "bb7", "2", "bb9", "true"]);
}

#[test]
fn test_string_returning_anonymous_closure_does_not_allocate_or_leak_per_call() {
    let src = STRING_RETURN_CLOSURE_SRC;
    let ir = build_ir(src);
    assert!(!ir.contains("__cls_typedu_"), "the typed entry should be the body itself");
    let few = leak_counts_with_leak_runtime_env(src, "str_ret_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&src.replace("range(0, 600)", "range(0, 1200)"), "str_ret_b", &[]);
    if let (Some((live_a, _)), Some((live_b, _))) = (few, many) {
        assert_eq!(live_a, live_b, "string-returning closures leaked per call");
    }
}

// A capturing closure held in a `frozen` record is sealed, so a worker calling it never frees it
// under the main thread (checked under ASan).
#[test]
fn test_frozen_capturing_closure_called_from_async_thunk() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await, frozen } from "std/async"

type R = { "name": String, "run": (Int32) => Int32 }
val mk = (name: String, k: Int32): R => { "name": name, "run": (x: Int32): Int32 => x + k }
val fz = frozen([mk("a", 1)])
val p = async(() => fz[0]["run"](10))
print(toString(await(p)))
print(toString(fz[0]["run"](30)))
print(toString(fz[0]["run"](40)))
"#);
    assert_eq!(output, vec!["11", "31", "41"]);
}

// Freezing a closure gives it a private copy of its captures: the owner's array stays mutable and
// the frozen closure keeps reading the snapshot.
#[test]
fn test_frozen_closure_captures_are_a_private_copy() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { frozen } from "std/async"

val run = (): Null =>
  val data = [1, 2, 3]
  val g = (): Int32 => data[0]
  val fg = frozen(g)
  data[0] = 99
  print(toString(data[0]))
  print(toString(fg()))
run()
"#;
    for asan in [false, true] {
        if let Some(out) = run_asan_case(src, asan, asan) {
            assert_eq!(out, vec!["99", "1"], "asan={asan}");
        }
    }
}

const STATIC_CLOSURE_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map } from "std/iter"
import { length } from "std/array"
import { async, await, frozen } from "std/async"
val inc = (x: Int64): Int64 => x + 1
val dbl = (x: Int64): Int64 => x * 2
type Op = { "name": String, "run": (Int64) => Int64 }
val ops: Op[] = [{ "name": "inc", "run": inc }, { "name": "dbl", "run": dbl }]
var total: Int64 = 0
range(0, 1000).for(i =>
  val f: (Int64) => Int64 = if i % 2 == 0 then inc else dbl
  total = total + f(i)
)
print(toString(total))
print(toString(inc == inc))
print(toString(inc == dbl))
print(toString(ops[0]["run"](5)))
val spawnRun = (xs: Op[]) => async(() => xs[1]["run"](21))
val p = spawnRun(ops)
print(toString(await(p)))
val fz = frozen(ops)
print(toString(fz[0]["run"](1) + fz[1]["run"](1)))
print(toString([1, 2, 3].map(inc)))
print(toString(toString(inc).length() > 0))
"#;

#[test]
fn test_static_closure_survives_release_transfer_freeze_equality_and_to_string() {
    let out = run(STATIC_CLOSURE_SRC);
    assert_eq!(out, vec!["750000", "true", "false", "6", "42", "4", "[2, 3, 4]", "true"]);
}

#[test]
fn test_static_closure_is_a_constant_not_an_allocation() {
    let ir = build_ir(STATIC_CLOSURE_SRC);
    assert!(ir.contains("@__scls_"), "capture-less function values should be static closure constants");
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
val inc = (x: Int64): Int64 => x + 1
val dbl = (x: Int64): Int64 => x * 2
var total: Int64 = 0
range(0, 600).for(i =>
  val f: (Int64) => Int64 = if i % 2 == 0 then inc else dbl
  val g: (Int64) => Int64 = inc
  total = total + f(i) + g(i)
)
print(toString(total))
"#;
    let few = leak_counts_with_leak_runtime_env(src, "static_closure_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&src.replace("range(0, 600)", "range(0, 1200)"), "static_closure_b", &[]);
    if let (Some((live_a, total_a)), Some((live_b, total_b))) = (few, many) {
        assert_eq!(live_a, live_b, "function values leaked per use");
        assert!(total_b <= total_a + 100, "function values allocated per use: {total_a} vs {total_b}");
    }
}

#[test]
fn test_frozen_closure_capturing_a_var_is_rejected() {
    let err = run_expect_err(
        r#"import { frozen } from "std/async"
var n = 0
val g = () => n
val bump = () => frozen(() => n)
bump()
"#,
    );
    assert!(err.contains("captures mutable variable 'n'"), "{err}");
}

#[test]
fn test_anonymous_closure_scalar_return_is_unboxed() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"
import { for, range } from "std/iter"
val mk = (k: Int64): (Int64) => Int64 => (x: Int64): Int64 =>
  if x > 100 then x - k else x + k
val mkf = (k: Float64): (Float64) => Float64 => (x: Float64): Float64 => x * k
val mkb = (k: Int32): (Int32) => Boolean => (x: Int32): Boolean => x > k
val mku = (k: UInt8): (UInt8) => UInt8 => (x: UInt8): UInt8 => x + k
val widen = (k: Int32): (Int32) => Int64 => (x: Int32): Int32 => x + k
val opaque = (g: Function, v: Int64): Int64 => g(v)
val a = mk(5)
print(toString(a(1)))
print(toString(a(200)))
print(toString(mkf(1.5)(4.0)))
print(toString(mkb(3)(4)))
print(toString(mkb(3)(2)))
print(toString(mku(250u8)(3u8)))
print(toString(widen(1)(41)))
print(toString(opaque(a, 7)))
print(toString(await(async(() => a(10)))))
var acc: Int64 = 0
range(0, 600).for(i => acc = acc + a(i))
print(toString(acc))
"#;
    assert_eq!(run(src), vec!["6", "195", "6.0", "true", "false", "253", "42", "12", "15", "177710"]);
    let few = leak_counts_with_leak_runtime_env(src, "unboxed_ret_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&src.replace("range(0, 600)", "range(0, 1200)"), "unboxed_ret_b", &[]);
    if let (Some((live_a, total_a)), Some((live_b, total_b))) = (few, many) {
        assert_eq!(live_a, live_b, "closure calls leaked per call");
        assert!(total_b <= total_a + 100, "closure calls allocated per call: {total_a} vs {total_b}");
    }
}

#[test]
fn test_anonymous_closure_scalar_return_has_no_result_box_in_ir() {
    let ir = build_ir(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
val mk = (k: Int64): (Int64) => Int64 => (x: Int64): Int64 => (x + k) % 1000003i64
val fs: ((Int64) => Int64)[] = [mk(1), mk(2)]
var total: Int64 = 0
range(0, 10).for(i => total = total + fs[i % 2](i))
print(toString(total))
"#);
    assert!(!ir.contains("__cls_typedu_"), "typed entry should be the body itself");
}

#[test]
fn test_capturing_closure_and_env_share_one_allocation() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { async, await } from "std/async"
val mk = (k: Int64): (Int64) => Int64 => (x: Int64): Int64 => x + k
val mkNamed = (tag: String, k: Int64): (Int64) => String => (x: Int64): String => "${tag}${toString(x + k)}"
val nest = (f: (Int64) => Int64, k: Int64): (Int64) => Int64 => (x: Int64): Int64 => f(x) * k
var total: Int64 = 0
range(0, 600).for(i =>
  val f = mk(i)
  total = total + f(1)
)
print(toString(total))
val g = nest(mk(3), 2)
print(toString(g(4)))
print(mkNamed("t", 5)(6))
val n = mkNamed("w", 1)
print(await(async(() => g(10))))
print(await(async(() => n(1))))
"#;
    assert_eq!(run(src), vec!["180300", "14", "t11", "26", "w2"]);
    let few = leak_counts_with_leak_runtime_env(src, "inline_env_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&src.replace("range(0, 600)", "range(0, 1200)"), "inline_env_b", &[]);
    if let (Some((live_a, total_a)), Some((live_b, total_b))) = (few, many) {
        assert_eq!(live_a, live_b, "closures leaked per creation");
        assert!(total_b - total_a <= 700, "a closure and its env took more than one allocation: {total_a} vs {total_b}");
    }
}

#[test]
fn test_six_capture_closure_cloned_through_async_and_partial_application_release_cleanly() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { async, await } from "std/async"
val mk6 = (a: Int64, b: Int64, c: Int64, d: String, e: Int64, f: Int64): (Int64) => String =>
  (x: Int64): String => "${d}${toString(x + a + b + c + e + f)}"
val add6 = (a: Int64, b: Int64, c: Int64, d: Int64, e: Int64, f: Int64): Int64 => a + b + c + d + e + f
val g = mk6(1, 2, 3, "s", 4, 5)
val p = add6(1, 2, 3, 4, 5,)
var total: Int64 = 0
range(0, 40).for(i =>
  val h = mk6(i, 2, 3, "t", 4, 5)
  val r = await(async(() => h(i)))
  val q = await(async(() => g(i)))
  total = total + p(i)
  print("${r} ${q}")
)
print(toString(total))
"#;
    let out = run(src);
    assert_eq!(out.len(), 41);
    assert_eq!(out[0], "t14 s15");
    let few = leak_counts_with_leak_runtime_env(src, "six_cap_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&src.replace("range(0, 40)", "range(0, 80)"), "six_cap_b", &[]);
    if let (Some((live_a, _)), Some((live_b, _))) = (few, many) {
        assert_eq!(live_a, live_b, "six-capture closures leaked per use");
    }
}

#[test]
fn test_function_values_in_nullable_function_bindings_compare_against_null() {
    // A function literal, named function, generic instantiation, imported function or capturing closure bound to
    // an `F | Null` val / var / record field / array element is non-null; `null` is null; `??` picks accordingly.
    let out = run(r#"import { print } from "std/io"
import { toString, toUpper } from "std/string"
import { push } from "std/array"
type F = (Int32) => Int32
type Holder = { "f": F | Null }

val named = (x: Int32): Int32 => x + 1
val topLambda: F | Null = (x: Int32): Int32 => x * 2
val topNamed: F | Null = named
val topNull: F | Null = null
val ident = <T>(x: T): T => x
val topGeneric: F | Null = ident((x: Int32): Int32 => x - 1)

val show = (label: String, f: F | Null): Null =>
  print("${label}: ${toString(f != null)} ${toString(f == null)}")

show("topLambda", topLambda)
show("topNamed", topNamed)
show("topNull", topNull)
show("topGeneric", topGeneric)

val fallback: F = (x: Int32): Int32 => 100 + x
val pick = (f: F | Null): F => f ?? fallback
print(toString(pick(topLambda)(5)))
print(toString(pick(topNull)(5)))
print(toString((topLambda ?? fallback)(5)))
print(toString((topNull ?? fallback)(5)))

val local = (k: Int32): Null =>
  val lam: F | Null = (x: Int32): Int32 => x + k
  val nm: F | Null = named
  var v: F | Null = (x: Int32): Int32 => x - k
  show("localLambdaCapture", lam)
  show("localNamed", nm)
  show("localVar", v)
  v = null
  show("localVarNull", v)
  val h: Holder = { "f": (x: Int32): Int32 => x + k }
  val h2: Holder = { "f": null }
  show("recordField", h["f"])
  show("recordFieldNull", h2["f"])
  var arr: (F | Null)[] = []
  push(arr, (x: Int32): Int32 => x * k)
  push(arr, null)
  show("array0", arr[0])
  show("array1", arr[1])
  if lam != null then
    print(toString(lam(10)))
  null
local(3)
val impF: ((String) => String) | Null = toUpper
print("imported: ${toString(impF != null)} ${toString(impF == null)} ${(impF ?? toUpper)("ab")}")
"#);
    assert_eq!(out, vec!["topLambda: true false", "topNamed: true false", "topNull: false true", "topGeneric: true false", "10", "105", "10", "105", "localLambdaCapture: true false", "localNamed: true false", "localVar: true false", "localVarNull: false true", "recordField: true false", "recordFieldNull: false true", "array0: true false", "array1: false true", "13", "imported: true false AB"]);
}

#[test]
fn test_function_literal_in_wider_union_bindings_and_top_level_var() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type F = (Int32) => Int32
var tv: F | Null = (x: Int32): Int32 => x + 1
print("${toString(tv != null)} ${toString(tv == null)}")
tv = null
print("${toString(tv != null)} ${toString(tv == null)}")
val ep: ((Int32) => Int32) | Error | Null = (x: Int32): Int32 => x
print(toString(ep != null))
val g: ((Int32) => Int32) | Null = (x: Int32): Int32 => x * 3
if g != null then
  print(toString(g(4)))
val dflt = g ?? ((x: Int32): Int32 => 0)
print(toString(dflt(5)))
"#);
    assert_eq!(out, vec!["true false", "false true", "true", "12", "15"]);
}

// A call of a capture-free local function `val` by name is a direct typed call, from the enclosing function, from a
// nested lambda and from a combinator callback; a local function that captures something, a recursive one, and one
// passed around as a value keep working through the closure.
#[test]
fn test_local_function_val_called_directly_from_nested_lambdas_and_callbacks() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { some, for, map, reduce } from "std/iter"
import { length } from "std/array"
type St = { "arr": Int32, "name": String }
type Tr = { "sts": St[] }

val scan = (trips: Tr[], x: Int32): Int32 =>
  val lastOf = (s: St[]): Int32 => s[length(s) - 1]["arr"]
  val lastName = (s: St[]): String => s[length(s) - 1]["name"]
  val fa = lastOf(trips[0]["sts"])
  val any = trips.some(t => x < lastOf(t["sts"]))
  var hits = 0
  trips.for(t =>
    if lastOf(t["sts"]) > fa then hits = hits + 1
  )
  val names = trips.map(t => lastName(t["sts"]))
  val total = trips.reduce(0, (acc: Int32, t) => acc + lastOf(t["sts"]))
  fa + hits * 100 + total * 10000 + length(names) * 1000000 + (if any then 1 else 0) * 100000000

val withCapture = (k: Int32): Int32 =>
  val addK = (n: Int32): Int32 => n + k
  val twice = (n: Int32): Int32 => addK(addK(n))
  [1, 2, 3].map(x => twice(x)).reduce(0, (a: Int32, b) => a + b)

val countDown = (n: Int32): Int32 =>
  val fact = (m: Int32, acc: Int32): Int32 => if m <= 1 then acc else fact(m - 1, acc * m)
  [n, n - 1].map(v => fact(v, 1)).reduce(0, (a: Int32, b) => a + b)

val asValue = (n: Int32): Int32 =>
  val inc = (v: Int32): Int32 => v + 1
  val fs: ((Int32) => Int32)[] = [inc, inc]
  fs.map(f => f(n)).reduce(0, (a: Int32, b) => a + b) + inc(n)

val ts: Tr[] = [
  { "sts": [{ "arr": 1, "name": "a" }, { "arr": 5, "name": "b" }] },
  { "sts": [{ "arr": 9, "name": "c" }] },
  { "sts": [{ "arr": 3, "name": "d" }, { "arr": 4, "name": "e" }] }
]
print(toString(scan(ts, 4)))
print(toString(withCapture(10)))
print(toString(countDown(5)))
print(toString(asValue(7)))
"##;
    let expected = vec!["103180105", "66", "144", "24"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// #728: closures that escape an anon-record specialisation through a `var` binding or a closure that returns a closure
// keep the argument's original layout.
#[test]
fn test_anon_spec_var_bound_and_curried_closures_keep_the_argument_layout() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
val mk = (o: { "b": Int32 }) =>
  var g = () => [o]
  g
val mk2 = (o: { "b": Int32 }) => () => () => [o]
val mk3 = (o: { "b": Int32 }) =>
  var g = () => [{ "b": 0 }]
  g = () => [o]
  g
print(toString(mk3({ "b": 3, "a": "s" })()[0]["b"]))
print(toString(mk({ "b": 1, "a": "s" })()[0]["b"]))
print(toString(mk2({ "b": 2, "a": "s" })()()[0]["b"]))
"##;
    let expected = vec!["3", "1", "2"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

const RECORD_PARAM_CLOSURE_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { push, length, partition, sortBy } from "std/array"
type Row = { "id": Int32, "region": String, "score": Int32 }
type Id = { "id": Int32 }
val rows: Row[] = []
range(0, 12).for(i => push(rows, { "id": i, "region": "r${toString(i % 3)}", "score": (i * 7) % 10 }))
val above = (limit: Int32): (Row) => Boolean => (r: Row): Boolean => r["score"] >= limit
val named = (r: Row): Boolean => r["id"] % 2 == 0
val narrow = (r: Id): Boolean => r["id"] > 5
val region = (r: Row): String => r["region"]
val preds: ((Row) => Boolean)[] = [above(5), named, narrow]
var hits = 0
range(0, 12).for(i =>
  preds.for(p => if p(rows[i % 12]) then hits = hits + 1)
)
print(toString(hits))
val rs: ((Row) => String)[] = [region]
print(rs[0](rows[4]))
val limit = 4
val parts = rows.partition(r => r["score"] >= limit)
print(toString(length(parts[0])))
print(toString(length(parts[1])))
val ordered = rows.sortBy(r => r["score"] * 100 + r["id"])
print(toString(ordered[0]["id"]))
print(toString(ordered[11]["id"]))
val opaque = (g: Function, r: Row): Boolean => g(r)
print(toString(opaque(above(3), rows[2])))
"#;

#[test]
fn test_typed_closure_entry_record_parameters() {
    // preds: above(5) hits 6 scores, `named` 6 even ids, `narrow` 6 ids above 5.
    let out = run(RECORD_PARAM_CLOSURE_SRC);
    assert_eq!(out, vec!["18", "r1", "7", "5", "0", "7", "true"]);
    assert_eq!(run_rc_exact(RECORD_PARAM_CLOSURE_SRC), out);
}

#[test]
fn test_typed_closure_entry_record_parameters_do_not_box_or_leak() {
    let ir = build_ir(RECORD_PARAM_CLOSURE_SRC);
    assert!(ir.contains("cls_typed"), "a record-parameter closure call should take the typed entry");
    let few = leak_counts_with_leak_runtime_env(RECORD_PARAM_CLOSURE_SRC, "rec_cls_a", &[]);
    let many = leak_counts_with_leak_runtime_env(
        &RECORD_PARAM_CLOSURE_SRC.replace("range(0, 12).for(i =>\n  preds", "range(0, 1200).for(i =>\n  preds"),
        "rec_cls_b",
        &[],
    );
    if let (Some((live_a, _)), Some((live_b, _))) = (few, many) {
        assert_eq!(live_a, live_b, "record-parameter closure calls leaked per call");
    }
}
