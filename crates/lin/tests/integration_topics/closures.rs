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
  return if x > 100 then x - k else x + k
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
  return (x: Int64): String => "${d}${toString(x + a + b + c + e + f)}"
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
  return fa + hits * 100 + total * 10000 + length(names) * 1000000 + (if any then 1 else 0) * 100000000

val withCapture = (k: Int32): Int32 =>
  val addK = (n: Int32): Int32 => n + k
  val twice = (n: Int32): Int32 => addK(addK(n))
  return [1, 2, 3].map(x => twice(x)).reduce(0, (a: Int32, b) => a + b)

val countDown = (n: Int32): Int32 =>
  val fact = (m: Int32, acc: Int32): Int32 => if m <= 1 then acc else fact(m - 1, acc * m)
  return [n, n - 1].map(v => fact(v, 1)).reduce(0, (a: Int32, b) => a + b)

val asValue = (n: Int32): Int32 =>
  val inc = (v: Int32): Int32 => v + 1
  val fs: ((Int32) => Int32)[] = [inc, inc]
  return fs.map(f => f(n)).reduce(0, (a: Int32, b) => a + b) + inc(n)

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
  return g
val mk2 = (o: { "b": Int32 }) => () => () => [o]
val mk3 = (o: { "b": Int32 }) =>
  var g = () => [{ "b": 0 }]
  g = () => [o]
  return g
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

#[test]
fn test_closures_and_var() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val makeCounter = (start: Int32) =>
  var count = start
  return () =>
    count = count + 1
    return count

val c = makeCounter(0)
print(toString(c()))
print(toString(c()))
print(toString(c()))
"#);
    assert_eq!(output, vec!["1", "2", "3"]);
}

// Regression: a closure-local `var` (NOT captured by any inner closure) reassigned inside an
// `if` branch and READ AFTER the branch joins must observe the in-branch write. Previously the
// branch's reassignment was dropped: the surrounding block "restored" the slot's pre-block temp
// (it only preserved slots a stmt DEFINED, not ones a `LocalSet` REASSIGNED), and even with the
// mapping kept, a plain SSA temp could not model release-old / per-branch ownership at the join.
// The slot read after the `if` therefore saw its INITIAL value (`length(sts)` was always 0 →
// `[0, 0, 0]` instead of `[2, 2, 2]`). The fix routes such owning vars through a heap cell and
// preserves block reassignments. The captured-outer var (`g`) was unaffected (already a cell).
#[test]
fn test_closure_local_var_reassigned_in_if_read_after_join() {
    let output = run(r#"import { for } from "std/iter"
import { length, push } from "std/array"
import { print } from "std/io"
import { toString } from "std/string"
val run = (): Null =>
  val groups = [[10,11],[20,21],[30,31]]
  var g = 0
  var out: Int32[] = []
  ["a","b","c"].for(id =>
    var sts: Int32[] = []
    if g < length(groups) then
      sts = groups[g]
      g = g + 1
    push(out, length(sts))
  )
  print("${toString(out)}")
run()
"#);
    assert_eq!(output, vec!["[2, 2, 2]"]);
}

// Regression (narrowed variant): when the branch condition becomes false partway through the
// loop, later iterations must read the closure-local var's INITIAL value (the empty `[]`, length
// 0), and the in-branch writes from the earlier iterations must NOT bleed across iterations
// (each invocation re-initialises `sts`). Exercises both the then and else join edges.
#[test]
fn test_closure_local_var_reassigned_in_if_else_edge() {
    let output = run(r#"import { for } from "std/iter"
import { length, push } from "std/array"
import { print } from "std/io"
import { toString } from "std/string"
val run = (): Null =>
  val groups = [[10,11],[20,21],[30,31]]
  var g = 0
  var out: Int32[] = []
  ["a","b","c","d","e"].for(id =>
    var sts: Int32[] = []
    if g < length(groups) then
      sts = groups[g]
      g = g + 1
    push(out, length(sts))
  )
  print("${toString(out)}")
run()
"#);
    assert_eq!(output, vec!["[2, 2, 2, 0, 0]"]);
}

// Regression: a locally-defined TCO function that also captures outer vars/params must not
// capture ITS OWN forward-declared slot. Previously the checker added the function's own binding
// slot to its captures set (var_scope_depth < fn_entry_depth for the body's block scope), causing
// the closure env to contain a phantom 6th capture with no corresponding value — the capdesc said
// 6 entries but the env only stored 5, causing an OOB read on the 6th capture slot. The fix
// suppresses self-capture by excluding the current function's own forward-declared slot.
#[test]
fn test_local_tco_fn_with_captured_var_does_not_self_capture() {
    // searchDay-style: inner TCO function that captures outer vars + recurses on itself.
    // If self-capture were happening, the closure descriptor would have one more entry than
    // the actual env, causing a segfault / misaligned-pointer panic on the phantom slot.
    let output = run(r#"import { print } from "std/io"
import { push } from "std/array"
import { toString } from "std/string"
val run = (maxI: Int32): Int32 =>
  var acc = 0
  val step = (i: Int32): Int32 =>
    return if i >= maxI then acc
    else
      acc = acc + i
      step(i + 1)
  return step(0)
print(toString(run(5)))
"#);
    assert_eq!(output, vec!["10"]);

    // Also test with multiple captured values to exercise the specific capdesc/env size mismatch.
    let output2 = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val outer = (base: Int32, limit: Int32): Int32 =>
  var total = base
  val iter = (i: Int32): Int32 =>
    return if i >= limit then total
    else
      total = total + i
      iter(i + 1)
  return iter(0)
print(toString(outer(10, 5)))
"#);
    assert_eq!(output2, vec!["20"]);
}

// Regression (escape safety): a `var n` cell captured by a closure that is RETURNED from its
// creating function ESCAPES — the closure (and thus the cell) outlives the call. The lowerer
// must NOT free this cell at scope exit; doing so would be a use-after-free when the returned
// closure is later invoked. This counter factory must still increment correctly across calls.
#[test]
fn test_escaping_captured_cell_not_freed() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val mk = () =>
  var n = 0
  return () =>
    n = n + 1
    return n
val c = mk()
print(toString(c()))
print(toString(c()))
print(toString(c()))
"#);
    assert_eq!(output, vec!["1", "2", "3"]);
}

#[test]
fn test_captured_var_array_inplace_push_in_for() {
    // Repro 1 (natural form): a captured `var` array mutated in place by `push` inside a `.for`
    // loop accumulates correctly across iterations (the heap slot is shared by reference, ADR-024).
    // `push` is in-place and returns Null, so the accumulator is NOT reassigned — `push(acc, x)`,
    // not `acc = push(acc, x)` (the latter would assign Null, a genuine — and correct — type error).
    let output = run(r#"import { range, for } from "std/iter"
import { push, length } from "std/array"
import { print } from "std/io"
import { toString } from "std/string"

var acc: Int32[] = []
range(0, 5).for(i => push(acc, i * 10))
print(toString(length(acc)))
print(toString(acc))
"#);
    assert_eq!(output, vec!["5", "[0, 10, 20, 30, 40]"]);
}

#[test]
fn test_bare_string_literal_refines_to_literal_union() {
    // A bare string literal narrows to a member of an expected closed string-literal union
    // (ADR-010 pushdown, extended from a single `StrLit` to a union of them) — in val-binding,
    // argument, and return positions. Previously the literal stayed `String` and was rejected
    // against the union target ("got String"). A non-member literal is still an error.
    let output = run(r#"import { print } from "std/io"

type Dir = "north" | "south" | "east" | "west"

val opposite = (d: Dir): Dir =>
  return if d == "north" then "south"
  else if d == "south" then "north"
  else if d == "east" then "west"
  else "east"

val start: Dir = "north"
print(opposite(start))
print(opposite("east"))
"#);
    assert_eq!(output, vec!["south", "west"]);

    // Non-member literal is rejected against the union (val-binding position).
    let err = run_expect_err(r#"type Dir = "north" | "south"
val d: Dir = "up"
"#);
    assert!(err.contains("north") && err.contains("up"), "expected union-mismatch error, got: {err}");
}

#[test]
fn test_object_index_by_partial_literal_union_keeps_null() {
    // Soundness counterpart: when the key-type union has a literal that is NOT a field of the
    // record, the access genuinely might miss, so the safe-bracket `Null` stays. The result
    // collapses duplicates (`Boolean | Null`, not `Boolean | Boolean | Null`) but still carries
    // `Null`, so a bare `: Boolean` return is correctly rejected.
    let err = run_expect_err(r#"type Two = "a" | "z"
type Rec = { "a": Boolean, "b": Boolean }
val f = (r: Rec, k: Two): Boolean => r[k]
"#);
    assert!(err.contains("Boolean | Null"), "expected collapsed `Boolean | Null`, got: {err}");
}

#[test]
fn test_empty_object_literal_rejects_non_key_k_and_supports_partial_application() {
    // ADR-026 review regression: with `{}` no longer pinning `K`, another argument must not bind
    // it to a non-key type (these used to panic codegen or build silently).
    for (call, key) in [
        ("h({}, 1.5, 1)", "Float64"),
        ("h({}, true, 1)", "Boolean"),
        ("put({}, [1, 2], 2)", "Int32[]"),
    ] {
        let err = run_expect_err(&format!(
            "val h = <K, V>(m: {{ K: V }}, k: K, d: V): V | Null => m[k]\nval put = <K, V>(m: {{ K: V }}, k: K, v: V): Null => m[k] = v\nval x = {call}\n"
        ));
        assert!(
            err.contains("a map key must be String or an integer type") && err.contains(key),
            "expected non-key rejection for {call}, got: {err}"
        );
    }
    // Partial application over a `{}` falls back to `K = String, V = AnyVal`.
    let out = run(r#"import { print } from "std/io"
val put = <K, V>(m: { K: V }, k: K, v: V): Int32 =>
  m[k] = v
  return 0
val p = put({},)
print(p("x", 4))
"#);
    assert_eq!(out, vec!["0"]);
}

#[test]
fn test_entries_callback_non_inlinable_over_int_keyed_map() {
    // ADR-026 review regression: a NON-inlinable callback (a closure returned by a call) sends
    // `entries(m, f)` through the type-erased generic body, which must dispatch the map lookup on
    // the runtime key tag (it used to read the UInt8 key box as a String and segfault).
    let out = run(r#"import { print } from "std/io"
import { entries } from "std/object"
import { toString } from "std/string"

var m: { UInt8: Float64 } = {}
m[3] = 1.5
m[10] = 2.25
val mk = (n: Int32): ([UInt8, Float64]) => Null => (p: [UInt8, Float64]) => print("${ toString(p[0] + 1) } ${ toString(p[1] * 2.0) }")
m.entries(mk(100))

type Point = { "x": Int32, "y": Int32 }
var pm: { String: Point } = {}
pm["a"] = { "x": 1, "y": 2 }
val mkP = (n: Int32): ([String, Point]) => Null => (p: [String, Point]) => print("${ p[0] } ${ toString(p[1]["x"] + p[1]["y"] + n) }")
pm.entries(mkP(100))

var im: { Int32: String } = {}
im[-4] = "neg"
val mkI = (n: Int32): ([Int32, String]) => Null => (p: [Int32, String]) => print("${ toString(p[0] * n) } ${ p[1] }")
im.entries(mkI(2))
"#);
    assert_eq!(out, vec!["4 3.0", "11 4.5", "a 103", "-8 neg"]);
}

#[test]
fn test_multiple_closures_share_var() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val makePair = () =>
  var count = 0
  val inc = () =>
    count = count + 1
    return count
  val dec = () =>
    count = count - 1
    return count
  return [inc, dec]

val pair = makePair()
val inc = pair[0]
val dec = pair[1]
print(toString(inc()))
print(toString(inc()))
print(toString(dec()))
"#);
    assert_eq!(output, vec!["1", "2", "1"]);
}

#[test]
fn test_objlit_field_closure_captures_var_escapes() {
    // Regression: a closure that captures a `var` cell and is stored into an OBJECT-LITERAL
    // FIELD, then escapes (the object is returned from the constructing fn). The object's
    // tagged-payload retain did not handle TAG_FUNCTION, so the constructing frame's
    // `lin_closure_release` freed the closure (and its captured-var cell) while the escaping
    // object still held it — a use-after-free (SIGSEGV). The bare-return and array-element
    // forms (see test_multiple_closures_share_var) already worked; only the object field was
    // broken. Must increment correctly across calls (1, then 2).
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

type Counter = { "inc": () => Int32 }
val mk = (): Counter =>
  var n = 0
  return { "inc": (): Int32 =>
             n = n + 1
             return n }

val c = mk()
print(toString(c["inc"]()))
print(toString(c["inc"]()))
"#);
    assert_eq!(output, vec!["1", "2"]);
}

#[test]
fn test_imported_closure_val_call_callback_and_store() {
    let proj = TempProject::new("closure_val", &[(
        "lib.lin",
        "export val makeAdder = (n: Int64): ((Int64) => Int64) => (x: Int64): Int64 => x + n\n\
         export val add1 = makeAdder(1)\n\
         export val k = 10\n\
         export val addK = makeAdder(k)\n\
         export val inc = (x: Int64): Int64 => x + 1\n",
    )]);
    let main = format!(r#"import {{ print }} from "std/io"
import {{ map }} from "std/iter"
import {{ toString }} from "std/string"
import {{ add1, addK, inc }} from "{}"
print(toString(add1(5)))
print(toString(addK(5)))
print(toString(inc(5)))
print(toString([1, 2].map(add1)))
val g = add1
print(toString(g(1)))
"#, proj.path("lib"));
    assert_eq!(run(&main), vec!["6", "15", "6", "[2, 3]", "2"]);
}

#[test]
fn test_imported_closure_vals_in_import_cycle() {
    let proj = TempProject::new("closure_cycle", &[
        ("a.lin", "import { bAdd } from \"./b\"\n\
                   export val makeAdder = (n: Int64): ((Int64) => Int64) => (x: Int64): Int64 => x + n\n\
                   export val aAdd = makeAdder(1)\n\
                   export val useB = (x: Int64): Int64 => bAdd(x)\n"),
        ("b.lin", "import { aAdd, makeAdder } from \"./a\"\n\
                   export val bAdd: (Int64) => Int64 = makeAdder(10)\n\
                   export val viaA = (x: Int64): Int64 => aAdd(x)\n"),
    ]);
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ useB }} from "{}"
import {{ viaA }} from "{}"
print(toString(useB(1)))
print(toString(viaA(1)))
"#, proj.path("a"), proj.path("b"));
    assert_eq!(run(&main), vec!["11", "2"]);
}

#[test]
fn test_imported_closure_val_capturing_a_string_called_from_four_tasks() {
    let proj = TempProject::new("closure_capture_hammer", &[(
        "lib.lin",
        "import { length } from \"std/array\"\n\
         import { toString } from \"std/string\"\n\
         export val makeProbe = (s: String): ((Int64) => Int64) => (n: Int64): Int64 => [s, s].length() + n\n\
         export val probe = makeProbe(toString(12345))\n",
    )]);
    let main = format!(r#"import {{ print }} from "std/io"
import {{ async, await }} from "std/async"
import {{ map, range, reduce }} from "std/iter"
import {{ toString }} from "std/string"
import {{ probe }} from "{}"
val work = (): Int64 => range(0, 200000).reduce(0, (acc: Int64, i: Int32): Int64 => acc + probe(0))
val ps = [async(work), async(work), async(work), async(work)]
print(toString(ps.map(p => await(p))))
"#, proj.path("lib"));
    assert_eq!(run(&main), vec!["[400000, 400000, 400000, 400000]"]);
}

#[test]
fn test_closures_inside_imported_aggregate_vals_called_from_four_tasks() {
    let proj = TempProject::new("closure_in_aggregate", &[(
        "lib.lin",
        "import { length } from \"std/array\"\n\
         import { toString } from \"std/string\"\n\
         export type Api = { \"f\": (Int64) => Int64 }\n\
         export val makeProbe = (s: String): ((Int64) => Int64) => (n: Int64): Int64 => [s, s].length() + n\n\
         export val handlers: ((Int64) => Int64)[] = [makeProbe(toString(12345)), makeProbe(toString(678))]\n\
         export val api: Api = { \"f\": makeProbe(toString(99)) }\n",
    )]);
    let main = format!(r#"import {{ print }} from "std/io"
import {{ async, await }} from "std/async"
import {{ map, range, reduce }} from "std/iter"
import {{ toString }} from "std/string"
import {{ handlers, api }} from "{}"
val work = (): Int64 => range(0, 200000).reduce(0, (acc: Int64, i: Int32): Int64 => acc + handlers[0](0) + handlers[1](0) + api["f"](0))
val ps = [async(work), async(work), async(work), async(work)]
print(toString(ps.map(p => await(p))))
"#, proj.path("lib"));
    assert_eq!(run(&main), vec!["[1200000, 1200000, 1200000, 1200000]"]);
}

#[test]
fn test_cyclic_closure_value_initialisation_across_modules_is_a_compile_error() {
    let proj = TempProject::new("closure_value_cycle", &[
        ("a.lin", "import { bAdd } from \"./b\"\n\
                   export val aAdd: (Int64) => Int64 = bAdd\n"),
        ("b.lin", "import { aAdd } from \"./a\"\n\
                   export val bAdd: (Int64) => Int64 = aAdd\n"),
    ]);
    let main = format!(r#"import {{ aAdd }} from "{}"
aAdd(1)
"#, proj.path("a"));
    let err = run_expect_err(&main);
    assert!(err.contains("circular import"), "got: {err}");
}

#[test]
fn test_replace_of_imported_closure_val() {
    let proj = TempProject::new("val_replace", &[
        ("lib.lin", "export val makeAdder = (n: Int64): ((Int64) => Int64) => (x: Int64): Int64 => x + n\n\
                     export val add1 = makeAdder(1)\n\
                     export val twice = (x: Int64): Int64 => add1(add1(x))\n"),
    ]);
    let fixture = proj.0.join("mock.test.lin");
    fs::write(&fixture, format!(r#"import {{ expect, toBe, test, suite, run }} from "std/test"
import {{ add1, twice }} from "{}"
replace add1 = (x: Int64): Int64 => x + 100
val s = suite("replace closure val", [
  test("direct call and a sibling's call see the mock", () =>
    [
      expect(add1(1)).toBe(101),
      expect(twice(1)).toBe(201)
    ]
  )
])
run(s)
"#, proj.path("lib"))).unwrap();
    let out = lin_cmd()
        .args(["test", fixture.to_str().unwrap()])
        .current_dir(workspace_root())
        .output()
        .expect("failed to invoke lin test");
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn test_imported_generic_forwards_callback_to_sibling_generic() {
    // An exported generic that forwards its callback to a sibling generic whose body closes over
    // that callback builds and runs when called from another module.
    let dir = std::env::temp_dir().join(format!("lin_fwdcb_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("lib.lin"),
        "import { reduce } from \"std/iter\"\n\
         val countIf = <T>(xs: T[], f: (T) => Boolean): Int32 =>\n  return \
           xs.reduce(0, (acc, x) => if f(x) then acc + 1 else acc)\n\
         export val countMatching = <T>(xs: T[], f: (T) => Boolean): Int32 => countIf(xs, f)\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ countMatching }} from "{}/lib"
val big = (x: Int32): Boolean => x > 1
print(toString(countMatching([1, 2, 3], x => x > 1)))
print(toString(countMatching([1, 2, 3], big)))
print(toString(countMatching(["a", "b", "a"], s => s == "a")))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["2", "2", "2"]);
}

#[test]
fn test_imported_generic_self_tail_call_swapping_callbacks() {
    // An exported generic that tail-calls itself with its callbacks swapped builds and runs
    // when called from another module.
    let dir = std::env::temp_dir().join(format!("lin_swapcb_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("lib.lin"),
        "export val go = <T>(f: (T) => T, g: (T) => T, n: Int32, acc: T): T =>\n  \
           return if n <= 0 then acc else go(g, f, n - 1, f(acc))\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ go }} from "{}/lib"
print(toString(go(x => x + 1, x => x * 2, 3, 1)))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["5"]);
}

#[test]
fn test_dot_call_callback_annotation_checked() {
    // GENERAL regression (independent of the index feature): the DOT-application path now runs the
    // same argument-compatibility check the PREFIX path does, so a wrong callback PARAM ANNOTATION
    // in dot form — `[1,2,3].map((x: String) => x)` — is rejected. Previously the annotation was
    // silently ignored and the program type-checked.
    let err = run_expect_err(r#"import { print } from "std/io"
import { map } from "std/iter"
import { toString } from "std/string"
print(toString([1, 2, 3].map((x: String) => x)))
"#);
    assert!(
        !err.is_empty() && (err.contains("String") || err.contains("expected")),
        "expected a callback-arg mismatch diagnostic for the dot form, got: {}",
        err
    );

    // POSITIVE guards — all must STILL type-check and run:
    //  * an unannotated callback param that infers from the receiver,
    //  * a CORRECT annotation,
    //  * a SHORTER-arity callback accepted where the indexed `(x, i)` shape is expected
    //    (arity-width subtyping must survive the new gate).
    let output = run(r#"import { print } from "std/io"
import { map } from "std/iter"
import { toString } from "std/string"
print(toString([1, 2, 3].map(x => x)))
print(toString([1, 2, 3].map((x: Int32) => x * 2)))
print(toString([1, 2, 3].map((x, i) => x + i)))
"#);
    assert_eq!(output, vec!["[1, 2, 3]", "[2, 4, 6]", "[1, 3, 5]"]);
}

#[test]
fn test_generic_callback_param_back_inference() {
    // A generic function pins its type parameter `T` from a (type-pinning) argument and that
    // concrete type must be BACK-INFERRED into an UNANNOTATED callback parameter's body. Closes the
    // under-checking hole where `sort`'s `cmp` params stayed unconstrained when unannotated.

    // HOLE A — `sort(xs, (a, b) => a["x"])` over `Int32[]`: `a` is now `Int32`, so indexing it is a
    // genuine type error (previously type-checked because the param was left free).
    let err = run_expect_err(r#"import { sort } from "std/array"
val run = (): Null =>
  val xs: Int32[] = [3, 1, 2]
  val s = sort(xs, (a, b) => a["x"])
  null
run()
"#);
    assert!(
        err.contains("cannot index into `Int32`"),
        "case A should error: callback param `a` must be Int32, got: {}",
        err
    );

    // HOLE B — proof the param is constrained: `val z: String = a` must reject `a` (Int32).
    let err = run_expect_err(r#"import { sort } from "std/array"
val run = (): Null =>
  val xs: Int32[] = [3, 1, 2]
  val s = sort(xs, (a, b) =>
    val z: String = a
    return 0)
  null
run()
"#);
    assert!(
        err.contains("String") && err.contains("Int32"),
        "case B should error: `a` (Int32) is not String, got: {}",
        err
    );

    // map/filter over an `Int32[]` literal back-infer the element param identically (dot-call path).
    let err = run_expect_err(r#"import { print } from "std/io"
import { map } from "std/iter"
import { toString } from "std/string"
print(toString([1, 2, 3].map(x => x["k"])))
"#);
    assert!(
        err.contains("cannot index into `Int32`"),
        "map callback param `x` must be Int32, got: {}",
        err
    );

    // POSITIVE guards — all must STILL type-check and run:
    //  * unannotated combinator callbacks over concrete element types,
    //  * `sortBy` whose keyFn returns a DIFFERENT type than the element (the generic `U` is solved
    //    from the body, not pinned — must not be forced into a strict mismatch),
    //  * `reduce` whose accumulator `U` is pinned by `init`,
    //  * `[].sort(cmp)` over an EMPTY literal (`T = Never`, no element to constrain — the body must
    //    fall back to inference, not be rejected as "Sub to Never and Never").
    let output = run(r#"import { print } from "std/io"
import { map, filter, reduce } from "std/iter"
import { sort, sortBy } from "std/array"
import { toString } from "std/string"
val xs: Int32[] = [3, 1, 2]
print(toString(xs.map(x => x * 2)))
print(toString(xs.filter(x => x % 2 == 1)))
print(toString(xs.reduce(0, (acc, x) => acc + x)))
print(toString(sortBy(xs, n => n % 3)))
val empty: Int32[] = []
print(toString(empty.sort((a, b) => a - b)))
"#);
    assert_eq!(
        output,
        vec!["[6, 2, 4]", "[3, 1]", "6", "[3, 1, 2]", "[]"],
        "valid generic-callback programs must still type-check and run"
    );
}

// Inside a parenthesised lambda body, a multi-statement `if`-then block must keep ALL its
// statements (the ADR-001 newline-suppression bug used to drop all but the first, making the
// rest run unconditionally). The offside rule (column > the `if` keyword) delimits the block.
#[test]
fn test_multi_statement_if_then_in_inline_lambda() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

var hits = 0
val run = (): Null =>
  range(0, 3).for(i =>
    if i == 0 then
      hits = hits + 1
      hits = hits + 10
      hits = hits + 100
  )
run()
print(toString(hits))
"#);
    // Only i == 0 runs the three statements: 1 + 10 + 100 == 111.
    assert_eq!(output, vec!["111"]);
}

// The statement AFTER a nested multi-statement `if` (dedented to the if's column) belongs to
// the enclosing lambda body and runs every iteration; the if-block statements run only when the
// condition holds. Distinguishes "swallowed too little" from "swallowed too much".
#[test]
fn test_statements_after_nested_if_in_inline_lambda() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

var a = 0
var b = 0
val run = (): Null =>
  range(0, 2).for(i =>
    if i == 0 then
      a = a + 1
      a = a + 10
    b = b + 100
  )
run()
print(toString(a))
print(toString(b))
"#);
    // a: only i == 0 → 1 + 10 == 11. b: both iterations → 200.
    assert_eq!(output, vec!["11", "200"]);
}

// The statement AFTER a `match` inside a parenthesised lambda body (dedented to the body level)
// must NOT be swallowed into the last arm — it runs every iteration. Distinguishes "swallowed
// too little" (arms truncated) from "swallowed too much" (trailing stmt eaten as an arm body).
#[test]
fn test_statements_after_match_in_inline_lambda() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

range(0, 2).for(i =>
  val r = match i
    is 0 => 10
    else => 20
  print(toString(r))
)
"#);
    // Each iteration prints the match result; `print` is after the match, not an arm.
    assert_eq!(output, vec!["10", "20"]);
}

// Wave C: find/some/every called with a NAMED no-capture function (not an inline lambda) are
// devirtualized — the predicate is substituted directly into a per-callback specialization. This
// pins correctness across: two distinct named predicates on the same HOF (two specs), the no-match
// path, AND a capturing-lambda call (must keep the old indirect path and stay correct).
#[test]
fn test_wavec_named_callback_devirt_find_some_every() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { find, some, every } from "std/iter"

val isEven = (x: Int32) => x % 2 == 0
val isBig = (x: Int32) => x > 100

val xs = [1, 3, 5, 6, 7, 8]
print(toString(find(xs, isEven)))    // 6  (devirt → @isEven)
print(toString(find(xs, isBig)))     // null (devirt, no match)
print(toString(some(xs, isEven)))    // true
print(toString(every(xs, isEven)))   // false
print(toString(every(xs, isBig)))    // false
var threshold = 4
print(toString(find(xs, x => x > threshold)))   // 5 (capturing lambda — old path)
"#);
    assert_eq!(output, vec!["6", "null", "true", "false", "false", "5"]);
}

#[test]
fn test_user_generic_hof_named_callback_devirt() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map } from "std/iter"
import { sortBy, partition, findIndex, length } from "std/array"

val triple = (v: Int64): Int64 => v * 3 % 1000003 + 1
val dec = (v: Int64): Int64 => v - 1
val applyN = <T>(f: (T) => T, n: Int32, x: T): T =>
  var acc: T = x
  range(0, n).for(i =>
    acc = f(acc)
  )
  return acc
val keep = <T>(f: (T) => T): (T) => T => f
val twice = <T>(f: (T) => T, x: T): T => f(f(x))
val apply1 = <T>(f: (T) => T, x: T): T => twice(f, x)
val withIndex = <T>(f: (T) => T, x: T): T => f(x)

type P = { "n": Int32 }
val key = (p: P): Int32 => p["n"]
val big = (p: P): Boolean => p["n"] > 1

print(toString(applyN(triple, 1000, 7)))
print(toString(applyN(dec, 5, 10)))
print(toString(keep(dec)(5)))
print(toString(apply1(triple, 2)))
print(toString(withIndex(dec, 1)))
val ps = [{ "n": 3 }, { "n": 1 }, { "n": 2 }]
print(toString(sortBy(ps, key).map(p => p["n"])))
print(toString(findIndex(ps, big)))
print(toString(partition(ps, big)[0].length()))
"#);
    assert_eq!(
        output,
        vec!["49118", "5", "4", "22", "0", "[1, 2, 3]", "0", "2"]
    );
}

#[test]
fn test_user_nongeneric_hof_callback_devirt() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"

val triple = (v: Int64): Int64 => v * 3 % 1000003 + 1
val dec = (v: Int64): Int64 => v - 1
val applyN = (f: (Int64) => Int64, n: Int32, x: Int64): Int64 =>
  var acc: Int64 = x
  range(0, n).for(i =>
    acc = f(acc)
  )
  return acc
val twice = (f: (Int64) => Int64, x: Int64): Int64 => f(f(x))
val viaTwice = (f: (Int64) => Int64, x: Int64): Int64 => twice(f, x)
val keep = (f: (Int64) => Int64): (Int64) => Int64 => f
val countdown = (f: (Int64) => Int64, n: Int64): Int64 =>
  return if n <= 0 then 0 else f(n) + countdown(f, n - 1)
val both = (f: (Int64) => Int64, g: (Int64) => Int64, x: Int64): Int64 => g(f(x))
val shortCb = (f: (Int64, Int64) => Int64, x: Int64): Int64 => f(x, 1)

print(toString(applyN(triple, 1000, 7)))
print(toString(applyN((v: Int64): Int64 => v + 2, 10, 1)))
print(toString(applyN(dec, 5, 10)))
print(toString(viaTwice(triple, 2)))
print(toString(viaTwice((v: Int64): Int64 => v * 2, 5)))
print(toString(keep(dec)(5)))
print(toString(keep((v: Int64): Int64 => v * 10)(5)))
print(toString(countdown(dec, 4)))
print(toString(both(dec, triple, 4)))
val k = 7
print(toString(applyN((v: Int64): Int64 => v + k, 3, 0)))
print(toString(shortCb((a: Int64, b: Int64): Int64 => a - b, 9)))
"#);
    assert_eq!(
        output,
        vec!["49118", "21", "5", "22", "20", "4", "50", "6", "10", "21", "8"]
    );
}

#[test]
fn test_lambda_callback_specs_do_not_consume_type_budget() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
val app = <T>(f: (T) => T, x: T): T => f(x)
print(toString(app((v: Int32): Int32 => v + 0, 1)))
print(toString(app((v: Int32): Int32 => v + 1, 1)))
print(toString(app((v: Int32): Int32 => v + 2, 1)))
print(toString(app((v: Int32): Int32 => v + 3, 1)))
print(toString(app((v: Int32): Int32 => v + 4, 1)))
print(toString(app((v: Int32): Int32 => v + 5, 1)))
print(toString(app((v: Int32): Int32 => v + 6, 1)))
print(toString(app((v: Int32): Int32 => v + 7, 1)))
print(toString(app((v: Int32): Int32 => v + 8, 1)))
print(toString(app((v: Int32): Int32 => v + 9, 1)))
print(toString(app((v: Int32): Int32 => v + 10, 1)))
print(toString(app((v: Int32): Int32 => v + 11, 1)))
print(toString(app((v: Int32): Int32 => v + 12, 1)))
print(toString(app((v: Int32): Int32 => v + 13, 1)))
print(toString(app((v: Int32): Int32 => v + 14, 1)))
print(toString(app((v: Int32): Int32 => v + 15, 1)))
print(toString(app((v: Int32): Int32 => v + 16, 1)))
print(toString(app((v: Int32): Int32 => v + 17, 1)))
print(toString(app((v: Int32): Int32 => v + 18, 1)))
print(toString(app((v: Int32): Int32 => v + 19, 1)))
print(toString(app((v: Int32): Int32 => v + 20, 1)))
print(toString(app((v: Int32): Int32 => v + 21, 1)))
print(toString(app((v: Int32): Int32 => v + 22, 1)))
print(toString(app((v: Int32): Int32 => v + 23, 1)))
print(toString(app((v: Int32): Int32 => v + 24, 1)))
print(toString(app((v: Int32): Int32 => v + 25, 1)))
print(toString(app((v: Int32): Int32 => v + 26, 1)))
print(toString(app((v: Int32): Int32 => v + 27, 1)))
print(toString(app((v: Int32): Int32 => v + 28, 1)))
print(toString(app((v: Int32): Int32 => v + 29, 1)))
print(toString(app((v: Int32): Int32 => v + 30, 1)))
print(toString(app((v: Int32): Int32 => v + 31, 1)))
print(toString(app((v: Int32): Int32 => v + 32, 1)))
print(toString(app((v: Int32): Int32 => v + 33, 1)))
print(toString(app((v: Int32): Int32 => v + 34, 1)))
print(toString(app((v: Int32): Int32 => v + 35, 1)))
print(toString(app((v: Int32): Int32 => v + 36, 1)))
print(toString(app((v: Int32): Int32 => v + 37, 1)))
print(toString(app((v: Int32): Int32 => v + 38, 1)))
print(toString(app((v: Int32): Int32 => v + 39, 1)))
print(toString(app((v: Int32): Int32 => v + 40, 1)))
print(toString(app((v: Int32): Int32 => v + 41, 1)))
print(toString(app((v: Int32): Int32 => v + 42, 1)))
print(toString(app((v: Int32): Int32 => v + 43, 1)))
print(toString(app((v: Int32): Int32 => v + 44, 1)))
print(toString(app((v: Int32): Int32 => v + 45, 1)))
print(toString(app((v: Int32): Int32 => v + 46, 1)))
print(toString(app((v: Int32): Int32 => v + 47, 1)))
print(toString(app((v: Int32): Int32 => v + 48, 1)))
print(toString(app((v: Int32): Int32 => v + 49, 1)))
print(toString(app((v: Int32): Int32 => v + 50, 1)))
print(toString(app((v: Int32): Int32 => v + 51, 1)))
print(toString(app((v: Int32): Int32 => v + 52, 1)))
print(toString(app((v: Int32): Int32 => v + 53, 1)))
print(toString(app((v: Int32): Int32 => v + 54, 1)))
print(toString(app((v: Int32): Int32 => v + 55, 1)))
print(toString(app((v: Int32): Int32 => v + 56, 1)))
print(toString(app((v: Int32): Int32 => v + 57, 1)))
print(toString(app((v: Int32): Int32 => v + 58, 1)))
print(toString(app((v: Int32): Int32 => v + 59, 1)))
print(app((s: String): String => "${s}!", "late"))
print(toString(app((b: Boolean): Boolean => !b, true)))
"#;
    let (stderr, out) = run_with_spec_budget(src, "50");
    assert!(!stderr.contains("specialization budget"), "unexpected budget warning:\n{}", stderr);
    let mut want: Vec<String> = vec!["1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16", "17", "18", "19", "20", "21", "22", "23", "24", "25", "26", "27", "28", "29", "30", "31", "32", "33", "34", "35", "36", "37", "38", "39", "40", "41", "42", "43", "44", "45", "46", "47", "48", "49", "50", "51", "52", "53", "54", "55", "56", "57", "58", "59", "60"].into_iter().map(String::from).collect();
    want.push("late!".into());
    want.push("false".into());
    assert_eq!(out, want);
    let ir = build_ir(src);
    assert!(ir.contains("define internal ptr @\"app$String"),
        "later type instantiations must still specialise");
}

#[test]
fn test_named_callback_specs_do_not_consume_type_budget() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
val app = <T>(f: (T) => T, x: T): T => f(x)
val f0 = (v: Int32): Int32 => v + 0
val f1 = (v: Int32): Int32 => v + 1
val f2 = (v: Int32): Int32 => v + 2
val f3 = (v: Int32): Int32 => v + 3
val f4 = (v: Int32): Int32 => v + 4
val f5 = (v: Int32): Int32 => v + 5
val f6 = (v: Int32): Int32 => v + 6
val f7 = (v: Int32): Int32 => v + 7
val f8 = (v: Int32): Int32 => v + 8
val f9 = (v: Int32): Int32 => v + 9
val f10 = (v: Int32): Int32 => v + 10
val f11 = (v: Int32): Int32 => v + 11
val f12 = (v: Int32): Int32 => v + 12
val f13 = (v: Int32): Int32 => v + 13
val f14 = (v: Int32): Int32 => v + 14
val f15 = (v: Int32): Int32 => v + 15
val f16 = (v: Int32): Int32 => v + 16
val f17 = (v: Int32): Int32 => v + 17
val f18 = (v: Int32): Int32 => v + 18
val f19 = (v: Int32): Int32 => v + 19
val f20 = (v: Int32): Int32 => v + 20
val f21 = (v: Int32): Int32 => v + 21
val f22 = (v: Int32): Int32 => v + 22
val f23 = (v: Int32): Int32 => v + 23
val f24 = (v: Int32): Int32 => v + 24
val f25 = (v: Int32): Int32 => v + 25
val f26 = (v: Int32): Int32 => v + 26
val f27 = (v: Int32): Int32 => v + 27
val f28 = (v: Int32): Int32 => v + 28
val f29 = (v: Int32): Int32 => v + 29
val f30 = (v: Int32): Int32 => v + 30
val f31 = (v: Int32): Int32 => v + 31
val f32 = (v: Int32): Int32 => v + 32
val f33 = (v: Int32): Int32 => v + 33
val f34 = (v: Int32): Int32 => v + 34
val f35 = (v: Int32): Int32 => v + 35
val f36 = (v: Int32): Int32 => v + 36
val f37 = (v: Int32): Int32 => v + 37
val f38 = (v: Int32): Int32 => v + 38
val f39 = (v: Int32): Int32 => v + 39
val f40 = (v: Int32): Int32 => v + 40
val f41 = (v: Int32): Int32 => v + 41
val f42 = (v: Int32): Int32 => v + 42
val f43 = (v: Int32): Int32 => v + 43
val f44 = (v: Int32): Int32 => v + 44
val f45 = (v: Int32): Int32 => v + 45
val f46 = (v: Int32): Int32 => v + 46
val f47 = (v: Int32): Int32 => v + 47
val f48 = (v: Int32): Int32 => v + 48
val f49 = (v: Int32): Int32 => v + 49
val f50 = (v: Int32): Int32 => v + 50
val f51 = (v: Int32): Int32 => v + 51
val f52 = (v: Int32): Int32 => v + 52
val f53 = (v: Int32): Int32 => v + 53
val f54 = (v: Int32): Int32 => v + 54
val f55 = (v: Int32): Int32 => v + 55
val f56 = (v: Int32): Int32 => v + 56
val f57 = (v: Int32): Int32 => v + 57
val f58 = (v: Int32): Int32 => v + 58
val f59 = (v: Int32): Int32 => v + 59
val bang = (s: String): String => "${s}!"
print(toString(app(f0, 1)))
print(toString(app(f1, 1)))
print(toString(app(f2, 1)))
print(toString(app(f3, 1)))
print(toString(app(f4, 1)))
print(toString(app(f5, 1)))
print(toString(app(f6, 1)))
print(toString(app(f7, 1)))
print(toString(app(f8, 1)))
print(toString(app(f9, 1)))
print(toString(app(f10, 1)))
print(toString(app(f11, 1)))
print(toString(app(f12, 1)))
print(toString(app(f13, 1)))
print(toString(app(f14, 1)))
print(toString(app(f15, 1)))
print(toString(app(f16, 1)))
print(toString(app(f17, 1)))
print(toString(app(f18, 1)))
print(toString(app(f19, 1)))
print(toString(app(f20, 1)))
print(toString(app(f21, 1)))
print(toString(app(f22, 1)))
print(toString(app(f23, 1)))
print(toString(app(f24, 1)))
print(toString(app(f25, 1)))
print(toString(app(f26, 1)))
print(toString(app(f27, 1)))
print(toString(app(f28, 1)))
print(toString(app(f29, 1)))
print(toString(app(f30, 1)))
print(toString(app(f31, 1)))
print(toString(app(f32, 1)))
print(toString(app(f33, 1)))
print(toString(app(f34, 1)))
print(toString(app(f35, 1)))
print(toString(app(f36, 1)))
print(toString(app(f37, 1)))
print(toString(app(f38, 1)))
print(toString(app(f39, 1)))
print(toString(app(f40, 1)))
print(toString(app(f41, 1)))
print(toString(app(f42, 1)))
print(toString(app(f43, 1)))
print(toString(app(f44, 1)))
print(toString(app(f45, 1)))
print(toString(app(f46, 1)))
print(toString(app(f47, 1)))
print(toString(app(f48, 1)))
print(toString(app(f49, 1)))
print(toString(app(f50, 1)))
print(toString(app(f51, 1)))
print(toString(app(f52, 1)))
print(toString(app(f53, 1)))
print(toString(app(f54, 1)))
print(toString(app(f55, 1)))
print(toString(app(f56, 1)))
print(toString(app(f57, 1)))
print(toString(app(f58, 1)))
print(toString(app(f59, 1)))
print(app(bang, "late"))
"#;
    let (stderr, out) = run_with_spec_budget(src, "50");
    assert!(!stderr.contains("specialization budget"), "unexpected budget warning:\n{}", stderr);
    let mut want: Vec<String> = vec!["1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16", "17", "18", "19", "20", "21", "22", "23", "24", "25", "26", "27", "28", "29", "30", "31", "32", "33", "34", "35", "36", "37", "38", "39", "40", "41", "42", "43", "44", "45", "46", "47", "48", "49", "50", "51", "52", "53", "54", "55", "56", "57", "58", "59", "60"].into_iter().map(String::from).collect();
    want.push("late!".into());
    assert_eq!(out, want);
    let ir = build_ir(src);
    assert!(ir.contains("define internal ptr @\"app$String"), "later type instantiations must still specialise");
}

#[test]
fn test_combinator_literal_lambdas_stay_inline_in_ir() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { find, some, every, flatMap, map, reduce, filter } from "std/iter"
import { length } from "std/array"
type P = { "n": Int32 }
val ps: P[] = [{ "n": 1 }, { "n": 2 }, { "n": 3 }]
print(toString(ps.find(p => p["n"] > 1)))
print(toString(ps.some(p => p["n"] > 2)))
print(toString(ps.every(p => p["n"] > 0)))
print(toString(ps.flatMap(p => [p["n"], p["n"]]).length()))
print(toString(ps.map(p => p["n"] * 2).length()))
print(toString(ps.filter(p => p["n"] > 1).length()))
print(toString(ps.map(p => p["n"]).reduce(0, (a, x) => a + x)))
"#;
    let ir = build_ir(src);
    assert!(!ir.contains("__cblam"), "a combinator's literal lambda must stay visible to the lowerer");
    let out = run(src);
    assert_eq!(out, vec!["{\"n\": 2}", "true", "true", "6", "3", "2", "6"]);
}

#[test]
fn test_imported_function_literal_is_a_devirt_callback() {
    let dir = TempDirGuard::new("lin_ximpcb");
    std::fs::write(dir.0.join("h.lin"), "export val inc = (v: Int64): Int64 => v + 1\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ inc }} from "{}/h"
val ap = (f: (Int64) => Int64, x: Int64): Int64 => f(x)
print(toString(ap(inc, 41)))
"#, dir.0.display());
    assert_eq!(run(&main), vec!["42"]);
    assert!(build_ir(&main).contains("@\"ap$__cb"), "an imported function literal is a direct callee");
}

#[test]
fn test_foreign_function_is_not_devirtualised_as_callback() {
    let ws = workspace_root();
    let mathlib_c = ws.join("examples/sdl/clib/mathlib.c");
    let obj = scratch("ffi_cb_mathlib.o");
    let lib = scratch("ffi_cb_mathlib.a");
    if std::env::var_os("LIN_SKIP_FFI_TESTS").is_some() || !mathlib_c.exists() {
        eprintln!("SKIP: FFI test disabled or examples/sdl/clib/mathlib.c not present");
        return;
    }
    let cc = Command::new("cc").args(["-c", mathlib_c.to_str().unwrap(), "-o", obj.to_str().unwrap()]).status();
    let ar = Command::new("ar").args(["rcs", lib.to_str().unwrap(), obj.to_str().unwrap()]).status();
    assert!(
        cc.map(|s| s.success()).unwrap_or(false) && ar.map(|s| s.success()).unwrap_or(false),
        "cc/ar are required to build the C archive (set LIN_SKIP_FFI_TESTS to skip)"
    );
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import foreign "{LIB}"
  val square: (Float64) => Float64
val ap = (f: (Float64) => Float64, x: Float64): Float64 => f(x)
print(toString(ap(square, 3.0)))
"#
    .replace("{LIB}", &format!("target/{}", lib.file_name().unwrap().to_str().unwrap()));
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_fcb_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_fcb_{}", id));
    fs::write(&src_path, &src).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .unwrap();
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "{}", String::from_utf8_lossy(&compile.stderr));
    let run_out = Command::new(&bin_path).output().unwrap();
    let _ = fs::remove_file(&bin_path);
    let stdout = String::from_utf8_lossy(&run_out.stdout).to_string();
    assert_eq!(stdout.lines().collect::<Vec<_>>(), vec!["9.0"], "{}", stdout);
    let ir = build_ir(&src);
    assert!(!ir.contains("@\"ap$__cb"), "a foreign function must keep the closure call path");
}

#[test]
fn test_overloaded_imported_generics_keep_named_callback_devirt() {
    let ir = build_ir(r#"import { print } from "std/io"
import { toString } from "std/string"
import { while as iterWhile } from "std/iter"
import { entries } from "std/object"
import { length } from "std/array"
val pos = (x: Int32): Boolean => x > 0
val show = (kv: [String, Int32]): Int32 => kv[1]
[3, 2, 0, 1].iterWhile(pos)
val m: { String: Int32 } = { "a": 1, "b": 2 }
entries(m, show)
print(toString([1].length()))
"#);
    assert!(ir.contains("call i1 @pos"), "std/iter while with a named callback must call it directly");
    assert!(ir.contains("call i32 @show"), "std/object entries with a named callback must call it directly");
}

#[test]
fn test_user_hof_rejects_callbacks_with_fewer_parameters() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
var n: Int64 = 0
val tick = (): Int64 =>
  n = n + 1
  return n
val ap = (f: (Int64, Int64) => Int64, x: Int64): Int64 => f(x, tick())
val id1 = (a: Int64): Int64 => a
print(toString(ap(id1, 5)))
"#);
    assert!(err.contains("expected a function with 2 parameters but found 1"), "got:\n{}", err);
}

#[test]
fn test_mutually_recursive_hofs_share_lifted_lambda_specs() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
val a = (f: (Int64) => Int64, n: Int64): Int64 =>
  var s: Int64 = 0
  range(0, 2).for(i => s = s + f(i))
  return if n <= 0 then s else s + b((x: Int64): Int64 => x + 1, n - 1)
val b = (g: (Int64) => Int64, n: Int64): Int64 =>
  var s: Int64 = 0
  range(0, 2).for(i => s = s + g(i))
  return if n <= 0 then s else s + a((x: Int64): Int64 => x * 2, n - 1)
val inc = (v: Int64): Int64 => v + 1000
print(toString(a(inc, 4)))
"#;
    assert_eq!(run(src), vec!["2011"]);
    let ir = build_ir(src);
    let specs = ir.matches("define internal i64 @\"a$__cb").count() + ir.matches("define internal i64 @\"b$__cb").count();
    assert!(specs <= 3, "mutual recursion minted {} callback specs", specs);
}

#[test]
fn test_typed_closure_entry_calls() {
    // 0..6: fs/adders alternate; bx adds 7.
    let out = run(TYPED_CLOSURE_SRC);
    assert_eq!(out, vec!["234", "3.0", "hi!", "4", "42", "true", "false", "13"]);
}

#[test]
fn test_typed_closure_call_has_no_per_call_boxing_in_ir() {
    let ir = build_ir(r#"import { print } from "std/io"
import { for, range } from "std/iter"
val f1 = (x: Int64): Int64 => x * 3 + 1
val f2 = (x: Int64): Int64 => x * 5 + 2
val fs: ((Int64) => Int64)[] = [f1, f2]
var total: Int64 = 0
range(0, 10).for(i =>
  total = total + fs[i % 2](i)
)
print(total)
"#);
    let call = ir.find("%ir_typed_call").expect("a v1-signature closure call must have a typed arm");
    let start = ir[..call].rfind("\ncls_typed").expect("typed arm label");
    let end = start + ir[start..].find("br label %cls_merge").expect("typed arm end");
    assert!(!ir[start..end].contains("lin_box_int64"), "the typed arm must not box its argument");
}

#[test]
fn test_recursive_hof_lambda_chain_is_bounded() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range } from "std/iter"
val dbl = (v: Int32): Int32 => v * 2
val rec = (f: (Int32) => Int32, x: Int32, n: Int32): Int32 =>
  return if n <= 0 then x else rec((y: Int32): Int32 => f(y) + 1, f(x), n - 1)
print(toString(rec(dbl, 1, 5)))
print(toString(rec((v: Int32): Int32 => v + 3, 1, 5)))
"#;
    let (stderr, out) = run_with_spec_budget(src, "50");
    assert!(!stderr.contains("specialization budget"), "unexpected budget warning:\n{}", stderr);
    assert_eq!(out, vec!["58", "26"]);
    let ir = build_ir(src);
    let specs = ir.matches("define internal i32 @\"rec__cb").count() + ir.matches("define internal i32 @\"rec$__cb").count();
    assert!(specs <= 4, "recursive HOF minted {} callback specs", specs);
}

#[test]
fn test_find_named_callback_is_direct_in_ir() {
    let ir = build_ir(r#"import { print } from "std/io"
import { toString } from "std/string"
import { find, some } from "std/iter"
val isEven = (x: Int32): Boolean => x % 2 == 0
print(toString(find([1, 3, 6], isEven)))
print(toString(some([1, 3, 6], isEven)))
"#);
    let main = ir_function(&ir, "main");
    assert!(!main.contains("@\"find$") && !main.contains("@std_iter_"), "a combinator is still called:\n{main}");
    assert!(main.matches("call i1 @isEven(").count() >= 2, "find and some must call a named callback directly:\n{main}");
}

#[test]
fn test_cross_module_generic_forwarding_callback_devirt() {
    let guard = TempDirGuard::new("lin_xcb");
    let dir = guard.0.clone();
    std::fs::write(dir.join("h.lin"), "import { find } from \"std/iter\"\nexport val firstWhere = <T>(xs: T[], f: (T) => Boolean): T | Null => find(xs, f)\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ firstWhere }} from "{}/h"
val isEven = (x: Int32): Boolean => x % 2 == 0
print(toString(firstWhere([1, 3, 6], isEven)))
print(toString(firstWhere([1, 3, 6], (x: Int32): Boolean => x > 2)))
"#, dir.display());
    let out = run(&main);
    assert_eq!(out, vec!["6", "3"]);
    let ir = build_ir(&main);
    assert!(ir.contains("@\"firstWhere$Int32__cb"), "imported generic forwarding to find must be devirtualised");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_imported_generic_swapped_callback_tail_loop_is_not_specialised() {
    let guard = TempDirGuard::new("lin_xswap");
    let dir = guard.0.clone();
    std::fs::write(dir.join("h.lin"), "export val go = <T>(xs: T[], f: (Int64) => Int64, g: (Int64) => Int64, n: Int64, acc: Int64): Int64 =>\n  return if n <= 0 then acc else go(xs, g, f, n - 1, f(acc))\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ go }} from "{}/h"
val inc = (v: Int64): Int64 => v + 1
val neg = (v: Int64): Int64 => 0 - v
print(toString(go([1], inc, neg, 5000000, 1)))
"#, dir.display());
    let out = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(out, vec!["1"]);
}

#[test]
fn test_timeout_expires_when_thunk_captures_function_param() {
    // Regression: a thunk whose body calls a captured FUNCTION-VALUED parameter (`runner`) must
    // spawn a real worker just like a thunk calling a top-level function. Previously the captured
    // closure made the env "non-transferable" and the runtime ran the thunk INLINE on the calling
    // thread, so `timeout` never tripped (the 300ms work blocked the 30ms budget to completion).
    // The fix recursively deep-copies the captured closure (transfer.rs::clone_closure), so BOTH
    // forms below run on a worker and time out to `null`. 300ms-vs-30ms is a ~10x margin (matching
    // the existing timeout tests CI already runs).
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await, timeout } from "std/async"
import { sleep } from "std/time"

val slowFn = (): Int32 =>
  sleep(300)
  return 42

val viaParam = (runner: () => Int32): AnyVal =>
  val p = async(() => runner())
  return await(timeout(p, 30))

val viaTopLevel = (): AnyVal =>
  val p = async(() => slowFn())
  return await(timeout(p, 30))

print(toString(viaParam(slowFn)))
print(toString(viaTopLevel()))
"#);
    // Both forms wrap 300ms of work in a 30ms timeout; both must abandon the work and yield null.
    assert_eq!(output, vec!["null", "null"],
        "captured-function-param thunk must spawn a worker (like the top-level form) so timeout trips");
}

#[test]
fn test_dot_call_captures_local_closure_referenced_only_via_dot() {
    // Regression: a dot-call `recv.method(...)` desugars to `method(recv, ...)`, but the method
    // callee is built as a `LocalGet` directly (not via `infer_ident`), so the capture was never
    // recorded. When an inner closure's ONLY reference to a captured local closure was a dot-call,
    // that closure was absent from the inner closure's env → the call was silently DROPPED at
    // lowering → the expression evaluated to null. (A prefix call `add(x)` worked, hiding the bug.)
    // This silently zeroed every parsed GTFS time in the RAPTOR loader (`row["t"].parseTime()` in a
    // closure capturing `parseTime`) → 0 journeys.
    let src = "\
import { print } from \"std/io\"
import { toString } from \"std/string\"
val makeAdder = (): (Int32) => Int32 =>
  val base = 100
  return (x: Int32): Int32 => x + base
val main = (): Null =>
  val add = makeAdder()
  val row: { \"n\": Int32 } = { \"n\": 5 }
  var out: Int32 = 0
  val g = (r: { \"n\": Int32 }): Null => out = r[\"n\"].add()
  g(row)
  print(toString(out))
main()
";
    // `g` references `add` ONLY through the dot-call `r[\"n\"].add()`; it must still capture it.
    // Before the fix this printed 0 (call dropped); after, 5 + 100 = 105.
    assert_eq!(run(src), vec!["105"], "dot-call-only reference to a captured closure must capture it");
}

#[test]
fn test_generic_combinator_inline_vs_closure_paths() {
    // PERFORMANCE.md § Combinator inlining and fusion: the inliner fires ONLY for a capture-less literal lambda; a capturing lambda and a
    // stored/passed `Function` value must keep the (correct, boxed) closure path. Also exercises the
    // tagged String element path and a non-scalar (array) reduce accumulator (the boxed AnyVal-phi
    // path). All four must produce the right values.
    let out = run(r#"import { map, filter, reduce } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"

// capture-less literal -> inline path
print(toString([1, 2, 3].map(x => x + 1)))
// capturing lambda -> closure path (captures k)
val k = 100
print(toString([1, 2, 3].map(x => x + k)))
// stored fn value -> closure path
val dbl = (x: Int32): Int32 => x * 2
print(toString([1, 2, 3].map(dbl)))
// tagged String elements
print(toString(["a", "bb", "ccc"].filter(s => true)))
// non-scalar (array) reduce accumulator -> boxed AnyVal-phi path
print(toString([1, 2, 3].reduce([0], (a, x) => a)))
"#);
    assert_eq!(
        out,
        vec!["[2, 3, 4]", "[101, 102, 103]", "[2, 4, 6]", r#"["a", "bb", "ccc"]"#, "[0]"]
    );
}

#[test]
fn test_for_callback_json_assign_loop_correct() {
    // Regression for the for-callback-return box leak fix. The `for` callback's boxed-ABI
    // return is now released every iteration. For a body that is an ASSIGNMENT to a captured
    // `var: AnyVal` (`acc = concat(acc, [i])`), the assignment expression's result is the value
    // that ALSO flows into the cell; the fix makes the global/cell own a CLONED, independent
    // box and returns an independently-owned box, so the per-iteration release frees exactly the
    // discarded return and never the value the cell keeps. Over 5000 iterations a wrong release
    // (double-free / use-after-free) corrupts the final length or aborts. The final array must
    // contain all 5000 appended elements.
    let out = run(r#"import { length } from "std/array"
import { range, for, concat } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"

var acc: AnyVal = []
range(0, 5000).for(i => acc = concat(acc, [i]))
print(toString(length(acc)))
"#);
    assert_eq!(out, vec!["5000"]);
}

#[test]
fn test_for_callback_side_effect_sum_loop_correct() {
    // Regression for the for-callback-return box leak: a side-effecting body that mutates a
    // captured non-AnyVal `var` (`s = s + i`). The callback boxes its result for the uniform ABI
    // each iteration (a fresh, independently-owned box once `s` grows past the small-int cache);
    // the fix releases that discarded box every iteration. Correctness must be unaffected:
    // sum(0..10000) = 10000*9999/2 = 49995000.
    let out = run(r#"import { range, for } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"

var s = 0
range(0, 10000).for(i => s = s + i)
print(toString(s))
"#);
    assert_eq!(out, vec!["49995000"]);
}

#[test]
fn test_captured_union_var_narrowed_to_scalar_unboxes() {
    // Regression: a mutably-CAPTURED `var` of union type (`UInt32 | Null`), read inside a nested
    // closure and narrowed to its scalar member after a null-check, must be UNBOXED before it is
    // used as that scalar (arithmetic, or passed to a scalar-param function). The heap-cell read
    // path in lin-ir lowering was missing the narrowing Coerce that the global-var and local-slot
    // paths already had, so the boxed `TaggedVal*` flowed out where an `i32` was expected — an LLVM
    // "call parameter type does not match" / "operands not of the same type" verifier failure (the
    // RAPTOR `tripIdx: UInt32 | Null` scan cursor). Here the var is captured by the `range().for`
    // callback, narrowed, then both added to a scalar and passed to a UInt32-param function.
    let out = run(r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { toUInt32 } from "std/number"
val useIt = (a: UInt32): UInt32 => a + 1u32
val main = () =>
  var tripIdx: UInt32 | Null = null
  var total: UInt32 = 0u32
  range(0u32, 5u32).for(pi =>
    if tripIdx != null then
      total = total + useIt(tripIdx)
    else
      tripIdx = pi.toUInt32()
  )
  print(total)
main()
"#);
    // pi=0: null -> set tripIdx=0. pi=1..4: useIt(0)=1 each => total = 4.
    assert_eq!(out, vec!["4"]);
}

#[test]
fn object_index_assign_of_callback_param() {
    // Regression: `obj[key] = value` where `value` is a for/map callback PARAMETER used to
    // store NULL. Under the uniform closure ABI a callback param arrives BOXED (a TaggedVal*),
    // but `compile_ir_index_set` re-wrapped it via `build_tagged_val_alloca` using the param's
    // STATIC scalar type — that path saw a pointer where it expected an int, tagged the box as
    // NULL, and dropped the value (the boxed-value-dropped bug). The fix passes an
    // already-boxed AnyVal value straight to the object/array setter.

    // Int value via `for` callback param.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"
[5].for(n =>
  var o: {} = {}
  o["x"] = n
  print(toString(o))
)
"#);
    assert_eq!(out, vec![r#"{"x": 5}"#]);

    // Int values accumulated via `map` callback, returning the built object.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
val rs = [5, 6].map(n =>
  var o: {} = {}
  o["x"] = n
  return o
)
print(toString(rs))
"#);
    assert_eq!(out, vec![r#"[{"x": 5}, {"x": 6}]"#]);

    // String value via callback param.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"
["hi"].for(s =>
  var o: {} = {}
  o["msg"] = s
  print(toString(o))
)
"#);
    assert_eq!(out, vec![r#"{"msg": "hi"}"#]);

    // Captured-`var` object accumulated across a loop, with the callback param as the KEY
    // (a boxed string key must be unboxed to a raw LinString*).
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"
var out: {} = {}
["a", "b", "c"].for(k =>
  out[k] = 1
)
print(toString(out))
"#);
    assert_eq!(out, vec![r#"{"a": 1, "b": 1, "c": 1}"#]);

    // Churn loop: building an object via index-assign of a callback param across many
    // iterations must not leak (verified under the ASan CI leg); functionally just completes.
    let out = run(r#"import { print } from "std/io"
import { for, range } from "std/iter"
val main = (): Null =>
  range(0, 2000).for(i =>
    var o: {} = {}
    o["k"] = i
    null
  )
  print("done")
main()
"#);
    assert_eq!(out, vec!["done"]);
}

#[test]
fn test_for_callback_element_is_typed() {
    // `for` is `<T>(T[] | … , (T, Int32) => AnyVal)`: the callback element is typed `T`, so passing
    // a `String` element to an `Int32`-requiring function is a compile error (closing the old
    // `for(iterable: AnyVal, f: (AnyVal, …))` hole where the callback param was untyped `AnyVal`).
    let err = run_expect_err(r#"import { print } from "std/io"
import { for } from "std/iter"
val needsInt = (n: Int32): Int32 => n + 1
["a", "b"].for(x => print("${needsInt(x)}"))
"#);
    assert!(
        err.contains("String") && err.contains("Int32"),
        "expected a String-vs-Int32 type error from the for callback, got:\n{}",
        err
    );
}

#[test]
fn test_cross_module_generic_call_with_capturing_closure() {
    // Regression: an IMPORTED function that (a) calls a generic with a CONCRETE element type — so
    // the importer monomorphizes the import (e.g. `sort` → `sort$Object`) — AND (b) contains a
    // nested closure capturing one of its OWN locals must NOT mis-attribute that closure's captures
    // to itself. A failed speculative callback type-check (checking the callback against an
    // incomplete generic hint, then re-inferring hint-free) used to `?`-out of `infer_function`
    // between its push and its matching pop of the capture/scope stacks, leaking an unbalanced
    // frame; the enclosing exported function then popped it and inherited a phantom capture set,
    // gaining a spurious closure-env parameter. The importer's direct call (no env) then mismatched
    // its arity → codegen "Incorrect number of arguments passed to called function!". Fixed by
    // rolling back the transient checker state on the discarded speculative path.
    let dir = std::env::temp_dir().join(format!("lin_xgen_capclo_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("types.lin"),
        "export type Item = { \"id\": String, \"rank\": Int32 }\n\
         export type Bag = { \"n\": Int32, \"by\": { String: Item[] } }\n").unwrap();
    std::fs::write(dir.join("lib.lin"),
        "import { length, sort } from \"std/array\"\n\
         import { for } from \"std/iter\"\n\
         import { Item, Bag } from \"./types\"\n\
         export val build = (items: Item[]): Bag =>\n  \
           var by: { String: Item[] } = {}\n  \
           val sorted: Item[] = sort(items, (a, b) => a[\"rank\"] - b[\"rank\"])\n  \
           sorted.for(it => by[\"all\"] = [it])\n  \
           return { \"n\": length(sorted), \"by\": by }\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ build }} from "{}/lib"
val main = (): Null =>
  var items: AnyVal = [{{ "id": "b", "rank": 2 }}, {{ "id": "a", "rank": 1 }}]
  val bag = build(items)
  return print(toString(bag["n"]))
main()
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["2"]);
}

#[test]
fn test_index_sig_bare_record_hint_comma_separated() {
    // HINT B (comma form): `{ a: UInt32, b: UInt8 }` looks like a TypeScript record with bare
    // keys. The parser should emit the helpful "multiple entries look like a record" diagnostic
    // (not the raw "expected RBrace") and suggest quoting the keys.
    let (ok, output) = check_source(
        r#"export type T = { a: UInt32, b: UInt8 }
val x = 1
"#,
    );
    assert!(!ok, "expected a type error for bare-keyed record, but it passed");
    assert!(
        output.contains("index-signature type has exactly one entry"),
        "expected the index-sig / record-quoting hint, got:\n{}",
        output
    );
    assert!(
        !output.contains("expected RBrace"),
        "got raw 'expected RBrace' instead of the hint:\n{}",
        output
    );
}

#[test]
fn test_index_sig_bare_record_hint_newline_separated() {
    // HINT B (newline form): bare keys separated by newlines (no commas) also triggered the raw
    // "expected RBrace" error instead of the helpful quoting hint. Regression test.
    let (ok, output) = check_source(
        "export type T = {\n  a: UInt32\n  b: UInt8\n}\nval x = 1\n",
    );
    assert!(!ok, "expected a type error for bare-keyed newline record, but it passed");
    assert!(
        output.contains("index-signature type has exactly one entry"),
        "expected the index-sig / record-quoting hint for newline-separated bare keys, got:\n{}",
        output
    );
    assert!(
        !output.contains("expected RBrace"),
        "got raw 'expected RBrace' instead of the hint:\n{}",
        output
    );
}

#[test]
fn test_captured_json_closure_called_in_for_if_no_null_deref() {
    // End-to-end shape of the same `(AnyVal) => AnyVal` mis-typing: a closure (`onRow`) returned from a
    // function (`mk`) and captured into a `.for` callback alongside a reassigned `var headerDone`.
    // The callback's body `if headerDone then onRow(row) else headerDone = true` merged the AnyVal
    // call result (mis-typed as a dangling var) with the `Bool` assignment and was lowered as a Bool
    // — so the SECOND iteration (when `headerDone` is true and `onRow` runs, returning the `null`
    // from `push`) unboxed that null as a Bool and aborted (`tagged.rs` null-deref). The closure /
    // var-capture machinery is sound; the defect was purely the call-result type. Crash-isolation
    // test (kept un-batched): a regression would SIGABRT the whole process.
    let out = run(r#"
import { for } from "std/iter"
import { push } from "std/array"
import { print } from "std/io"
type RowFn = (AnyVal) => AnyVal
var out: AnyVal = []
val mk = (header: AnyVal): RowFn =>
  val ia: Int32 = header[1]
  return (row: AnyVal): AnyVal =>
    push(out, row[ia])
val drive = (rows: AnyVal): AnyVal =>
  val onRow = mk(rows[0])
  var headerDone = false
  rows.for(row =>
    if headerDone then
      onRow(row)
    else
      headerDone = true
  )
  null
drive([[0, 1], [10, 20], [30, 40]])
print("${out}")
"#);
    // rows[0] is the header (skipped). `ia = header[1] = 1`, so `onRow` reads index 1 of each later
    // row: [10,20]->20, [30,40]->40.
    assert_eq!(out, vec!["[20, 40]".to_string()]);
}

#[test]
fn test_sealed_array_element_captured_into_closure_field_read() {
    // REGRESSION (packed-elem-view capture): `val route = routes[rid]` over an array of sealed
    // records is a VIRTUAL packed-element view — no materialized slot (reads re-emit a const-offset
    // field load). Capturing `route` into a closure (the `while` body) read its (empty) slot and
    // captured an UNINITIALIZED temp, and `route["n"]` inside the closure re-emitted
    // SealedArrayFieldGet off the OUTER function's temps → codegen produced `ptr null` and `int_mul`
    // panicked. Fix (func.rs): materialize the view at the capture site, and make `packed_elem_slots`
    // function-scoped so the closure body uses the generic field read on the captured env value.
    let out = run(r#"
import { print } from "std/io"
import { toInt32 } from "std/number"
import { while } from "std/iter"
type Rt = { "n": UInt32, "nt": UInt32 }
val routes: Rt[] = [{ "n": 1u32, "nt": 2u32 }]
val arr: Int32[] = [10, 20, 30, 40]
val f = (rid: UInt32): Int32 =>
  val route = routes[rid]
  var i = route["nt"].toInt32() - 1
  var acc = 0
  while(() =>
    if i < 0 then false
    else
      acc = acc + arr[i * route["n"]]
      i = i - 1
      true
  )
  return acc
val main = () =>
  print("${f(0u32)}")
main()
"#);
    // i runs 1 then 0: arr[1*1]=20, arr[0*1]=10 → 30. Previously panicked in codegen.
    assert_eq!(out, vec!["30"]);
}

#[test]
fn test_chained_int_map_index_boxed_key_in_closure() {
    // REGRESSION: a chained int-keyed map index `m[a][b]` where the keys are BOXED runtime values —
    // here destructured `.entries` params (typed AnyVal on the callback ABI) inside a closure. The
    // inner `m[a]` yields a `Map | Null` union; the outer `[b]` with a boxed key took the dynamic
    // key-tag dispatch whose int-branch array-gets the container — but it's a MAP, so the array-get
    // returned Null (→ `?? 0` gave 0). Fix (data/index.rs): the dynamic dispatch only fires when the
    // object could actually be an array; a concrete map-only union falls through to the typed
    // int-keyed-map path, which now also accepts a boxed (pointer) key. Literal keys / outside-closure
    // worked already (unboxed int constant). This is the RAPTOR `routeStopIndex[routeId][stopP]` crash.
    let out = run(r#"
import { print } from "std/io"
import { entries } from "std/object"
type Inner = { UInt32: UInt8 }
type TT = { "idx": { UInt32: Inner } }
type Queue = { UInt32: UInt32 }
val main = () =>
  val inner: Inner = {}
  inner[5u32] = 2u8
  val outer: { UInt32: Inner } = {}
  outer[1u32] = inner
  val tt: TT = { "idx": outer }
  val q: Queue = {}
  q[1u32] = 5u32
  q.entries([routeId, stopP] =>
    print("${tt["idx"][routeId][stopP] ?? 0}")
  )
main()
"#);
    // tt.idx[1][5] = 2; the chained index with boxed entries-keys previously returned Null → 0.
    assert_eq!(out, vec!["2"]);
}

// ---------------------------------------------------------------------------
// Capturing-closure inline (perf/capturing-closure-inline): a LITERAL lambda at a
// `.for`/combinator call site that CAPTURES an outer binding is spliced inline (no boxed
// per-element closure call). The captured slot resolves through the enclosing builder's
// cell/global/local binding, so captured-`var` mutation hits the same shared cell/global
// (ADR-024). These tests guard the correctness surfaces: var-cell accumulation, an inlined
// body that EMITS ITS OWN BLOCKS (the spike's CFG-latch hang), a captured top-level global var,
// and the unchanged fallback paths (Stream `.for` / a non-literal closure value).

// Array `.for` with a LOCAL captured `var` accumulator: the body `total = total + x` writes the
// captured heap cell each iteration; the inlined `CellSet` hits the same cell. Sum 1..=5 = 15.
#[test]
fn test_capturing_for_array_var_cell_accumulation() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"

val main = () =>
  var total: Int32 = 0
  [1, 2, 3, 4, 5].for(x => total = total + x)
  print(toString(total))
main()
"#);
    assert_eq!(output, vec!["15"]);
}

// MANDATORY CFG case (the spike hang): an inlined `.for` body that EMITS ITS OWN BASIC BLOCKS via
// an inner combinator (`.filter` produces keep/skip/join blocks). After inlining, the loop latch is
// NOT the provisional body block but the inner construct's exit; the back-edge + header phi must be
// patched latch-relative or the CFG is malformed → infinite loop. Sum of (count of evens in
// [1..=n]) over n in {1,2,3,4} = 0+1+1+2 = 4.
#[test]
fn test_capturing_for_block_emitting_body_inner_filter() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, filter, length } from "std/iter"

val main = () =>
  var acc: Int32 = 0
  [1, 2, 3, 4].for(n =>
    val evens = [1, 2, 3, 4].filter(x => x <= n).filter(x => x % 2 == 0)
    acc = acc + evens.length()
  )
  print(toString(acc))
main()
"#);
    assert_eq!(output, vec!["4"]);
}

// MANDATORY CFG case (block-emitting body): an inlined `.for` body containing a `match` (multiple
// arms → multiple blocks). Same latch-relative wiring requirement as the inner-filter case.
#[test]
fn test_capturing_for_block_emitting_body_match() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"

val main = () =>
  var acc: Int32 = 0
  [1, 2, 3, 4, 5].for(x =>
    val d = match x % 2
      is 0 => 10
      else => 1
    acc = acc + d
  )
  print(toString(acc))
main()
"#);
    // x in {1,2,3,4,5}: parity {1,0,1,0,1} → {1,10,1,10,1} → sum 23
    assert_eq!(output, vec!["23"]);
}

// Captured TOP-LEVEL `var` (a module GLOBAL, not a heap cell): the inlined body's write becomes a
// `GlobalValSet` to the same global slot. Sum 1..=4 = 10.
#[test]
fn test_capturing_for_top_level_global_var() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"

var counter: Int32 = 0
[1, 2, 3, 4].for(x => counter = counter + x)
print(toString(counter))
"#);
    assert_eq!(output, vec!["10"]);
}

// Fused `range(a,b).for(f)` with a captured var accumulator (the spike's original path). Sum
// 0..100 = 4950.
#[test]
fn test_capturing_range_for_var_accumulation() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

val main = () =>
  var total: Int64 = 0i64
  range(0, 100).for(i => total = total + 1i64)
  print(toString(total))
main()
"#);
    assert_eq!(output, vec!["100"]);
}

// `range().for` with a block-emitting (inner `if`) capturing body: latch-relative wiring for the
// hand-written range loop. Count of i in [0,10) with i%3==0 → {0,3,6,9} = 4.
#[test]
fn test_capturing_range_for_block_emitting_body() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

val main = () =>
  var n: Int32 = 0
  range(0, 10).for(i =>
    val hit = if i % 3 == 0 then 1 else 0
    n = n + hit
  )
  print(toString(n))
main()
"#);
    assert_eq!(output, vec!["4"]);
}

// A NON-LITERAL closure (a lambda bound to a `val` then passed by name) must take the UNCHANGED
// boxed path — it is not a literal at the call site, so the inliner bails. Correct sum 15.
#[test]
fn test_non_literal_closure_for_unchanged_path() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"

val main = () =>
  var total: Int32 = 0
  val adder = (x: Int32) => total = total + x
  [1, 2, 3, 4, 5].for(adder)
  print(toString(total))
main()
"#);
    assert_eq!(output, vec!["15"]);
}

// A Stream `.for` with a capturing body must NOT be eagerly inlined (ADR-038: a Stream is driven
// lazily by the runtime). The body closure escapes into the StreamFor runtime call unchanged.
#[test]
fn test_capturing_stream_for_unchanged_path() {
    let inp = std::env::temp_dir().join(format!("lin_ctest_capstream_{}.txt", std::process::id()));
    let _ = fs::remove_file(&inp);
    fs::write(&inp, "a\nb\nc\nd\n").unwrap();
    let inp_s = inp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ readStream, lines }} from "std/stream"
import {{ for }} from "std/iter"

val main = () =>
  var seen: Int32 = 0
  readStream("{inp_s}").lines().for(l => seen = seen + 1)
  print(toString(seen))
main()
"#));
    let _ = fs::remove_file(&inp);
    assert_eq!(output, vec!["4"]);
}

// `for` with a stored capturing lambda that mutates a captured var accumulator.
#[test]
fn test_cl4_lss_stored_capturing_lambda_for_var() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"

val sumWithBase = (nums: Int32[], base: Int32): Int32 =>
  var total: Int32 = base
  val accumulate = (x: Int32) => total = total + x
  nums.for(accumulate)
  return total

print(toString(sumWithBase([1, 2, 3, 4, 5], 100)))
"#);
    assert_eq!(output, vec!["115"]);
}

#[test]
fn test_coalesce_map_read_usable_as_bare_type() {
    // `m[k] ?? default` on a `{ String: Int32 }`: present and absent keys, and the result is a
    // bare `Int32` usable in arithmetic with no further narrowing.
    // ADR-026: the present key is read DIRECTLY — after `m["a"] = 5` it narrows to a non-null
    // `Int32`, so `m["a"] ?? 99` would be a dead-default error. The absent-key coalesces (`"b"`,
    // never assigned) keep the genuine `?? default` path.
    let output = run(r#"import { print } from "std/io"

val m: { String: Int32 } = {}
m["a"] = 5

val present = m["a"]
val absent = m["b"] ?? 99
print("${present + 1}")
print("${absent + 1}")

val annotated: Int32 = m["b"] ?? 10
print("${annotated * 2}")
"#);
    assert_eq!(output, vec!["6", "100", "20"]);
}

// D3b: stored closure — wide arg projected at call boundary → extras dropped, mutation severed.
#[test]
fn test_d3b_stored_closure_arg_projects() {
    let out = run(r#"import { print } from "std/io"
val main = () =>
  var result = "init"
  val stored: (({ "type": String }) => Null) = (r: { "type": String }) =>
    result = r["type"]
  val wide = { "type": "orig", "extra": 42 }
  stored(wide)
  wide["type"] = "changed"
  print("captured=${result} wide=${wide["type"]}")
main()
"#);
    // D3b: stored closure receives a projected copy — closure reads "type" from the projected
    // copy ("orig"), and wide can change independently afterwards.
    assert_eq!(out, vec!["captured=orig wide=changed"]);
}

// ============================================================================
// Bare-record map values (the Stage-0 discovery fix). A bare packed sealed record stored as a
// `{ String: T }` map VALUE was keep-packed in the slot (TAG_OBJECT wrapping a sealed struct that
// is NOT a LinObject) while every read path assumed a boxed object → lin_object_get read sealed
// bytes as a LinObject header: index-cap underflow panic (heap-field records) or silent
// corruption/abort (all-scalar records). Map record slots now hold a MATERIALIZED boxed object
// (emit_map_set falls through to box_value), and a narrowed bare-record read projects it back to
// a fresh sealed struct. Sealed ARRAYS as map values keep their (sound, tag-dispatched)
// keep-packed path.
// ============================================================================

#[test]
fn test_map_bare_record_value_roundtrip() {
    // heap-field record (String field): union read + narrow — panicked before the fix.
    let out = run(r#"import { print } from "std/io"
type Wide = { "type": String, "extra": Int32 }
val main = () =>
  val w: Wide = { "type": "a", "extra": 7 }
  var m: { String: Wide } = {}
  m["k"] = w
  val got = m["k"]
  if got != null then
    print("got=${got["type"]} extra=${got["extra"]}")
main()
"#);
    assert_eq!(out, vec!["got=a extra=7"]);
}

#[test]
fn test_map_bare_record_value_all_scalar() {
    // all-scalar record: silently produced no output / aborted before the fix.
    let out = run(r#"import { print } from "std/io"
type P = { "x": Int32, "y": Int32 }
val main = () =>
  val p: P = { "x": 1, "y": 2 }
  var m: { String: P } = {}
  m["k"] = p
  val got = m["k"]
  if got != null then
    print("x=${got["x"]} y=${got["y"]}")
  else
    print("missing")
main()
"#);
    assert_eq!(out, vec!["x=1 y=2"]);
}

#[test]
fn test_map_bare_record_value_coalesce_and_named_narrow() {
    // ?? coalesce read (bare-T result) and a 5.9.1 named-narrow projection store — both panicked.
    // ADR-026: a present-key read AFTER `m["k"] = w` now narrows to the assigned non-null `Wide`,
    // so `m["k"] ?? d` there would be a "left operand is never null" error (the default is dead).
    // The bare-T present-key read is exercised directly; `m["absent"] ?? d` keeps the genuine
    // coalesce-over-`Null` path (the absent key is not narrowed).
    let out = run(r#"import { print } from "std/io"
type Wide = { "type": String, "extra": Int32 }
type Narrow = { "type": String }
val main = () =>
  val w: Wide = { "type": "a", "extra": 7 }
  var m: { String: Wide } = {}
  m["k"] = w
  val d: Wide = { "type": "dflt", "extra": 0 }
  val got: Wide = m["k"]
  print("coalesce=${got["type"]}")
  val miss: Wide = m["absent"] ?? d
  print("miss=${miss["type"]}")
  val w2: Wide = { "type": "b", "extra": 7 }
  var m2: { String: Narrow } = {}
  m2["k"] = w2
  val g2 = m2["k"]
  if g2 != null then print("narrowstore=${g2["type"]}")
main()
"#);
    assert_eq!(out, vec!["coalesce=a", "miss=dflt", "narrowstore=b"]);
}

#[test]
fn test_map_bare_record_value_narrowed_index_read() {
    // index-place narrowing gives the second m["k"] a BARE Wide result type — exercises the
    // boxed-slot → fresh-sealed projection read arm.
    let out = run(r#"import { print } from "std/io"
type Wide = { "type": String, "extra": Int32 }
val main = () =>
  val w: Wide = { "type": "nr", "extra": 7 }
  var m: { String: Wide } = {}
  m["k"] = w
  if m["k"] != null then
    print("narrowed=${m["k"]["type"]} extra=${m["k"]["extra"]}")
main()
"#);
    assert_eq!(out, vec!["narrowed=nr extra=7"]);
}

#[test]
fn test_generic_inner_named_fn_captures_and_mutates() {
    // Variant: inner closure captures the generic param AND a `var` counter. Each specialisation
    // must capture its own `x` value (not bleed across specialisations).
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val accumulate = <T>(x: T): (() => T) =>
  var seen = 0
  val capture = () =>
    seen = seen + 1
    return x
  return capture
val main = () =>
  val getInt = accumulate(99)
  val getStr = accumulate("hello")
  print(toString(getInt()))
  print(getStr())
  print(toString(getInt()))
main()
"#);
    assert_eq!(out, vec!["99", "hello", "99"]);
}

#[test]
fn test_generic_inner_named_fn_callback_devirt_axis() {
    // CallbackDevirt-axis variant: a user HOF with an inner named function is called with two
    // distinct named no-capture predicates, minting two devirt specs. Each spec's `inner` must
    // get a distinct LLVM symbol (the same collision would occur on the devirt spec as on the
    // generic spec if rename_inner_fns were not applied in the shared worklist drain).
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"
val applyCount = <T>(xs: T[], pred: (T) => Boolean): Int32 =>
  val inner = (x: T) => pred(x)
  var count = 0
  xs.for(x => if inner(x) then count = count + 1)
  return count
val isEven = (x: Int32) => x % 2 == 0
val isBig  = (x: Int32) => x > 5
val xs = [1, 2, 3, 4, 6, 8]
print(toString(applyCount(xs, isEven)))
print(toString(applyCount(xs, isBig)))
"#);
    assert_eq!(out, vec!["4", "2"]);
}

#[test]
fn test_overload_bare_reference_is_error() {
    // An overloaded name cannot be used as a value — only called.
    let err = run_expect_err(r#"val f = (a: Int32): Int32 => a
val f = (a: String): Int32 => 0
val g = f
"#);
    assert!(err.contains("cannot be used as a value"), "got: {err}");
}

/// #931: a callback returning a scalar where an array is expected must say what was expected
/// (not end in an empty "the return type doesn't match:"), show the alias by name, and hint at
/// `map` for flatMap.
#[test]
fn test_check_callback_return_mismatch_explained_with_alias_and_flatmap_hint() {
    let (ok, output) = check_source(
        r#"import { flatMap } from "std/iter"
type P = [Int32, Int32]
val ps: P[] = [[1, 2]]
val r = ps.flatMap((p: P) => 1)
"#,
    );
    assert!(!ok, "expected type error");
    assert!(
        output.contains("Argument 2 has type (P, Int32) => Int32, expected (P, Int32) => _[]"),
        "alias should print by name, got:\n{output}"
    );
    assert!(
        output.contains("the return type doesn't match:")
            && output.contains("expected an array (`_[]`), found `Int32`"),
        "missing concrete explanation, got:\n{output}"
    );
    assert!(
        output.contains("flatMap's callback must return an array; use map to return a single value"),
        "missing flatMap hint, got:\n{output}"
    );
}

// ADR-012 amendment: an empty `{}` seed takes its type from an explicitly-annotated lambda
// parameter in the same call (`reduce`'s `U` is pinned by `acc: { String: Int32 }`).
#[test]
fn test_empty_map_seed_typed_from_callback_annotation() {
    let output = run(r#"import { print } from "std/io"
import { reduce } from "std/iter"
val nums = ["a", "b", "b"]
val freq = nums.reduce({}, (acc: { String: Int32 }, id) =>
  acc[id] = (acc[id] ?? 0) + 1
  return acc
)
print(freq)
val freq2 = reduce(nums, {}, (acc: { String: Int32 }, id) =>
  acc[id] = (acc[id] ?? 0) + 10
  return acc
)
print(freq2["b"])
"#);
    assert_eq!(output, vec![r#"{"a": 1, "b": 2}"#, "20"]);
}

// ADR-012 amendment: same for an empty `[]` seed.
#[test]
fn test_empty_array_seed_typed_from_callback_annotation() {
    let output = run(r#"import { print } from "std/io"
import { reduce } from "std/iter"
import { push, length } from "std/array"
val nums = ["a", "b", "b"]
val out = nums.reduce([], (acc: String[], x) =>
  acc.push("${x}!")
  return acc
)
print(out)
val ints = [1, 2, 3].reduce([], (acc: Int64[], x) =>
  acc.push(x * 2)
  return acc
)
print(length(ints))
print(ints[2])
"#);
    assert_eq!(output, vec![r#"["a!", "b!", "b!"]"#, "3", "6"]);
}

// ADR-012 amendment: with no annotation anywhere, the hint does not fire and behaviour is
// unchanged. An empty `{}` seed keeps its bottom-up empty-record typing — it is NOT a
// `{ String: Int32 }` map, so a map-style body still fails to check — and an un-annotated `[]`
// seed keeps being solved from the callback body as before.
#[test]
fn test_empty_seed_without_callback_annotation_unchanged() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { reduce } from "std/iter"
val freq = ["a"].reduce({}, (acc, id) =>
  acc[id] = (acc[id] ?? 0) + 1
  return acc
)
print(freq)
"#);
    assert!(err.contains("Error"), "expected a compile error, got: {err}");
    assert!(
        !err.contains("panicked"),
        "expected a type error, not a compiler crash, got: {err}"
    );
    let output = run(r#"import { print } from "std/io"
import { reduce } from "std/iter"
import { push } from "std/array"
val rec = ["a"].reduce({}, (acc, id) => acc)
print(rec)
val out = ["a"].reduce([], (acc, x) =>
  acc.push(x)
  return acc
)
print(out)
"#);
    assert_eq!(output, vec!["{}", r#"["a"]"#]);
}

/// Nested array-destructuring param `([a, [b, c]]) => …`.
#[test]
fn test_destructure_lambda_nested_array() {
    let output = run(r#"import { print } from "std/io"

val f = ([a, [b, c]]: AnyVal) => print(a + b + c)
f([1, [2, 3]])
"#);
    assert_eq!(output, vec!["6"]);
}

/// Rest element in an array-destructuring param `([a, ...rest]) => …`.
#[test]
fn test_destructure_lambda_array_rest() {
    let output = run(r#"import { print } from "std/io"
import { length } from "std/array"

val f = ([a, ...rest]: Int32[]) => print(a + rest.length())
f([10, 1, 2, 3])
"#);
    // a = 10, rest = [1,2,3] → 10 + 3 = 13
    assert_eq!(output, vec!["13"]);
}

/// Negative: an array LITERAL argument (no trailing `=>`) must still parse as a literal, not be
/// mistaken for a bare destructuring lambda. Likewise a record literal and a `[..].method()` call.
#[test]
fn test_destructure_lambda_literal_not_a_lambda() {
    let (ok, output) = check_source(r#"import { print } from "std/io"
import { push, length } from "std/array"

var xs: Int32[][] = [[0]]
xs.push([1, 2])
val obj: { "a": Int32 } = { "a": 1 }
print([1, 2].length())
print(obj["a"])
"#);
    assert!(ok, "expected literals to parse cleanly, got:\n{}", output);
}

/// A lambda parameter that reuses an outer binding name is a compile-time error.
#[test]
fn test_shadowing_lambda_param_is_rejected() {
    // `x` is bound at module level; the lambda parameter `x` shadows it.
    let (ok, output) = check_source(
        r#"import { print } from "std/io"
import { map } from "std/iter"
val x = 1
val result = [1, 2, 3].map(x => x + 1)
"#,
    );
    assert!(
        !ok,
        "expected shadowing of outer `x` by lambda param to be rejected:\n{}",
        output
    );
    assert!(
        output.contains("shadows a binding from an enclosing scope"),
        "expected the shadowing diagnostic, got:\n{}",
        output
    );
}

/// Sibling lambdas may reuse the same parameter name — only inner-shadows-outer is forbidden.
#[test]
fn test_shadowing_sibling_lambdas_same_param_accepted() {
    // Two sibling `.map` / `.filter` chains both use `x` as their param: no shadowing.
    let (ok, output) = check_source(
        r#"import { map, filter } from "std/iter"
val result = [1, 2, 3].map(x => x * 2).filter(x => x > 2)
"#,
    );
    assert!(
        ok,
        "expected sibling-lambda param reuse to be accepted, but it failed:\n{}",
        output
    );
}

// ── TypeScript-style utility types (Partial/Required/Pick/Omit/NonNullable/Exclude/
//    Extract/ReturnType/Parameters/Record) + keyof + indexed access ──────────────────

#[test]
fn test_utility_partial_and_required() {
    let output = run(r#"import { print } from "std/io"

type User = { "id": Int32, "name": String, "email": String | Null }

type Patch = Partial<User>
type FullUser = Required<User>

val p: Patch = { "id": 1, "name": "ann", "email": null }
val f: FullUser = { "id": 2, "name": "bob", "email": "b@x" }

print(p["name"])
print(f["email"])
"#);
    assert_eq!(output, vec!["ann", "b@x"]);
}

#[test]
fn test_nullable_sumnode_closure_returns() {
    // PERFORMANCE.md § Nullable sums: an `S | Null` result of an INDIRECT closure call (the boxed closure ABI) is projected
    // into a raw nullable `*SumNode`, and a closure body merging a captured `*SumNode` with `null`
    // keeps a NullableSumNode phi (a SumNode one materialized the null: a segfault).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { map, for, range } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Ex = Num | Neg
val evN = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - evN(e["x"])
  else => 100
val t: Ex = { "k": "neg", "x": { "k": "num", "v": 3 } }
val apply = (f: (Int32) => Ex | Null, n: Int32): Int32 => evN(f(n))
val mkf = (base: Ex) => (n: Int32): Ex | Null => if n > 0 then base else null
val h = mkf(t)
print(apply(h, 1))
print(apply(h, 0))
print(evN(h(2)))
val ts: Ex[] = [t, t]
val ns = ts.map(x => if evN(x) < 0 then x else null)
print(ns)
var acc = 0
range(0, 2000).for(i =>
  acc = acc + apply(h, i % 2) + evN(h(i))
)
print(acc)
"#);
    assert_eq!(
        output,
        vec![
            "-3",
            "100",
            "-3",
            "[{\"k\": \"neg\", \"x\": {\"k\": \"num\", \"v\": 3}}, {\"k\": \"neg\", \"x\": {\"k\": \"num\", \"v\": 3}}]",
            "91103",
        ]
    );
}

#[test]
fn test_recursive_sub_union_captured_by_closure() {
    // #215 review: a narrowed `*SumNode` captured by a closure was stored in the env at the
    // sub-union's type: a recursive sub-union (boxed) `CloneBox`ed the raw node, and a
    // non-recursive `B | C` of `A | B | C` read `B` with the wrong tags. It is now captured at the
    // stored sum type.
    let output = run_rc_strict(&format!(r#"import {{ print }} from "std/io"
import {{ for, map }} from "std/iter"
{SUB_UNION_163_PRELUDE}val f = (e: Ex): Int32 => match e
  is Num => 0
  else => [1].map(_ => match e
    is Neg => 1
    is Add => 2)[0]
val g = (e: Ex): Int32 => match e
  is Num => 0
  else => [10].map(m => m + evOp(e))[0]
print(f({{ "k": "num", "v": 1 }}))
print(f({{ "k": "neg", "x": {{ "k": "num", "v": 1 }} }}))
print(f({{ "k": "add", "l": {{ "k": "num", "v": 1 }}, "r": {{ "k": "num", "v": 2 }} }}))
print(g({{ "k": "add", "l": {{ "k": "num", "v": 1 }}, "r": {{ "k": "neg", "x": {{ "k": "num", "v": 5 }} }} }}))
type A = {{ "k": "a", "v": Int32 }}
type B = {{ "k": "b", "w": Int32 }}
type C = {{ "k": "c", "s": String }}
type S = A | B | C
val h = (x: S): String => match x
  is A => "A"
  else => [1].map(_ => match x
    is B => "B"
    is C => "C")[0]
print(h({{ "k": "b", "w": 2 }}))
print(h({{ "k": "c", "s": "z" }}))
"#));
    assert_eq!(output, vec!["0", "1", "2", "6", "B", "C"]);
}

#[test]
fn test_int_literal_with_annotated_callback_is_not_an_index_param_error() {
    // Issue #36: `T` bound to Int32 by the literal `5` must not make an `Int64`-annotated callback
    // parameter look like a (wrongly annotated) iterator index. It type-checks, builds and runs.
    let out = run(r#"import { print } from "std/io"
val f = <T>(arr: T[], item: T, g: (T) => Boolean) => g(item)
print(f([], 5, (x: Int64) => x > 1))
print(f([], 0, (x: Int64) => x > 1))
"#);
    assert_eq!(out, vec!["true", "false"]);

    // A T pinned by a NON-literal argument is not rebound by the annotation: still rejected.
    let err_pinned = run_expect_err(r#"import { print } from "std/io"
val f = <T>(arr: T[], g: (T) => Boolean) => g(arr[0])
val xs: Int32[] = [1, 2]
print(f(xs, (x: Int64) => x > 1))
"#);
    assert!(!err_pinned.is_empty(), "expected a rejection");

    // A genuine wrong index annotation still gets the dedicated message.
    let err = run_expect_err(r#"import { print } from "std/io"
import { map } from "std/iter"
print(map([1, 2, 3], (x, i: String) => x))
"#);
    assert!(
        err.contains("index parameter of an iterator callback must be Int32"),
        "got: {}",
        err
    );
    let err2 = run_expect_err(r#"
val apply = (f: (Int32, Int32) => Int32) => f(1, 2)
val r = apply((x, i: String) => x)
"#);
    assert!(
        err2.contains("index parameter of an iterator callback must be Int32"),
        "got: {}",
        err2
    );
}

#[test]
fn test_toplevel_destructure_visible_to_closures_and_functions() {
    // Issue #94: top-level object/array destructuring bindings must be published as module
    // globals so closures and top-level functions can read them.
    let output = run_rc_strict(r#"import { print } from "std/io"
val m = { "a": 5, "b": "hi", "c": 1 }
val { "a": x, "b": y, ...rest } = m
val arr = [1, 2, 3, 4]
val [p, q, ...tail] = arr
val f = () => x + p
val g = (): Int32 => x + q
val h = (): String => "${y}-${rest}"
val t = () => tail
print(f())
print(g())
print(h())
print(t())
"#);
    assert_eq!(output, vec!["6", "7", r#"hi-{"c": 1}"#, "[3, 4]"]);
}

#[test]
fn test_toplevel_string_map_destructure_visible_to_closures() {
    let output = run_rc_strict(r#"import { print } from "std/io"
val m: { String: Int32 } = { "a": 5, "b": 6 }
val { "a": x, "b": y, "z": zz } = m
val f = () => (x ?? 0) + (y ?? 0)
val g = () => zz
print(f())
print(g())
"#);
    assert_eq!(output, vec!["11", "null"]);
}

#[test]
fn test_indirect_closure_returning_arg_box_is_not_freed() {
    // Review of #199: a union-returning closure may return one of its arg boxes at +0; the caller's
    // arg-shell free must be pointer-distinct from the result.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"

var t = 0
range(0, 200).for(i =>
  val pick = (a: Int32 | Null, b: Int32 | Null): Int32 | Null => if i > 100 then b else a
  val r = pick(1000, 2000)
  if r != null then t = t + 1 else t = t
)
print(t)
"#);
    assert_eq!(output, vec!["200"]);
}

/// #217 review: a closure DECLARED `: AnyVal` that returns a sum must hand dynamic code a
/// materialized map (not a keep-packed sum box): field reads, `keys` and JSON output all work.
#[test]
fn test_anyval_closure_returning_sum_is_dynamically_readable() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
import { keys } from "std/object"
type Leaf = { "k": "leaf", "v": Int64 }
type Cons = { "k": "cons", "v": Int64, "rest": List }
type List = Leaf | Cons
val mk = (n: Int64): List => { "k": "cons", "v": n, "rest": { "k": "leaf", "v": 0 } }
val r = [1, 2].map((n: Int64): AnyVal => mk(n))
print(toString(r[0]["v"]))
print(toString(keys(r[0])))
print(toString(r))
"#);
    assert_eq!(
        output,
        vec![
            "1",
            r#"["k", "v", "rest"]"#,
            r#"[{"k": "cons", "v": 1, "rest": {"k": "leaf", "v": 0}}, {"k": "cons", "v": 2, "rest": {"k": "leaf", "v": 0}}]"#,
        ]
    );
}

#[test]
fn test_local_closure_sum_param_issue_218() {
    // #218: a closure value is a boxed-ABI wrapper, but a `*SumNode` (or `S | Null`) arg of a
    // DIRECT call through a local closure was passed as the raw node, so the wrapper read it as a
    // `TaggedVal*` and segfaulted. Covers plain, capturing, nullable, single-variant-narrowed
    // arguments, and closures handed to a combinator / higher-order param.
    let output = run_rc_strict(
        r##"import { print } from "std/io"
import { map } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
type Op = Neg | Add
val ev = (e: Ex): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
val w = (e: Ex): String => match e
  is Num => "w(num)"
  is Neg => "w(neg)"
  is Add => "w(add)"
val wn = (e: Ex | Null): String => match e
  is Null => "w(null)"
  is Num => "w(num)"
  is Neg => "w(neg)"
  is Add => "w(add)"
val wo = (o: Op | Null): String => match o
  is Null => "o(null)"
  is Neg => "o(neg)"
  is Add => "o(add)"
val apply = (f: (Ex) => String, e: Ex): String => f(e)
val mk = (n: Int32): Int32 =>
  val e: Ex = { "k": "add", "l": { "k": "num", "v": n }, "r": { "k": "num", "v": 3 } }
  val k = (x: Ex): Int32 => ev(x)
  return k(e)
val mkCap = (n: Int32): Int32 =>
  val e: Ex = { "k": "neg", "x": { "k": "num", "v": n } }
  val k = (x: Ex): Int32 => ev(x) + n
  return k(e)
val mkNull = (n: Int32): Int32 =>
  val e: Ex = { "k": "neg", "x": { "k": "num", "v": n } }
  val k = (x: Ex | Null): Int32 => match x
    is Null => 100
    else => ev(x)
  return k(e) + k(null)
val mkMap = (n: Int32): Int32 =>
  val es: Ex[] = [{ "k": "neg", "x": { "k": "num", "v": n } }]
  val k = (x: Ex): Int32 => ev(x) + n
  return es.map(k)[0] + es.map((x: Ex): Int32 => ev(x) * 2)[0]
val route = (e: Ex): String => match e
  is Num => "num"
  is Add => "add"
  else =>
    val a = (x: Ex): String => w(x)
    val b = (x: Ex | Null): String => wn(x)
    val c = (x: Op | Null): String => wo(x)
    "${a(e)} ${b(e)} ${c(e)} ${apply(a, e)} ${apply(x => w(x), e)} ${[e].map(a)[0]}"
val x: Ex = { "k": "neg", "x": { "k": "num", "v": 4 } }
print(mk(2))
print(mkCap(2))
print(mkNull(2))
print(mkMap(2))
print(route(x))
"##,
    );
    assert_eq!(
        output,
        vec!["5", "0", "98", "-4", "w(neg) w(neg) o(neg) w(neg) w(neg) w(neg)"]
    );
}

#[test]
fn test_same_named_local_closures_in_different_functions() {
    // #218 (found while fixing it): local closures were emitted under their binding name, so two
    // functions each binding a local `k` shared one symbol and the second called the first's body.
    let output = run_rc_strict(
        r##"import { print } from "std/io"
val a = (n: Int32): Int32 =>
  val k = (x: Int32): Int32 => x + 1
  return k(n)
val b = (n: Int32): Int32 =>
  val k = (x: Int32): Int32 => x * 10
  return k(n)
print(a(2))
print(b(2))
"##,
    );
    assert_eq!(output, vec!["3", "20"]);
}

/// #239: the expected type reaches a record literal returned by a lambda passed to a generic thunk.
#[test]
fn test_expected_type_reaches_lambda_record_literal_for_generic_thunk() {
    let out = run(r#"import { print } from "std/io"
import { async, await } from "std/async"
type T = { "k": "a", "v": Int32 } | { "k": "b", "s": String }
val mkp = <X>(g: () => X): X[] => [g()]
val arr: T[] = mkp(() => { "k": "b", "s": "hi" })
val tp: Promise<T> = async(() => { "k": "b", "s": "hi" })
print(arr)
print(await(tp))
"#);
    assert_eq!(out, vec![r#"[{"k": "b", "s": "hi"}]"#, r#"{"k": "b", "s": "hi"}"#]);
}

// #267: a closure value called with a non-null `Tree | Null` argument (boxed closure ABI).
#[test]
fn test_closure_nullable_record_param_non_null_arg() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { map, for } from "std/iter"
type Tree = { "v": Int32, "l": Tree | Null }
val depth = (t: Tree | Null): Int32 =>
  return match t
    is Tree => 1 + depth(t["l"])
    else => 0
val mk: Tree = { "v": 1, "l": { "v": 2, "l": null } }
val app = (x: Tree | Null, f: (Tree | Null) => Int32): Int32 => f(x)
print(app(mk, y => 7))
print(app(mk, depth))
print(app(mk, y => depth(y)))
print(app(null, y => depth(y)))
val gen2 = <T>(xs: T[], f: (T) => Int32): Int32 =>
  var s = 0
  xs.map(x => f(x)).for(k => s = s + k)
  return s
val arr: (Tree | Null)[] = [mk, null, mk]
print(arr.gen2(x => depth(x)))
"#);
    assert_eq!(output, vec!["7", "2", "2", "0", "4"]);
}

// `(R | Null)[]` element reads: chained field read and passing an element to a closure value.
#[test]
fn test_nullable_record_array_element_chained_and_closure_arg() {
    let output = run_rc_strict(r#"import { print } from "std/io"
type Tree = { "v": Int32, "l": Tree | Null }
val depth = (t: Tree | Null): Int32 =>
  return match t
    is Tree => 1 + depth(t["l"])
    else => 0
val mk: Tree = { "v": 1, "l": { "v": 2, "l": null } }
val app = (x: Tree | Null, f: (Tree | Null) => Int32): Int32 => f(x)
val arr: (Tree | Null)[] = [mk, null]
print(arr[0]["v"])
print(app(arr[0], y => 7))
print(app(arr[0], depth))
print(app(arr[1], depth))
"#);
    assert_eq!(output, vec!["1", "7", "2", "0"]);
}

// A combinator callback that returns its own `R | Null` argument (the result box IS the arg box).
#[test]
fn test_generic_map_nullable_record_closure_returns_its_arg() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { map } from "std/iter"
type In = { "a": Int32, "b": String }
val i0: In = { "a": 5, "b": "x" }
val mapT = <T, U>(xs: T[], f: (T) => U): U[] => xs.map(f)
print(mapT([i0], (t: In | Null): In | Null => t))
print(mapT([i0, i0], (t: In): In | Null => t))
"#);
    assert_eq!(
        output,
        vec![
            r#"[{"a": 5, "b": "x"}]"#,
            r#"[{"a": 5, "b": "x"}, {"a": 5, "b": "x"}]"#,
        ]
    );
}

/// #296 review: `lin build main.lin` (bare filename, empty parent) must give root-relative module
/// keys, so symbol names do not depend on the checkout path.
#[test]
fn test_bare_entry_filename_gives_checkout_independent_symbols() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_bare_{}", id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("leaf.lin"), "export val v = (): Int32 => 5\n").unwrap();
    fs::write(dir.join("main.lin"), "import { print } from \"std/io\"\nimport { v } from \"./leaf\"\nprint(v())\n").unwrap();
    let out = lin_cmd()
        .args(["build", "main.lin", "-o", "main_bin"])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ll = fs::read_to_string(dir.join("main_bin.ll")).expect("IR not emitted");
    let dir_name = dir.file_name().unwrap().to_string_lossy().replace(['-', '.'], "_");
    assert!(!ll.contains(&dir_name), "absolute checkout path leaked into symbol names");
    assert!(ll.contains("_leaf_h"), "expected the root-relative key in the leaf symbols");
    let _ = fs::remove_dir_all(&dir);
}

/// The refcounted cell outlives its creating function when a closure escapes, and the shared value
/// is released by the last owner (a heap-typed `var`, a returned counter closure).
#[test]
fn test_escaping_closure_keeps_captured_var_cell_alive() {
    let out = run(r##"import { print } from "std/io"
import { toString } from "std/string"
val mk = (): (() => String) =>
  var s = "a"
  var n = 0
  val f = (): String =>
    n = n + 1
    s = "${s}x"
    return "${s}${toString(n)}"
  return f
val f = mk()
val g = mk()
print(f())
print(f())
print(g())
"##);
    assert_eq!(out, vec!["ax1", "axx2", "ax1"]);
}

/// A closure created inside a (non-inlined) combinator callback that escapes keeps the captured
/// `var` cell alive: the safe-callback context describes the OUTER closure, not closures nested in
/// its body, so the inner closure must own a reference on the cell (it used to capture it
/// borrow-only and read freed memory).
#[test]
fn test_closure_nested_in_combinator_callback_keeps_cell_alive() {
    let out = run(r##"import { print } from "std/io"
import { map } from "std/iter"
val mk = (): (() => String) =>
  var t = "hello"
  val fs = [1, 2].map(x => () => "${t}${x}")
  t = "world"
  return fs[1]
val f = mk()
val junk = [1, 2, 3].map(i => "overwrite${i}")
print(f())
"##);
    assert_eq!(out, vec!["world2"]);
}

/// A closure stored in the `var` it captures: the call works. The cycle (cell -> closure -> env -> cell, PERFORMANCE.md § Captured var cells) is
/// broken before the function returns so the program is leak-free under the sanitizer.
#[test]
fn test_recursive_closure_through_captured_var_works() {
    let out = run(r##"import { print } from "std/io"
import { toString } from "std/string"
val total = (n: Int32): Int32 =>
  var f = (k: Int32): Int32 => 0
  f = (k: Int32): Int32 => if k == 0 then 0 else k + f(k - 1)
  val r = f(n)
  f = (k: Int32): Int32 => 0
  return r
print(toString(total(10)))
"##);
    assert_eq!(out, vec!["55"]);
}

#[test]
fn test_s7_records_keep_identity_through_closures_combinators_and_maps_issue_291() {
    // #291: a record that goes through a closure, a captured `var`, an array combinator or a typed map
    // comes back as the SAME record (reference semantics): a write through the result is visible
    // through the original. One function per crossing, like the boundary fuzzer's chains. (The
    // anonymous-record field crossing is the next step.)
    let output = run_rc_strict(r#"import { print } from "std/io"
import { map, filter, reduce } from "std/iter"
type P = { "x": Int32, "name": String }
type N = { "x": Int32, "tag": String | Null }
val closure = (): Null =>
  val p: P = { "x": 1, "name": "p" }
  val f = () => p
  val c: P = f()
  c["x"] = 10
  print(p["x"])
  null
val capvar = (): Null =>
  val p: P = { "x": 1, "name": "p" }
  var t: P = p
  val g = () => t
  val c: P = g()
  c["x"] = 20
  print(p["x"])
  null
val mapped = (): Null =>
  val p: P = { "x": 1, "name": "p" }
  val m: (P)[] = [p].map(v => v)
  val c: P = m[0]
  c["x"] = 30
  print(p["x"])
  null
val filtered = (): Null =>
  val p: P = { "x": 1, "name": "p" }
  val m: (P)[] = [p].filter(v => true)
  val c: P = m[0]
  c["x"] = 40
  print(p["x"])
  null
val reduced = (): Null =>
  val p: P = { "x": 1, "name": "p" }
  val c: P = [p].reduce(p, (acc, v) => v)
  c["x"] = 50
  print(p["x"])
  null
val typedMap = (): Null =>
  val p: P = { "x": 1, "name": "p" }
  val m: { String: P } = { "k": p }
  val c: P = m["k"] ?? p
  c["x"] = 60
  print(p["x"])
  null
val nullableFieldRecord = (): Null =>
  val n: N = { "x": 1, "tag": null }
  val f = () => n
  val c: N = f()
  c["x"] = 7
  val m: (N)[] = [n].map(v => v)
  val d: N = m[0]
  d["x"] = 8
  print(n["x"])
  null
closure()
capvar()
mapped()
filtered()
reduced()
typedMap()
nullableFieldRecord()
"#);
    assert_eq!(output, vec!["10", "20", "30", "40", "50", "60", "8"]);
}

/// #426: a closure reassigning a captured sum-typed `var` was a heap use-after-free. The lowerer's
/// `FreeBoxShell` of the projected sum temp was emitted as `lin_tagged_free_box`, which deallocated the
/// raw `*SumNode` (sharing its pointer with the cell's `CloneBox`) as a 16-byte TaggedVal shell.
#[test]
fn test_closure_reassigning_a_captured_sum_var_is_sound() {
    let prelude = r#"import { print } from "std/io"
import { toString } from "std/string"
import { reduce } from "std/iter"

type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
val ev = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
  else => 100
val mk = (i: Int32): Ex => { "k": "neg", "x": { "k": "num", "v": i } }
"#;
    let plain = format!("{prelude}{}", r#"val run = (): Int32 =>
  var acc: Ex = { "k": "num", "v": 1 }
  val f = (i: Int32) =>
    acc = mk(i)
    return 0
  f(1)
  f(2)
  return ev(acc)
print(toString(run()))
"#);
    let nullable = format!("{prelude}{}", r#"val run = (): Int32 =>
  var acc: Ex | Null = { "k": "num", "v": 1 }
  val f = (i: Int32) =>
    acc = mk(i)
    return 0
  val g = () =>
    acc = null
    return 0
  f(1)
  f(2)
  val mid = ev(acc)
  g()
  f(3)
  return mid * 1000 + ev(acc)
print(toString(run()))
"#);
    let nested = format!("{prelude}{}", r#"val run = (): Int32 =>
  var acc: Ex = { "k": "num", "v": 1 }
  val f = (i: Int32) =>
    acc = { "k": "add", "l": acc, "r": mk(i) }
    return 0
  f(1)
  f(2)
  f(3)
  return ev(acc)
print(toString(run()))
"#);
    // A record literal passed straight to a sum-typed parameter (the guarded `FreeBoxShellIfDistinct`
    // of the projected node) and a callee that hands the same node back.
    let arg_literal = format!("{prelude}{}", r#"val id = (e: Ex): Ex => e
print(toString(ev({ "k": "num", "v": 3 })))
print(toString(ev(id({ "k": "neg", "x": { "k": "num", "v": 4 } }))))
"#);
    // An inline reduce whose body returns the element itself.
    let reduce_elem = format!("{prelude}{}", r#"val xs: Ex[] = [{ "k": "num", "v": 1 }, { "k": "neg", "x": { "k": "num", "v": 2 } }]
val init: Ex = { "k": "num", "v": 0 }
print(toString(ev(xs.reduce(init, (acc: Ex, x: Ex) => x))))
"#);
    for (src, want) in [
        (plain, "-2"),
        (nullable, "-2003"),
        (nested, "-5"),
        (arg_literal, "3,-4"),
        (reduce_elem, "-2"),
    ] {
        for asan in [false, true] {
            if let Some(output) = run_asan_case(&src, asan, asan) {
                assert_eq!(output.join(","), want, "asan={asan}\n{src}");
            }
        }
    }
}

/// Review of #346: an import's indirect calls (`apply(f, x)`, a combinator over a callback) can reach a closure defined in the
/// entry module or in a later import, so their guarded frees must survive until the whole program is known. Two modules, the
/// callbacks forward their union argument through `frozen`; ASan (output must match).
#[test]
fn test_union_indirect_calls_in_an_import_reach_closures_of_later_modules() {
    let lib = r#"import { map, filter } from "std/iter"
type V = Int32 | String
export val apply = (f: (V) => V, x: V): V => f(x)
export val applyAll = (f: (V) => V, xs: V[]): V[] => xs.map(f)
export val keep = (xs: V[], p: (V) => Boolean): V[] => xs.filter(p)
"#;
    let main = r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { frozen } from "std/async"
import { apply, applyAll, keep } from "./{LIB}"
type V = Int32 | String
val run = (n: Int32): Int32 =>
  print(toString(apply((x: V): V => frozen(x), "ap${n}")))
  val ws = applyAll((x: V): V => frozen(x), ["p${n}", 2, "q${n}"])
  val ks = keep(["k${n}", 3, "m${n}"], (x: V): Boolean => x != 3)
  return length(ws) + length(ks)
print(toString(run(1)))
"#;
    let want: Vec<String> = vec!["ap1", "5"].iter().map(|s| s.to_string()).collect();
    assert_eq!(run_asan_case_lib(main, Some(lib), false, false).expect("build"), want, "plain build");
    if let Some(out) = run_asan_case_lib(main, Some(lib), true, false) {
        assert_eq!(out, want, "ASan");
    }
}

/// #399 / #397 review: a partial application (`f(x,)`) outlives the call that built it, so it must OWN what it was
/// given. The supplied arguments used to be stored without a reference and the caller released its own references right
/// after the call: a use after free. Covered: the direct path (`f(x,)`) and the boxed closure-value path (a function
/// received as a parameter, `f(x,)`), with a closure, string, array, scalar, union, sealed record, nullable record, sum
/// and nullable sum argument, and partials called from an `async` thunk (the capture descriptor also drives the thread
/// transfer, so an all-scalar partial needs one). Exact verifier, ASan and the leak detector.
#[test]
fn test_partial_application_owns_the_arguments_it_was_given() {
    partial_application_all_argument_kinds();
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
type V = Int32 | String
val apply = (f: (Int32) => Int32, x: Int32): Int32 => f(x)
val make = (k: Int32): (Int32) => Int32 => apply(y => y + k,)
val addAll = (s: String, xs: Int32[], n: Int32, v: V, f: (Int32) => Int32, z: Int32): String => "${s}${toString(xs)}${n}${toString(v)}${toString(f(1))}${z}"
val mk2 = (i: Int32): (Int32) => String =>
  val s = "s${i}"
  val xs = [i, i + 1]
  val v: V = "v${i}"
  return addAll(s, xs, 5, v, y => y * i,)
val g = make(3)
print(toString(g(4)))
val h = mk2(2)
print(h(7))
print(h(8))
val m = make(10)
print(toString(m(1)))
"#;
    let want: Vec<String> = ["7", "s2[2, 3]5v227", "s2[2, 3]5v228", "11"].iter().map(|s| s.to_string()).collect();
    for asan in [false, true] {
        if let Some(out) = run_asan_case(src, asan, asan) {
            assert_eq!(out, want, "asan={asan}");
        }
    }
}

// ADR-017: a bare `AnyVal` argument binds the type parameters of a generic container
// param (tuple, array, plain `T`) to `AnyVal` instead of failing "cannot infer a concrete
// type" at monomorphization. (A bare `AnyVal` holding a FUNCTION can no longer be built: #474 rejects
// widening a function to `AnyVal`, so the callable param forms are unreachable from user code.)
#[test]
fn test_bare_anyval_binds_generic_params() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { sort } from "std/array"

val tup = <T>(p: [String, T]): T => p[1]
val swap = <T, U>(p: [T, U]): [U, T] => [p[1], p[0]]
val first = <T>(xs: T[]): T => xs[0]
val ident = <T>(x: T): T => x

val main = (): Null =>
  val t: AnyVal = ["k", 7]
  val xs: AnyVal = [{ "k": 2 }, { "k": 1 }]
  print(toString(tup(t)))
  print(toString(swap(t)))
  print(toString(first(xs)))
  print(toString(ident(xs)))
  print(toString(sort(xs, (a: AnyVal, b: AnyVal): Int32 => a["k"] - b["k"])))
  null
main()
"#);
    assert_eq!(
        output,
        vec!["7", "[7, \"k\"]", "{\"k\": 2}", "[{\"k\": 2}, {\"k\": 1}]", "[{\"k\": 1}, {\"k\": 2}]"]
    );
}

// ADR-017: the AnyVal binding never overrides a concrete sibling binding, in either argument order,
// so the checker and the monomorphizer agree on `T` (a disagreement stored a string as 0).
#[test]
fn test_bare_anyval_tuple_does_not_override_a_concrete_binding() {
    let err = run_expect_err(
        r#"import { print } from "std/io"
import { push } from "std/array"
val twiceT = <T>(x: T, p: [T, Int32]): T[] => [x, x]
val main = (): Null =>
  val ft: AnyVal = [1, 2]
  val b = twiceT(5, ft)
  b.push("x")
  print("unreachable")
  null
main()
"#,
    );
    assert!(err.contains("expected"), "got: {err}");
}

#[test]
fn test_bare_anyval_tuple_first_then_concrete_is_rejected_too() {
    let err = run_expect_err(
        r#"import { push } from "std/array"
val twiceT = <T>(p: [T, Int32], x: T): T[] => [x, x]
val main = (): Null =>
  val ft: AnyVal = [1, 2]
  val b = twiceT(ft, 5)
  b.push("x")
  null
main()
"#,
    );
    assert!(err.contains("expected"), "got: {err}");
}

/// #525 round 8: a callback for a `Number` callee parameter, outside any generic body, keeps a
/// free parameter for the call to bind (`y` is not the callee's unbound `Number` var).
#[test]
fn test_generic_number_callback_param_is_bound_by_the_call() {
    let src = r#"import { print } from "std/io"
val apply = (x: Number, g: (Number) => Number) => g(x)
print(apply(3, y => y * 2))
print(apply(2.5, y => y * 2))
val b: Int64 = 9000000000
print(apply(b, y => y + 1))
"#;
    assert_eq!(run(src), vec!["6", "5.0", "9000000001"]);
}

/// ADR-009 (#529 review, p09): a closure declared `Int32` whose body is a captured `AnyVal` returns
/// it through the boxed closure ABI; the box's kind is checked before it is returned.
#[test]
fn test_closure_returning_a_captured_anyval_checks_the_box() {
    let closure = "import { print } from \"std/io\"\nval run = (j: AnyVal) =>\n  val v = j[\"a\"]\n  val k = (): Int32 => v\n  print(k() * 2)\n";
    assert_eq!(run(&format!("{closure}run({{ \"a\": 21 }})\n")), vec!["42"]);
    let e = run_expecting_fault(&format!("{closure}run({{ \"a\": \"str\" }})\n"));
    assert!(e.contains("AnyVal value used as Int32 is String"), "{e}");
}

/// #507: a specialisation whose result is a closure over the anon param. The closure's boxed return
/// ABI reconciles the packed capture with the open result type. Calling the returned closure inline
/// and reading an open record off its result released only the box shell of the indirect call's
/// result, leaking the payload (#516).
#[test]
fn test_open_record_closure_result_of_anon_layout_specialisation() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
val mk = (o: { "b": Int32 }) => () => o
print(toString(mk({ "b": 11, "a": "s" })()["b"]))
val c = mk({ "b": 12, "a": "s" })
print(toString(c()["b"]))
"#;
    let expected = vec!["11", "12"];
    assert_eq!(run(src), expected);
    assert_eq!(run_env(src, &[("LIN_VERIFY_RC", "exact")]), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

/// #538 review: the same `Named | Null` field bound by destructuring a function PARAMETER, by a bare
/// destructuring lambda, and by a match over a boxed union scrutinee, merged through an `if` with a
/// fresh `Node | Null`. Under ASan with leak detection.
#[test]
fn test_param_lambda_and_union_match_destructured_recursive_field_through_if_merge() {
    let pre = r#"import { print } from "std/io"
import { range, for, map } from "std/iter"
type Node = { "v": Int32, "next": Node | Null }
val head: Node = { "v": 0, "next": { "v": 1, "next": null } }
val mk = (i: Int32): Node | Null => { "v": i, "next": null }
"#;
    let param = format!("{pre}val f = ({{ next }}: Node, i: Int32) => if i % 2 == 0 then next else mk(i)
range(0, 4).for(i =>
  val a = f(head, i)
  return print(if a == null then 0 else a[\"v\"]))
");
    let lambda = format!("{pre}range(0, 4).for(i =>
  val xs = [head].map({{ next }} => if i % 2 == 0 then next else mk(i))
  val a = xs[0]
  return print(if a == null then 0 else a[\"v\"]))
");
    let union_match = format!("{pre}val f = (n: Node | String, i: Int32) =>
  return match n
    is {{ \"next\": nx }} => if i % 2 == 0 then nx else mk(i)
    else => null
range(0, 4).for(i =>
  val a = f(head, i)
  return print(if a == null then 0 else a[\"v\"]))
");
    for src in [&param, &lambda, &union_match] {
        if let Some(output) = run_asan_case(src, true, true) {
            assert_eq!(output, vec!["1", "1", "1", "3"]);
        }
        assert_eq!(run(src), vec!["1", "1", "1", "3"]);
    }
}

#[test]
fn test_anon_layout_specialisation_returned_closure_array() {
    let expected = vec!["1", "2", r#"[{"b": 3, "a": "s"}]"#, "4"];
    assert_eq!(run(ANON_SPEC_RETURNED_CLOSURE_516), expected);
    assert_eq!(run_env(ANON_SPEC_RETURNED_CLOSURE_516, &[("LIN_VERIFY_RC", "exact")]), expected);
    if let Some(output) = run_asan_case(ANON_SPEC_RETURNED_CLOSURE_516, true, true) {
        assert_eq!(output, expected);
    }
}

/// #588: a sealed record crossing the closure ABI is boxed by pointer (`TAG_RECORD`) and read back
/// through the same-descriptor alias. A closure that mutates its record argument therefore mutates
/// the caller's record, exactly as a direct call does (`101`, `101` below).
#[test]
fn test_closure_record_abi_boxes_by_pointer() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"

type P = { "x": Int64, "y": Int64 }
type W = { "x": Int64, "y": Int64, "z": Int64 }
type R = { "y": Int64, "x": Int64 }
type N = { "name": String, "p": P }

val sum = (a1: P): Int64 => a1["y"] + a1["x"]
val dbl = (a2: P): Int64 => a2["y"] * 2 + a2["x"]
val fs: ((P) => Int64)[] = [sum, dbl]
val p0: P = { "x": 5, "y": 1 }
print(toString(fs[0](p0)))
print(toString(fs[1](p0)))

val w0: W = { "x": 1, "y": 2, "z": 3 }
print(toString(fs[0](w0)))
val r0: R = { "y": 10, "x": 20 }
print(toString(fs[1](r0)))

val nm = (n1: N): String => "${n1["name"]}${n1["p"]["x"]}"
val gs: ((N) => String)[] = [nm]
val n0: N = { "name": "abc", "p": { "x": 7, "y": 8 } }
print(gs[0](n0))

val bump = (a3: P): Int64 =>
  a3["x"] = a3["x"] + 100
  return a3["x"]
val hs: ((P) => Int64)[] = [bump]
val q0: P = { "x": 1, "y": 2 }
print(toString(hs[0](q0)))
print(toString(q0["x"]))

val ident = (a4: P): P => a4
val mk = (a5: P): P => { "x": a5["y"] + 1, "y": a5["x"] }
val rs: ((P) => P)[] = [ident, mk]
val ra = rs[0](p0)
val rb = rs[1](p0)
print(toString(ra["x"] + ra["y"]))
print("${rb["x"]} ${rb["y"]}")

val cap: P = { "x": 40, "y": 2 }
val getcap = (a6: P): P => cap
val cs: ((P) => P)[] = [getcap]
val rc = cs[0](p0)
print(toString(rc["x"]))

val add3 = (k: Int64, a7: P): Int64 => k + a7["x"]
val ps: ((Int64, P) => Int64)[] = [add3]
print(toString(ps[0](3, p0)))

val add3b = (a: P, k: Int64): Int64 => k + a["x"]
val psb: ((P, Int64) => Int64)[] = [add3b]
val partb = psb[0](p0,)
print(toString(partb(3)))

val narrowb = (a: { "x": Int64 }): Int64 => a["x"] + 1
val ns: (({ "x": Int64 }) => Int64)[] = [narrowb]
print(toString(ns[0](w0)))

val wide = (a: W): W => a
val ws2: ((W) => W)[] = [wide]
val w1 = ws2[0](w0)
print(toString(w1["z"]))

val job = (a: P): Int64 => a["x"] * 2
val spawnJob = (q: P) => async(() => job(q))
val th = spawnJob(p0)
print(toString(await(th)))

val anyf = (a: AnyVal): Int64 => 1
val af: ((AnyVal) => Int64)[] = [anyf]
print(toString(af[0](p0)))
"#;
    let expected = vec!["6", "7", "3", "40", "abc7", "101", "101", "6", "2 5", "40", "8", "8", "2", "3", "10", "1"];
    assert_eq!(run(src), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

/// #588 review: through a function value the closure ABI behaves exactly like the equivalent direct
/// call whatever the callee's real parameter/return types are: a record returned where a union is
/// expected is the callee's record (not a copy), a record passed to a union-typed parameter is the
/// caller's record, and a record bound by partial application is shared like one passed in a full call.
#[test]
fn test_closure_record_abi_matches_direct_calls() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"

type P = { "x": Int64, "y": Int64 }

val cap1: P = { "x": 40, "y": 2 }
val cap2: P = { "x": 40, "y": 2 }
val getcap1 = (a: P): P => cap1
val getcap2 = (a: P): P => cap2
val cs: ((P) => AnyVal)[] = [getcap2]
val p0: P = { "x": 5, "y": 1 }
val d: AnyVal = getcap1(p0)
d["x"] = 0
val r = cs[0](p0)
r["x"] = 0
print(toString(cap1["x"]))
print(toString(cap2["x"]))

val g = (m: AnyVal): Int64 =>
  m["x"] = 99
  return 0
val hs: ((P) => Int64)[] = [g]
val e0: P = { "x": 5, "y": 1 }
val e1: P = { "x": 5, "y": 1 }
g(e0)
hs[0](e1)
print(toString(e0["x"]))
print(toString(e1["x"]))

val bumpk = (a: P, k: Int64): Int64 =>
  a["x"] = a["x"] + k
  return a["x"]
val bs: ((P, Int64) => Int64)[] = [bumpk]
val q0: P = { "x": 1, "y": 2 }
val q1: P = { "x": 1, "y": 2 }
val q2: P = { "x": 1, "y": 2 }
val q3: P = { "x": 1, "y": 2 }
bumpk(q0, 100)
bs[0](q1, 100)
val part = bs[0](q2,)
part(100)
val dpart = bumpk(q3,)
dpart(100)
print(toString(q0["x"]))
print(toString(q1["x"]))
print(toString(q2["x"]))
print(toString(q3["x"]))
"#;
    let expected = vec!["0", "0", "99", "99", "101", "101", "101", "101"];
    assert_eq!(run(src), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

/// #588 review: aliasing of a record across a call must not depend on how the callee is reached.
/// For each callee parameter type (exact record, narrower record, `AnyVal`, `P | Null`) the
/// mutation visible to the caller is the direct call's, whether the callee is called directly,
/// through a typed function-value array, through an `AnyVal`-typed one, or partially applied; the
/// same holds for returns viewed as the exact, a wider, a narrower, a union or an `AnyVal` type, and
/// for generic callbacks (a `TypeVar` parameter, monomorphised).
#[test]
fn test_closure_record_abi_matrix_matches_direct_calls() {
    let cases: Vec<(&str, Vec<&str>)> = vec![
        (PARAMS, vec![
            "direct A N V U: 99 1 99 99",
            "typed  A N V U: 99 1 99 99",
            "anyval-array V: 99",
            "dpart  A N V U: 99 1 99 99",
            "tpart  A N V U: 99 1 99 99",
            "vpart V: 99",
        ]),
        (RETURNS, vec![
            "direct W as P: 1",
            "closure typed W 0  P 1  AnyVal 0  NN 1",
            "direct AnyVal 0 NN 1",
        ]),
        (GENERIC, vec![
            "direct 99 apply 99 lambda 99 for 99 applyAnyVal 99",
            "cap direct 77",
            "cap closure 55",
        ]),
    ];
    for (src, expected) in cases {
        assert_eq!(run(src), expected);
        if let Some(output) = run_asan_case(src, true, true) {
            assert_eq!(output, expected);
        }
    }
}

// #569: a recursive record's ARRAY field (`type Tree = { "kids": Tree[] }`) keeps the
// cycle-breaking `Array(Named("Tree"))`, so `xs[i]` typed the element as a bare `Named("Tree")`.
// Flowing into a `Tree`-typed slot (a `: Tree` return) the array's `TaggedVal*` box was carried
// through and then read as a sealed struct — silently wrong values (0) and, on a deeper read, a
// heap-buffer-overflow. The element type is now unrolled at the read, so the box is projected.
#[test]
fn test_bare_named_recursive_array_element_is_projected_not_the_box() {
    let src = r#"import { print } from "std/io"
import { map, reduce } from "std/iter"
type Tree = { "v": Int32, "kids": Tree[] }
val sum = (x: Tree): Int32 => x["v"] + x["kids"].reduce(0, (acc, k) => acc + sum(k))
val firstKid = (x: Tree): Tree => x["kids"][0]
val kidAt = (x: Tree, i: Int32): Tree => x["kids"][i]
val first = <T>(xs: T[]): T => xs[0]
val t: Tree = { "v": 1, "kids": [{ "v": 2, "kids": [] }, { "v": 3, "kids": [{ "v": 4, "kids": [] }, { "v": 5, "kids": [] }] }] }
print(sum(t))
print(sum(firstKid(t["kids"][1])))
print(firstKid(t)["v"])
val k = t["kids"][1]
print(k["kids"][1]["v"])
print(first(t["kids"])["v"])
val f: Tree = first(t["kids"])
print(f["v"])
print(kidAt(kidAt(t, 1), 1)["v"])
print(k["kids"].map(kid => firstKid(t)["v"] + kid["v"]))
print(firstKid(kidAt(t, 1))["kids"].reduce(0, (a, kid) => a + kid["v"]))
"#;
    let expected = vec!["15", "4", "2", "5", "2", "2", "5", "[6, 7]", "0"];
    assert_eq!(run(src), expected);

    // The issue's shape with the tree built by `fromJson`, also under the exact ownership verifier.
    // (A main-module recursive `Tree` LITERAL trips the exact verifier independently of this fix,
    // so the literal program above is not run under it.)
    let src = r#"import { print } from "std/io"
import { reduce } from "std/iter"
type Tree = { "v": Int32, "kids": Tree[] }
val sum = (x: Tree): Int32 => x["v"] + x["kids"].reduce(0, (acc, k) => acc + sum(k))
val firstKid = (x: Tree): Tree => x["kids"][0]
val r = Tree.fromJson({ "v": 1, "kids": [{ "v": 2, "kids": [] }, { "v": 3, "kids": [{ "v": 4, "kids": [] }, { "v": 5, "kids": [] }] }] })
if r is Tree then
  print(sum(r))
  print(sum(firstKid(r["kids"][1])))
  print(firstKid(r["kids"][1])["v"])
"#;
    let expected = vec!["15", "4", "4"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
}

/// PR #615 review (3): an array-pattern element over a recursive record's `(T | Null)[]` field, read off a
/// boxed element, is projected by codegen into a raw nullable struct; its repr must say so (a Boxed repr
/// released it with `lin_tagged_release`, a heap use-after-free of the element). Closure, top-level closure
/// called twice, and a function parameter. ASan only: `LIN_VERIFY_RC=exact` reports a false leak for any
/// sealed record put into a `(T | Null)[]` literal (no match needed; the leak-count runtime shows none).
#[test]
fn test_pattern_match_array_element_of_recursive_record_in_closure() {
    let in_loop = r#"import { print } from "std/io"
import { range, for } from "std/iter"
type T = { "v": Int32, "kids": (T | Null)[] }
range(0, 3).for(i =>
  val leaf: T = { "v": i, "kids": [] }
  val n: T = { "v": 100, "kids": [leaf, null] }
  val cl = () => match n
    is { "kids": [k0, _] } => "${k0 == null}"
    else => "x"
  val g = (m: T) => match m
    is { "kids": [_, k1] } => "${k1 == null}"
    else => "x"
  print("${cl()} ${g(n)}"))
"#;
    assert_pattern_review_both_modes(in_loop, &["false true", "false true", "false true"], false);
    let top = r#"import { print } from "std/io"
type T = { "v": Int32, "kids": (T | Null)[] }
val leaf: T = { "v": 1, "kids": [] }
val n: T = { "v": 100, "kids": [leaf, null] }
val cl = () => match n
  is { "kids": [k0, _] } => if k0 == null then "null" else "${k0["v"]}"
  else => "x"
print(cl())
print(cl())
"#;
    assert_pattern_review_both_modes(top, &["1", "1"], false);
}

/// #699 review: a closure made while a `var`'s variant hint is active must not keep the hint, since the
/// var can be reassigned before the closure runs. An immutable binding keeps it (it cannot change variant).
#[test]
fn test_sum_variant_hint_does_not_cross_into_a_closure_over_a_var() {
    let prelude = r#"type Nil = { "k": "nil" }
type Cons = { "k": "cons", "v": Int64, "rest": L }
type L = Nil | Cons
"#;
    let err = run_expect_err(&format!(
        "{prelude}var a: L = {{ \"k\": \"cons\", \"v\": 1, \"rest\": {{ \"k\": \"nil\" }} }}
var setter = () => null
if a is Cons then
  setter = () => a[\"v\"] = 5
a = {{ \"k\": \"nil\" }}
setter()
"
    ));
    assert!(err.contains("cannot assign to a field of a sum-typed value"), "got: {err}");
    let out = run(&format!(
        "import {{ print }} from \"std/io\"
import {{ toString }} from \"std/string\"
{prelude}val a: L = {{ \"k\": \"cons\", \"v\": 1, \"rest\": {{ \"k\": \"nil\" }} }}
var setter = () => null
if a is Cons then
  setter = () => a[\"v\"] = 5
setter()
print(toString(a[\"v\"]))
"
    ));
    assert_eq!(out, vec!["5"]);
}

// A scalar-nullable union (`Int32 | Null`) is returned as a flat `{ i1, i64 }` struct; the partial-application
// wrapper unpacks it into a boxed scalar or null like the named-function wrapper does.
#[test]
fn test_partial_application_scalar_nullable_return() {
    let out = run(r#"import { print } from "std/io"
val f = (a: Int32, b: Int32): Int32 | Null => if b == 0 then null else a + b
val g = f(1,)
print(g(2))
print(g(0))
val h = (a: Float64, b: Float64): Float64 | Null => if b < 0.0 then null else a * b
val k = h(1.5,)
print(k(2.0))
print(k(-1.0))
"#);
    assert_eq!(out, vec!["3", "null", "3.0", "null"]);
}

#[test]
fn test_anon_spec_escaping_closures_keep_declared_signatures() {
    let body = r#"range(0, 2).for(i =>
  print(run(w)["b"])
  print(runAlias(w3)["b"])
  print(run(n)["b"])
  print(app(w, x => x)["b"])
  print(mkVal(w)()[0]["b"])
  print(mkArr(w3)[0]()[0]["b"])
  print(mkP(w)({ "b": 3 })[1]["b"])
  print(mkP(w3)(n)[0]["b"])
  print(mkObj(w)["f"]()[0]["b"])
  print(local(w3))
  print(viaMap(w)[0])
  print(mkIf(w, true)()[0]["b"])
  print(mkIf(w3, false)()[1]["b"])
  return print(toString(mkVal(w3)()[0]))
)
"#;
    let src = format!("{ANON_ESCAPING_CLOSURES_DECLS}{body}");
    let once = vec!["11", "13", "15", "11", "11", "13", "3", "13", "11", "13", "11", "11", "13", r#"{"c": 2.5, "b": 13, "a": "t"}"#];
    let expected: Vec<&str> = once.iter().chain(once.iter()).copied().collect();
    assert_eq!(run(&src), expected);
    assert_eq!(run_rc_exact(&src), expected);
    let prog = |k: u32| format!("{ANON_ESCAPING_CLOSURES_DECLS}var t = 0\nrange(0, {k}).for(i =>\n  t = t + run(w)[\"b\"] + mkVal(w)()[0][\"b\"] + mkArr(w3)[0]()[0][\"b\"] + mkP(w3)(n)[1][\"b\"] + mkObj(w)[\"f\"]()[0][\"b\"] + mkIf(w3, false)()[1][\"b\"]\n)\nprint(t + 1000000)\n");
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "anon_escape_a"),
        live_allocs_with_leak_runtime(&prog(300), "anon_escape_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with the iteration count ({a} -> {b})");
}

#[test]
fn test_local_recursive_closure_over_sum_and_other_returns_736() {
    let prog = |k: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ range, for }} from "std/iter"
type Nil = {{ "k": "nil" }}
type Cons = {{ "k": "cons", "v": String, "rest": L }}
type L = Nil | Cons
type P = {{ "a": Int32, "s": String }}
val count = (l: L): Int32 =>
  val lenL = (q: L): Int32 =>
    return match q
      is Cons => 1 + lenL(q["rest"])
      is Nil => 0
  return lenL(l)
val run = (l: L, pre: String): String =>
  var calls = 0
  val cat = (q: L): String =>
    calls = calls + 1
    return match q
      is Cons => "${{pre}}${{q["v"]}},${{cat(q["rest"])}}"
      is Nil => "."
  val r = cat(l)
  return "${{r}}#${{calls}}"
val opt = (n: Int32): Int32 | Null =>
  val g = (k: Int32): Int32 | Null =>
    return if k == 0 then null
    else
      val x = g(k - 1)
      if x is Null then k else x + k
  return g(n)
val rec = (n: Int32): P =>
  val h = (k: Int32): P =>
    return if k == 0 then {{ "a": 0, "s": "" }}
    else
      val p = h(k - 1)
      {{ "a": p["a"] + k, "s": "${{p["s"]}}${{k}}" }}
  return h(n)
range(0, {k}).for(i =>
  val l: L = {{ "k": "cons", "v": "a${{i}}", "rest": {{ "k": "cons", "v": "b", "rest": {{ "k": "nil" }} }} }}
  print(toString(count(l)))
  print(run(l, "p"))
  print(toString(opt(i + 1)))
  return print(rec(i + 1)["s"])
)
"#
        )
    };
    let expected = ["2", "pa0,pb,.#3", "1", "1", "2", "pa1,pb,.#3", "3", "12"];
    assert_looped_program_sound(&prog, &expected, "local_rec_closure_736");
}

#[test]
fn test_closure_capturing_a_narrowed_union_binding_737() {
    // Top level: `r` is the `Tree | Error` global narrowed by `is Tree`, captured by the callbacks.
    let src = format!(
        r#"{NARROWED_TREE_DECLS}val r = Tree.fromJson({{ "v": 1, "kids": [{{ "v": 2, "kids": [] }}, {{ "v": 3, "kids": [{{ "v": 4, "kids": [] }}] }}] }})
if r is Tree then
  for(r["kids"], k => print("${{k["v"]}} ${{lenP(r["kids"])}} ${{length(k["kids"])}}"))
  r["kids"].for(k => print(sumT(r["kids"])))
  push(r["kids"], leaf(5))
  print(sumT(r["kids"]))
"#
    );
    let expected = vec!["2 2 0", "3 2 1", "9", "9", "14"];
    assert_eq!(run(&src), expected);
    assert_eq!(run_rc_exact(&src), expected);
    if let Some(out) = run_asan_case_full(&src, None, true, true, false) {
        assert_eq!(out, expected);
    }

    // Function-local narrowings (`is Tree`, a `match` else arm, a `T | Null` check), in a loop.
    let prog = |k: u32| {
        format!(
            r#"{NARROWED_TREE_DECLS}val f = (i: Int32): Int32 =>
  val r = Tree.fromJson({{ "v": i, "kids": [{{ "v": 2, "kids": [] }}, {{ "v": 3, "kids": [] }}] }})
  var s = 0
  if r is Tree then r["kids"].for(k => s = s + k["v"] + length(r["kids"]) + r["v"])
  return s
val g = (x: P | Error): String[] => match x
  is Error => []
  else => [1, 2].map(n => "${{x["s"]}}${{n}}")
val h = (x: P | Null): String[] => if x is P then [1, 2].map(n => "${{x["s"]}}${{n}}") else []
range(0, {k}).for(i =>
  print(f(i))
  print(g({{ "s": "q${{i}}", "n": 1 }}))
  return print(h({{ "s": "z", "n": i }}))
)
"#
        )
    };
    let expected = ["9", "[\"q01\", \"q02\"]", "[\"z1\", \"z2\"]", "11", "[\"q11\", \"q12\"]", "[\"z1\", \"z2\"]"];
    assert_looped_program_sound(&prog, &expected, "narrowed_capture_737");
}

/// #809: a `match` on a captured-cell `var` of a recursive sum whose variant has an `L | Null` child
/// narrows the cell's node to the variant record. The conversion materialises the node into a fresh map
/// (a fresh reference, like the other sum-to-record narrowings); the ownership pass modelled it as an
/// unknown conversion and refused to compile. Run in a loop so a leak or a double release shows.
#[test]
fn test_match_on_a_captured_cell_sum_var_with_a_nullable_child_compiles_and_balances() {
    let program = |n: u32| {
        format!(
            r##"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ for, range }} from "std/iter"
type Leaf = {{ "k": "leaf" }}
type Node = {{ "k": "node", "v": Int32, "next": L | Null }}
type L = Leaf | Node
val mk = (i: Int32, a: L): Node => {{ "k": "node", "v": i, "next": a }}
val build = (n: Int32): Int32 =>
  var acc: L = {{ "k": "leaf" }}
  range(0, n).for(i => acc = mk(i, acc))
  return match acc
    is Node => acc["v"]
    else => 0
var total: Int32 = 0
range(0, {n}).for(r => total = total + build(5))
print(toString(total))
"##
        )
    };
    assert_eq!(run(&program(1)), vec!["4"]);
    assert_eq!(run_rc_exact(&program(1)), vec!["4"]);
    if std::env::var_os("LIN_SANITIZE").is_some() {
        return;
    }
    let small = live_allocs_with_leak_runtime(&program(500), "capmatch_a");
    let big = live_allocs_with_leak_runtime(&program(2000), "capmatch_b");
    let (Some(a), Some(b)) = (small, big) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with the iteration count ({a} -> {b})");
}

/// #809 review: the sum-node to PACKABLE sealed record narrowing (a match arm over a captured-cell `var`
/// whose variant is a packable record) is a fresh projection too; a mismatch with the ownership model
/// would show as a leak or a double release.
#[test]
fn test_match_on_a_captured_cell_sum_var_with_a_packable_variant_balances() {
    let program = |n: u32| {
        format!(
            r##"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ for, range }} from "std/iter"
type Nil = {{ "k": "nil" }}
type Cons = {{ "k": "cons", "v": Int32, "name": String, "rest": L }}
type L = Nil | Cons
val build = (n: Int32): Int32 =>
  var acc: L = {{ "k": "nil" }}
  range(0, n).for(i => acc = {{ "k": "cons", "v": i, "name": "n${{i}}", "rest": acc }})
  return match acc
    is Cons => if acc["name"] == "n4" then acc["v"] else 0
    else => 0
var total: Int32 = 0
range(0, {n}).for(r => total = total + build(5))
print(toString(total))
"##
        )
    };
    assert_eq!(run(&program(1)), vec!["4"]);
    assert_eq!(run_rc_exact(&program(1)), vec!["4"]);
    if std::env::var_os("LIN_SANITIZE").is_some() {
        return;
    }
    let small = live_allocs_with_leak_runtime(&program(500), "capmatchp_a");
    let big = live_allocs_with_leak_runtime(&program(2000), "capmatchp_b");
    let (Some(a), Some(b)) = (small, big) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with the iteration count ({a} -> {b})");
}

/// #809 review: the narrowed record a match arm binds keeps its recursive child as a packed node; every use
/// of the whole record (print, `==`, a field read of the child, a nested walk) sees the full chain.
#[test]
fn test_match_arm_record_over_a_captured_cell_sum_var_reads_its_child() {
    let out = run(r##"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
type Leaf = { "k": "leaf" }
type Node = { "k": "node", "v": Int32, "next": L | Null }
type L = Leaf | Node
val mk = (i: Int32, a: L): Node => { "k": "node", "v": i, "next": a }
val build = (n: Int32): String =>
  var acc: L = { "k": "leaf" }
  range(0, n).for(i => acc = mk(i, acc))
  return match acc
    is Node => toString(acc)
    else => "leaf"
val second = (n: Int32): Int32 =>
  var acc: L = { "k": "leaf" }
  range(0, n).for(i => acc = mk(i, acc))
  return match acc
    is Node =>
      val nx = acc["next"]
      match nx
        is Node => nx["v"]
        else => -1
    else => -2
print(build(3))
print(toString(second(3)))
print(toString(second(1)))
"##);
    assert_eq!(
        out,
        vec![
            r##"{"k": "node", "v": 2, "next": {"k": "node", "v": 1, "next": {"k": "node", "v": 0, "next": {"k": "leaf"}}}}"##,
            "1",
            "-1",
        ]
    );
}

#[test]
fn test_stray_bracket_in_lambda_params_is_parse_error() {
    let err = run_expect_err("import { map } from \"std/iter\"\nval f = [1, 2].map((_, x]) => x)\n");
    assert!(
        err.contains("unexpected ']' in parameter list; expected ',' or ')'"),
        "expected parameter-list diagnostic, got: {}",
        err
    );
    assert!(!err.contains("expected a function with 2 parameters"), "arity error leaked: {}", err);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_closures_1() {
    run_cases(&[
        ("test_functions_and_partial_application", r####"import { print } from "std/io"
import { toString } from "std/string"

val add = (a: Int32, b: Int32): Int32 => a + b
val addTen = add(10,)
print(toString(addTen(5)))
print(toString(add(3, 4)))
"####, &["15", "7"]),
        // Regression: an Array (or any heap value) passed as an argument to an INDIRECT call
        // through a closure value must be boxed to AnyVal to match the closure's `AnyVal` parameter,
        // exactly as the named/imported call paths do. Previously the indirect-call lowering passed
        // the raw `LinArray*` instead of a boxed `TaggedVal*`, so the callee read its tag/payload
        // from garbage and mutations through it were silently lost (the array stayed empty).
        ("test_array_passed_to_closure_value_mutates", r####"import { print } from "std/io"
import { push, length } from "std/array"
import { toString } from "std/string"

val acc: Int32[] = []
val f = (a: Int32[]) => push(a, 1)
f(acc)
f(acc)
print(toString(length(acc)))
"####, &["2"]),
        // Regression: a bare (named) combinator callback whose numeric param is WIDER than the source
        // array's element type. The bare-fn eta-expansion routes this through the inline loop; without a
        // width coercion at the element bind (and at the flat-result push) it emitted invalid LLVM
        // (`shl i32 %x, i64 1` / i32-into-i64 flat-push). Covers map (Int32→Int64, Int32→Float64) and a
        // widening filter predicate. The same-width and lambda forms already worked.
        ("test_combinator_bare_fn_widening_callback", r####"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter } from "std/iter"

val widenMul = (x: Int64) => x * 2
print(toString([1, 2, 3].map(widenMul)))

val toFloat = (x: Int32) => x * 1.5
print(toString([1, 2, 3].map(toFloat)))

val widenPred = (x: Int64) => x > 1
print(toString([1, 2, 3].filter(widenPred)))
"####, &["[2, 4, 6]", "[1.5, 3.0, 4.5]", "[2, 3]"]),
        ("test_multi_param_lambda", r####"import { print } from "std/io"
import { toString } from "std/string"
import { reduce } from "std/iter"

val total = [1, 2, 3].reduce(0, (sum, x) => sum + x)
print(toString(total))
"####, &["6"]),
        ("test_partial_application_chain", r####"import { print } from "std/io"
import { toString } from "std/string"

val add3 = (a: Int32, b: Int32, c: Int32): Int32 => a + b + c
val step1 = add3(1,)
val step2 = step1(2,)
val result = step2(3)
print(toString(result))
"####, &["6"]),
        // Regression: partial application of a generic function crashed codegen (panicked in
        // intrinsics.rs or emitted an invalid ZExt). The monomorphizer was overwriting the Call's
        // result_type with the callee's concrete return type instead of preserving the
        // partial-application closure type.
        ("test_partial_application_of_local_generic_function", r####"import { print } from "std/io"

val second = <T>(a: T, b: T): T => b
val g = second(1u32,)
print("${g(7u32)}")
"####, &["7"]),
        // Regression (PERFORMANCE.md § Closure captures owning captures): a `map` callback that RETURNS a closure capturing
        // the callback parameter. The returned thunks ESCAPE into the result array; each must own
        // its captured value (the element box), not borrow a per-iteration box that is freed and
        // reused. Before the owning-capture fix, calling a thunk returned garbage (`[[object]…]`)
        // because the captured value pointed at freed-then-reused memory.
        ("test_map_returns_capturing_closures", r####"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"

val thunks = map([5, 6, 7], i => () => i)
print(toString(thunks[0]()))
print(toString(thunks[1]()))
print(toString(thunks[2]()))
"####, &["5", "6", "7"]),
        // A capturing closure over a String that ESCAPES its creating scope: `makeGreeter` returns a
        // thunk capturing the `name` parameter, and the returned thunk outlives `makeGreeter`'s
        // frame. The env must OWN the captured string (retain on capture / release on free) so it
        // stays alive after the call returns.
        ("test_closure_captures_string_escapes", r####"import { print } from "std/io"

val makeGreeter = (name: String) => () => "hi ${name}"
val g0 = makeGreeter("alice")
val g1 = makeGreeter("bob")
print(g0())
print(g1())
print(g0())
"####, &["hi alice", "hi bob", "hi alice"]),
        ("test_multi_statement_lambda_in_parens", r####"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"

val data = [1, 2, 3]
data.for(x =>
  val doubled = x * 2
  print(toString(doubled))
)
"####, &["2", "4", "6"]),
        // A `match` expression inside a parenthesised lambda body must parse: ADR-001 suppresses the
        // Indent/Dedent that the top-level arm-block relies on, so the parser falls back to the offside
        // rule (arms line up at one column). Single-expression arm bodies. Regression for the
        // "unexpected token Arrow" bug.
        ("test_match_in_inline_lambda", r####"import { print } from "std/io"
import { range, for } from "std/iter"

range(0, 3).for(i =>
  val label = match i
    is 0 => "zero"
    is 1 => "one"
    else => "many"
  print(label)
)
"####, &["zero", "one", "many"]),
        // A multi-statement arm body inside a parenthesised match keeps ALL its statements (offside
        // floor = the arm column), while the NEXT arm (aligned at the same column) terminates the body.
        ("test_multi_statement_match_arm_in_inline_lambda", r####"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

range(0, 3).for(i =>
  val r = match i
    is 0 =>
      val a = 1
      val b = 2
      a + b
    is 1 =>
      val x = 10
      x + 5
    else => 99
  print(toString(r))
)
"####, &["3", "15", "99"]),
        // A parenthesised `match (x is T)` scrutinee inside an inline lambda still parses its inner `is`
        // type-test: the delimited group resets the scrutinee's is/has suppression. Guards against the
        // fix over-suppressing `is`/`has`.
        ("test_match_paren_is_scrutinee_in_inline_lambda", r####"import { print } from "std/io"
import { range, for } from "std/iter"

range(0, 2).for(i =>
  val tagged = match (i is Int32)
    is true => "is-int"
    else => "no"
  print(tagged)
)
"####, &["is-int", "is-int"]),
        // A dot-chain split across newlines inside a parenthesised lambda body must parse as ONE
        // expression (ADR-001). The offside guard only runs BETWEEN statements, never within a single
        // `parse_expr()`, so continuation lines of one expression are never split.
        ("test_dot_chain_across_newlines_in_inline_lambda", r####"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, filter } from "std/iter"

val run = (): Null =>
  range(0, 5)
    .map(x => x * 2)
    .filter(x => x > 2)
    .for(x =>
      print(toString(x))
    )
run()
"####, &["4", "6", "8"]),
        // The dual of the soundness reject: with a same-typed default supplied, `at(arr, i, 0)` over
        // an `Int32[]` collapses `Int32 | Int32` to bare `Int32`, so `val x: Int32 = …` MUST pass and
        // run. In-bounds reads the element; out-of-bounds yields the default.
        ("test_at_with_matching_default_is_bare_t", r####"import { at } from "std/array"
import { print } from "std/io"
import { toString } from "std/string"

val ints: Int32[] = [1, 2, 3]
val present: Int32 = ints.at(1, 0)
val fallback: Int32 = ints.at(9, 0)
print(toString(present))
print(toString(fallback))
"####, &["2", "0"]),
        // Bitwise/shift ops between a UInt8[] element and a bare literal stay byte-width.
        ("test_smallint_array_elem_with_bare_literal_bitwise", r####"import { print } from "std/io"
import { toString } from "std/string"

val buf: UInt8[] = [255, 4, 8]
print(toString(buf[0] & 0x0F))
print(toString(buf[1] << 1))
print(toString(buf[2] >> 1))
"####, &["15", "8", "4"]),
        // A sealed scalar record CAPTURED by a closure: the env owns it (retained on capture) and
        // releases it via the sealed self-sized release on closure teardown — NOT lin_object_release
        // (which would mis-walk the packed struct). ASan-gated in the asan CI job; here we check the
        // functional result.
        ("test_sealed_captured_by_closure", r####"
import { print } from "std/io"
type Point = { "x": Int32, "y": Int32 }
val makeGetter = (): Int32 =>
  val p: Point = { "x": 3, "y": 4 }
  val getX = (): Int32 => p["x"] + p["y"]
  return getX()
print("${makeGetter()}")
"####, &["7"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_closures_2() {
    run_cases(&[
        ("test_dot_partial_application", r####"import { print } from "std/io"
import { toString } from "std/string"

val add = (a: Int32, b: Int32): Int32 => a + b
val addFive = 5.add
print(toString(addFive(3)))
"####, &["8"]),
        // Regression: partial application of a generic stdlib function (`push`) bound to a val
        // and passed to a combinator crashed with "ZExt only operates on integer".
        ("test_partial_application_of_generic_stdlib_function_bound_to_val", r####"import { push, length } from "std/array"
import { for } from "std/iter"
import { print } from "std/io"

val src: UInt32[] = [1u32, 2u32, 3u32]
val acc: UInt32[] = []
val f = push(acc,)
src.for(f)
print("${acc.length()}")
"####, &["3"]),
        ("test_bare_expr_side_effects_in_inline_lambda", r####"import { print } from "std/io"
import { for } from "std/iter"

val data = [1, 2, 3]
data.for(x =>
  print("a")
  print("b")
)
"####, &["a", "b", "a", "b", "a", "b"]),
        ("test_bare_expr_side_effects_top_level_func", r####"import { print } from "std/io"
import { toString } from "std/string"

val myFunc = () =>
  print("first")
  print("second")
  return 42

val result = myFunc()
print(toString(result))
"####, &["first", "second", "42"]),
        ("test_typed_closure_string_returning_capturing_closure", r####"import { print } from "std/io"
val makeGreeter = (name: String) => () => "hi ${name}"
val g0 = makeGreeter("alice")
val g1 = makeGreeter("bob")
print(g0())
print(g1())
"####, &["hi alice", "hi bob"]),
        // Regression: a bare integer literal larger than the default Int32 range, with no wider
        // context, used to SILENTLY TRUNCATE to its low 32 bits (1705314600000 -> 212583488).
        // It must now default to the smallest type that PRESERVES the value (Int64 here), so the
        // full value survives — no truncation, and no annotation required.
        ("test_bare_literal_overflowing_int32_preserved", r####"import { print } from "std/io"
import { toString } from "std/string"
val c = 1705314600000
print(toString(c))
val big = 3000000000   // > Int32 max, fits Int64
print(toString(big))
"####, &["1705314600000", "3000000000"]),
        // PERFORMANCE.md § Combinator inlining and fusion: a `map` callback that RETURNS a closure (curried `i => () => i`) is a FULL
        // application of the 1-arg callback, not under-application — the indirect-call path must CALL it
        // (returning the thunk), not bundle it into a partial-application closure. Before the arg-count
        // vs arity disambiguation it returned garbage (a pointer reinterpreted as the value).
        ("test_map_callback_returns_curried_closure_full_apply", r####"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
val thunks = map([5, 6, 7], i => () => i)
print(toString(thunks[0]()))
print(toString(thunks[1]()))
print(toString(thunks[2]()))
"####, &["5", "6", "7"]),
        // `filter` with a stored capturing predicate lambda.
        ("test_cl4_lss_stored_capturing_lambda_filter", r####"import { print } from "std/io"
import { filter } from "std/iter"

val keepAbove = (nums: Int32[], threshold: Int32): Int32[] =>
  val isAbove = (x: Int32) => x > threshold
  return nums.filter(isAbove)

print(keepAbove([1, 5, 3, 8, 2, 7], 4))
"####, &["[5, 8, 7]"]),
        // A bare `Null` left is allowed; the result is just the right operand's type/value.
        ("test_coalesce_bare_null_left", r####"import { print } from "std/io"
val d = null ?? "fallback"
print(d)
"####, &["fallback"]),
        // D3a regression: 4-cell matrix — all combinations of (direct/closure-captured param) ×
        // (inferred-literal arg / annotated-sealed arg) must produce the correct value.
        // The bug was: spec's inner closure `get` and the original's inner closure `get` shared the same
        // LLVM symbol, causing the original's closure to run the spec's sealed-offset body → garbage.
        ("test_d3a_closure_captured_param_inferred_literal_matrix", r####"import { print } from "std/io"
type Sealed = { "n": Int32, "extra": String }
val direct = (r: { "n": Int32 }): Int32 => r["n"]
val direct2 = (r: { "n": Int32 }): Int32 => r["n"]
val viaClosure = (r: { "n": Int32 }): Int32 =>
  val get = () => r["n"]
  return get()
val main = () =>
  val jLit = { "n": 7, "extra": "e" }
  val sLit: Sealed = { "n": 7, "extra": "e" }
  print("case1=${direct(jLit)}")
  print("case2=${direct2(sLit)}")
  print("case3=${viaClosure(sLit)}")
  print("case4=${viaClosure(jLit)}")
main()
"####, &["case1=7", "case2=7", "case3=7", "case4=7"]),
        // Partial application of an overloaded function selects on the supplied prefix.
        ("test_overload_partial_application", r####"import { print } from "std/io"
import { toString } from "std/string"
val h = (a: Int32, b: Int32): Int32 => a + b
val h = (a: String, b: String): String => "${a}${b}"
val add5 = h(5,)
print(toString(add5(3)))
"####, &["8"]),
        // A tuple literal with an unannotated lambda element pushed onto a tuple-array accumulator, and
        // an `Int32`-inferred literal flowing into an `Int64[]` union arm, both read back correctly.
        ("test_tuple_lambda_element_and_wide_union_array_arm", r####"import { print } from "std/io"
import { push } from "std/array"
import { for } from "std/iter"
type I64s = Int64[]
val handlers: [String, (Int32) => Int32][] = []
handlers.push(["click", (e) => e + 1])
print(handlers[0][1](41))
val show = (b: Int64[]) => b.for(x => print(x * 1000000000))
val k = <T>(a: T, b: [Int64, Int64] | Int64[]): Null =>
  if b is I64s then show(b) else print("tuple")
k(1, [1, 5])
"####, &["42", "1000000000", "5000000000"]),
        // ---------------------------------------------------------------------------
        // Destructuring lambda parameters (ADR-002) — bare + parenthesized, array + object.
        // ---------------------------------------------------------------------------
        // Bare array-destructuring lambda in argument position: `[a, b] => …` binds `a`,`b`.
        ("test_destructure_lambda_bare_array", r####"import { print } from "std/io"
import { for } from "std/iter"

val pairs: Int32[][] = [[1, 2], [3, 4]]
pairs.for([a, b] => print(a + b))
"####, &["3", "7"]),
        // Object-destructuring lambda, both bare and parenthesized.
        ("test_destructure_lambda_object_both_forms", r####"import { print } from "std/io"
import { for } from "std/iter"

type P = { "name": String, "age": Int32 }
val items: P[] = [{ "name": "ann", "age": 30 }, { "name": "bob", "age": 40 }]
items.for(({ name, age }) => print(name))
items.for({ name, age } => print(age))
"####, &["ann", "bob", "30", "40"]),
        // Map-entries-style motivating case: a `[K, V][]` iterated by a destructuring lambda,
        // both bare and parenthesized — binds `routeId`,`stopP`.
        ("test_destructure_lambda_entries_motivating", r####"import { print } from "std/io"
import { for } from "std/iter"

val entries: Int32[][] = [[10, 100], [20, 200]]
entries.for([routeId, stopP] => print(routeId + stopP))
entries.for(([routeId, stopP]) => print(routeId * stopP))
"####, &["110", "220", "1000", "4000"]),
        // Path-8-B devirtualization: a BARE statically-known fn passed to map/filter/for is called
        // directly per element (no heap closure + boxed indirect dispatch). Covers a LOCAL fn val
        // (Direct target) and an IMPORTED fn (Named target), plus a heap (String) element through map.
        ("test_bare_fn_combinator_callbacks", r####"import { print } from "std/io"
import { toString, toUpper } from "std/string"
import { map, filter, for, reduce } from "std/iter"

val square = (x: Int64): Int64 => x * x
val isEven = (x: Int64): Boolean => x % 2 == 0

val sq = [1, 2, 3, 4].map(square)
sq.for(x => print(toString(x)))

val ev = [1, 2, 3, 4, 5, 6].filter(isEven)
ev.for(x => print(toString(x)))

// imported bare fn (Named target) over heap String elements
val up = ["ab", "cd"].map(toUpper)
up.for(s => print(s))
"####, &["1", "4", "9", "16", "2", "4", "6", "AB", "CD"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_closures_3() {
    run_cases(&[
        // Regression: partial application of a generic stdlib function directly in argument
        // position (`src.for(push(acc,))`) also crashed with the same monomorphizer bug.
        ("test_partial_application_of_generic_stdlib_function_inline", r####"import { push, length } from "std/array"
import { for } from "std/iter"
import { print } from "std/io"

val src: UInt32[] = [1u32, 2u32, 3u32]
val acc: UInt32[] = []
src.for(push(acc,))
print("${acc.length()}")
"####, &["3"]),
        ("test_lifted_lambda_in_generic_body_has_no_unresolved_type_variable", r####"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
val applyN = (f: (Int64) => Int64, n: Int64, x: Int64): Int64 => if n <= 0 then x else applyN(f, n - 1, f(x))
val g = <T>(x: T): Int64 =>
  return applyN((v: Int64): Int64 =>
    val e: T[] = []
    return v + e.length(), 3, 1)
print(toString(g(5)))
print(toString(g("s")))
"####, &["1", "1"]),
        ("test_nongeneric_hof_partial_application_is_untouched", r####"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
val dec = (v: Int64): Int64 => v - 1
val ap = (f: (Int64) => Int64, x: Int64): Int64 => f(x)
val p = ap(dec,)
print(toString(p(3)))
print(toString(ap(dec, 10)))
range(0, 1).for(i => print(toString(i)))
"####, &["2", "9", "0"]),
        ("test_forward_reference_in_closure", r####"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
import { for } from "std/iter"

val process = (items: Int32[]): Int32[] =>
  return items.map(x => transform(x))

val transform = (x: Int32): Int32 => x * 10

val result = process([1, 2, 3])
result.for(x => print(toString(x)))
"####, &["10", "20", "30"]),
        // A small-int value combined with a bare integer literal must keep the small-int width:
        // the literal adopts the operand's type (spec §21) so no spurious widening crashes codegen
        // and the arithmetic result is correct.
        ("test_smallint_value_with_bare_literal_arith", r####"import { print } from "std/io"
import { toString } from "std/string"

val a: UInt8 = 250
print(toString(a + 5))
val header: UInt8 = 0x67
print(toString(header & 0x1F))
"####, &["255", "7"]),
        // Bug B: a `.for` loop capturing an outer array while calling a function that runs its OWN `.for`
        // used to lose pushes to the captured array. All pushes must now be retained.
        ("test_captured_array_nested_for_regression", r####"import { print } from "std/io"
import { for, range } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"
val fill = (dst: String[]): Null =>
  range(0, 2).for(j => push(dst, "f"))
val rows: String[] = []
range(0, 4).for(i =>
  val tmp: String[] = []
  fill(tmp)
  push(rows, "row-${length(tmp)}")
)
print(toString(length(rows)))
print(rows[3])
"####, &["4", "row-2"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_closures_4() {
    run_cases(&[
        // A line-leading `[` after a statement inside an inline lambda body starts a NEW array-literal
        // statement, not a postfix index on the previous expression. Inside `()` the line break is
        // suppressed as a token (ADR-001), so the parser relies on each token's `newline_before` flag.
        // Without this, `f` below parsed as `push(acc, 4)[ ... ]` and the body's value was the index
        // result (Null) instead of the array. Mirrors the post-Dedent `[` suppression of ADR-001.
        ("test_line_leading_array_after_statement_in_inline_lambda", r####"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"

val f = (): AnyVal =>
  val acc = [1, 2, 3]
  push(acc, 4)
  return [
    length(acc),
    acc[0]
  ]

print(toString(f()))
"####, &["[4, 1]"]),
        // §25: a bare string-literal VALUE still infers to String, usable everywhere a String is.
        ("test_bare_string_literal_still_string", r####"import { print } from "std/io"
val x = "foo"
val y: String = x
val use = (s: String): String => s
print(use(x))
print(y)
"####, &["foo", "foo"]),
        // Parenthesized array-destructuring lambda: `([a, b]) => …` binds and runs.
        ("test_destructure_lambda_paren_array", r####"import { print } from "std/io"
import { for } from "std/iter"

val pairs: Int32[][] = [[1, 2], [3, 4]]
pairs.for(([a, b]) => print(a * b))
"####, &["2", "12"]),
        // Regression: a block-local function (processZip) that captures sibling functions (addLink,
        // addCalendar) defined textually LATER in the same block caused a misaligned-pointer crash at
        // lin_rc_retain. The type checker forward-declares all inner fns so they can reference each
        // other, but IR lowering was sequential: when processZip was lowered, addLink's closure value
        // was not yet in builder.slots. The capture loop fell back to alloc_temp (uninitialised), which
        // codegen's filter_map silently dropped — the env was allocated for 1 capture but the capdesc
        // said 3, so the function body read heap garbage through offsets 16 and 24, hitting
        // lin_rc_retain(0x41) → SIGBUS. Fix: lower_block_stmts topo-sorts inner fn stmts so that
        // dependencies are lowered before their capturers.
        ("test_inner_fn_capture_sibling_out_of_order", r####"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"

val outer = () =>
  val result: Int32[] = []

  val dispatch = (tag: String) =>
    if tag == "a" then addA()
    else if tag == "b" then addB()
    else addC()

  val addA = () =>
    result.push(1)

  val addB = () =>
    result.push(2)

  val addC = () =>
    result.push(3)

  dispatch("a")
  dispatch("b")
  dispatch("c")
  dispatch("a")
  return "${toString(result[0])},${toString(result[1])},${toString(result[2])},${toString(result[3])}"

print(outer())
"####, &["1,2,3,1"]),
        // Regression: a function returning a sum-eligible union used as a `.map()` callback
        // previously segfaulted. Root cause: the Push intrinsic's lin_push_dyn path treated
        // sum-type union elements as already-boxed TaggedVal* (via is_union_type check), but a
        // sum-type function returns a raw *SumNode — not a TaggedVal*. Passing the raw *SumNode
        // to lin_push_dyn caused garbage tag reads → SIGSEGV.
        // Fix: intrinsics.rs Push now boxes sum-type elements (materializes *SumNode → LinMap →
        // TaggedVal*) before lin_push_dyn, then releases the fresh box. The SumNode itself is
        // released by the IR's scope-exit Release (ContainerInsert::Nothing leaves it owned).
        ("test_sumunion_map_callback_return_segfault", r####"import { print } from "std/io"
import { map, for } from "std/iter"
type Rec = { "name": String, "score": Int32 }
type Success = { "type": "success", "value": Rec }
type Failure = { "type": "failure", "error": String }
type Parsed = Success | Failure
val mk = (s: String): Parsed =>
  return if s == "" then { "type": "failure", "error": "e" }
  else { "type": "success", "value": { "name": s, "score": 1 } }
["a", ""].map(mk).for(r => print(r["type"]))
"####, &["success", "failure"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_closures_5() {
    run_cases(&[
        ("test_anon_layout_spec_body_with_lambda_callback", r####"import { print } from "std/io"
import { toString } from "std/string"
val app = (f: (Int32) => Int32, x: Int32): Int32 => f(x)
val area = (p: { "w": Int32, "h": Int32 }): Int32 => app((v: Int32): Int32 => v * 2, p["w"] * p["h"])
val big = { "w": 3, "h": 4, "name": "x" }
print(toString(area(big)))
"####, &["24"]),
        // Capturing `.map` and `.reduce`: a captured `offset`/`base` is read inside the inlined body.
        ("test_capturing_map_and_reduce", r####"import { print } from "std/io"
import { toString } from "std/string"
import { map, reduce, for } from "std/iter"

val main = () =>
  val offset = 100
  val shifted = [1, 2, 3].map(x => x + offset)
  shifted.for(x => print(toString(x)))
  val base = 1000
  val total = [1, 2, 3].reduce(0, (acc, x) => acc + x + base)
  print(toString(total))
main()
"####, &["101", "102", "103", "3006"]),
        // ---------------------------------------------------------------------------
        // CL.4 LSS: stored capturing-lambda callbacks inlined at combinator call sites.
        // A lambda bound to a local `val` that captures an outer binding must be inlined by
        // `inlinable_local_fn` when passed to a combinator, not dispatched via the boxed-closure
        // indirect call. Regression gate: output must be correct (no UAF / double-free from RC).
        // `map` with a stored capturing lambda: val cb = (x) => x + offset; nums.map(cb).
        // The inlined body accesses `offset` directly via the enclosing function's slot, not via
        // an env pointer — equivalent to an inline lambda, zero per-element closure calls.
        ("test_cl4_lss_stored_capturing_lambda_map", r####"import { print } from "std/io"
import { map } from "std/iter"

val processWithOffset = (nums: Int32[], offset: Int32): Int32[] =>
  val addOffset = (x: Int32) => x + offset
  return nums.map(addOffset)

val result = processWithOffset([10, 20, 30], 5)
print(result)
"####, &["[15, 25, 35]"]),
        // ADR-012 amendment: an empty `[]` into a receiver-polymorphic generic `T[]` param next to a
        // scalar-annotated callback must bind `T` from the annotation (it used to stay unbound and crash
        // codegen / emit mismatched LLVM calls).
        ("test_empty_array_receiver_typed_from_scalar_callback_annotation", r####"import { print } from "std/io"
import { map, reduce, filter } from "std/iter"
import { length } from "std/array"
val a = map([], (x: Int64) => x * 2)
print(length(a))
val b = reduce([], 7, (acc: Int64, x: Int64) => acc + x)
print(b)
val c = filter([], (x: Int64) => x > 1)
print(length(c))
val d = [].map((x: Float64) => x * 1.5)
print(length(d))
"####, &["0", "7", "0", "0"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_closures_6() {
    run_cases(&[
        // ── Function-as-AnyVal rejection: integration tests (ADR-009) ────────────────────────────────────
        //
        // These tests verify that the stdlib signatures repaired by the function-into-`AnyVal` rejection (ADR-009) still compile and
        // run correctly after the signature tightening, and that the Function-vs-AnyVal guard fires at the
        // call site when a bare function is passed where only data is valid.
        // `iter` with proper function params compiles and runs (stdlib/iter.lin signature fix).
        ("test_iter_with_typed_closures_compiles_and_runs", r####"import { print } from "std/io"
import { toString } from "std/string"
import { iter, for } from "std/iter"
import { push } from "std/array"

val it = iter(() => 0, i => i < 5, i => i + 1, i => i * 2)
val result: Int32[] = []
it.for(x => push(result, x))
print(toString(result))
"####, &["[0, 2, 4, 6, 8]"]),
        // ADR-012 amendment: a `[]` typed at a sibling's width (`UInt8`) before the callback rebinds `T`
        // to `Int64` must end up with the callee's `Int64[]` representation (pushing a wide value back
        // in the caller reads it intact).
        ("test_empty_array_arg_width_follows_callback_rebinding", r####"import { print } from "std/io"
import { push } from "std/array"
val f = <T>(arr: T[], item: T, g: (T) => Boolean): T[] =>
  arr.push(item)
  arr.push(item)
  return arr
val u: UInt8 = 200
val r = f([], u, (x: Int64) => x > 1)
val big: Int64 = 5000000000
r.push(big)
print(r)
print(r[2])
"####, &["[200, 200, 5000000000]", "5000000000"]),
        // ── Implicit numeric widening at return / call / literal positions ──────────────────────────────
        // A sort comparator whose body is `UInt8` arithmetic flows into the callback's declared
        // `Int32` return. The lambda return used to skip the int-width coercion, so codegen boxed an
        // `i8` as `lin_box_int32(i8)` (invalid LLVM). Since ADR-019 `y - x` is computed in `Int32`
        // (contextual widening), so both sorts give the intended descending order.
        ("test_lambda_return_widens_unsigned_to_expected_int32", r####"import { print } from "std/io"
import { sort } from "std/array"
val toWide = (v: UInt8): Int32 => v
val pairs: [Int32, UInt8][] = [[1, 5], [2, 9], [3, 1]]
print(pairs.sort(([a, x], [b, y]) => y - x))
print(pairs.sort(([a, x], [b, y]) => toWide(y) - toWide(x)))
"####, &["[[2, 9], [1, 5], [3, 1]]", "[[2, 9], [1, 5], [3, 1]]"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_closures_7() {
    run_cases(&[
        // Multi-param lambdas mixing an ordinary param and a destructuring param, both orders.
        ("test_destructure_lambda_multi_param_mixed", r####"import { print } from "std/io"

val f = (x: Int32, [a, b]: Int32[]) => print(x + a + b)
f(1, [2, 3])
val g = ([a, b]: Int32[], y: Int32) => print(a + b + y)
g([10, 20], 5)
"####, &["6", "35"]),
        // #692 review: an un-annotated reduce callback whose body is not a variant record of the accumulator sum
        // (a generic call, an `AnyVal` read, another variant) is left alone.
        ("test_reduce_callback_with_generic_or_anyval_body_keeps_its_own_return_type", r####"import { print } from "std/io"
import { toString } from "std/string"
import { range, reduce } from "std/iter"
type Nil = { "k": "nil" }
type Cons = { "k": "cons", "v": Int64, "rest": L }
type L = Nil | Cons
val pick = <T>(x: T, i: Int32): T => x
val nil: L = { "k": "nil" }
val viaGeneric: L = range(0, 5).reduce(nil, (a, i) => pick(a, i))
val viaAnyVal: L = range(0, 5).reduce(nil, (a: L, i: Int32): L => if i > 100 then { "k": "nil" } else a)
val grown: L = range(0, 5).reduce(nil, (a, i) => { "k": "cons", "v": i, "rest": a })
print(toString(viaGeneric["k"]))
print(toString(viaAnyVal["k"]))
print(toString(grown["v"]))
"####, &["nil", "nil", "4"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_closures_8() {
    run_cases(&[
        // A flat nullable call result captured by a closure.
        ("test_flat_nullable_closure", r####"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null => if i % 3 == 0 then null else i * 100000

val f = (n: Int32): () => Int32 =>
  val x = pick(n)
  return () => if x is Int32 then x else -1
print(toString(f(4)()))
print(toString(f(3)()))
"####, &["400000", "-1"]),
        // ADR-010: callbacks keep their literal tails through a block, `??` and an array literal when
        // the expected return mentions a literal type; other tails infer as before.
        ("test_callback_literal_tail_shapes", r####"
import { print } from "std/io"
import { map } from "std/iter"
type Side = "l" | "r"
val a: Side[] = [1, 2].map(n =>
  val big = n > 1
  return if big then "r" else "l"
)
val b: Side[][] = [1].map(n => ["l", "r"])
val c: (Side | Null)[] = ["x"].map(s => null)
print(a)
print(b)
print(c)
"####, &["[\"l\", \"r\"]", "[[\"l\", \"r\"]]", "[null]"]),
    ]);
}

#[test]
fn test_mutually_recursive_local_functions_run() {
    assert_eq!(run(r##"import { print } from "std/io"
val f = (n: Int32): Boolean =>
  val even = (k: Int32): Boolean =>
    return if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean =>
    return if k == 0 then false else even(k - 1)
  return even(n)
print("${f(10)}")
"##), vec!["true"]);
}

#[test]
fn test_mutually_recursive_local_functions_with_captures_cycles_and_escape() {
    let out = run(r##"import { print } from "std/io"
import { range, for, map } from "std/iter"

val withCaptures = (n: Int32, label: String): String =>
  var calls = 0
  val bonus = n * 2
  val even = (k: Int32): Boolean =>
    calls = calls + 1
    return if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean =>
    calls = calls + bonus
    return if k == 0 then false else even(k - 1)
  val r = even(n)
  return "${label}:${r}:${calls}"

val threeWay = (n: Int32): Int32 =>
  val a = (k: Int32): Int32 => if k <= 0 then 0 else 1 + b(k - 1)
  val b = (k: Int32): Int32 => if k <= 0 then 0 else 2 + c(k - 1)
  val c = (k: Int32): Int32 => if k <= 0 then 0 else 3 + a(k - 1)
  return a(n)

val escaping = (n: Int32): (Int32) => Boolean =>
  val tag = n + 1
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then tag < 0 else even(k - 1)
  return even

val inLambda = (n: Int32): Boolean[] =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  return range(0, n).map(i => even(i))

print(withCaptures(10, "s"))
print("${threeWay(10)}")
val e = escaping(3)
print("${e(10)} ${e(7)}")
print("${inLambda(5)}")
"##);
    assert_eq!(out, vec!["s:true:106", "19", "true false", "[true, false, true, false, true]"]);
}

const LOCAL_FN_CYCLE_SRC: &str = r##"import { print } from "std/io"
import { range, for, map } from "std/iter"

val withCaptures = (n: Int32, label: String): String =>
  var calls = 0
  val bonus = n * 2
  val even = (k: Int32): Boolean =>
    calls = calls + 1
    return if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean =>
    calls = calls + bonus
    return if k == 0 then false else even(k - 1)
  val r = even(n)
  return "${label}:${r}:${calls}"

val threeWay = (n: Int32): Int32 =>
  val a = (k: Int32): Int32 => if k <= 0 then 0 else 1 + b(k - 1)
  val b = (k: Int32): Int32 => if k <= 0 then 0 else 2 + c(k - 1)
  val c = (k: Int32): Int32 => if k <= 0 then 0 else 3 + a(k - 1)
  return a(n)

val escaping = (n: Int32): (Int32) => Boolean =>
  val tag = n + 1
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then tag < 0 else even(k - 1)
  return even

val inLambda = (n: Int32): Boolean[] =>
  val even = (k: Int32): Boolean => if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean => if k == 0 then false else even(k - 1)
  return range(0, n).map(i => even(i))

print(withCaptures(10, "s"))
print("${threeWay(10)}")
val e = escaping(3)
print("${e(10)} ${e(7)}")
print("${inLambda(5)}")
"##;

#[test]
fn test_mutually_recursive_local_functions_under_asan() {
    if let Some(out) = run_asan_case(LOCAL_FN_CYCLE_SRC, true, false) {
        assert_eq!(out, vec!["s:true:106", "19", "true false", "[true, false, true, false, true]"]);
    }
}

#[test]
fn test_non_escaping_local_function_cycle_does_not_leak_per_call() {
    assert_no_per_call_leak(
        |n| {
            r##"import { print } from "std/io"
import { range, for } from "std/iter"

val probe = (n: Int32): Int32 =>
  var calls = 0
  val bonus = n * 2
  val even = (k: Int32): Boolean =>
    calls = calls + 1
    return if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean =>
    calls = calls + bonus
    return if k == 0 then false else even(k - 1)
  val three_a = (k: Int32): Int32 => if k <= 0 then 0 else 1 + three_b(k - 1)
  val three_b = (k: Int32): Int32 => if k <= 0 then 0 else 2 + three_c(k - 1)
  val three_c = (k: Int32): Int32 => if k <= 0 then 0 else 3 + three_a(k - 1)
  val r = even(n)
  return calls + three_a(n) + (if r then 1 else 0)

var total = 0
range(0, %N%).for(i =>
  total = total + probe(i)
)
print("${total > 0}")
"##.replace("%N%", &n.to_string())
        },
        "local_fn_cycle",
    );
}

#[test]
fn test_non_escaping_local_function_cycle_is_leak_free_under_asan() {
    let src = r##"import { print } from "std/io"
import { range, for } from "std/iter"

val probe = (n: Int32): Int32 =>
  var calls = 0
  val bonus = n * 2
  val even = (k: Int32): Boolean =>
    calls = calls + 1
    return if k == 0 then true else odd(k - 1)
  val odd = (k: Int32): Boolean =>
    calls = calls + bonus
    return if k == 0 then false else even(k - 1)
  val three_a = (k: Int32): Int32 => if k <= 0 then 0 else 1 + three_b(k - 1)
  val three_b = (k: Int32): Int32 => if k <= 0 then 0 else 2 + three_c(k - 1)
  val three_c = (k: Int32): Int32 => if k <= 0 then 0 else 3 + three_a(k - 1)
  val r = even(n)
  return calls + three_a(n) + (if r then 1 else 0)

var total = 0
range(0, 50).for(i =>
  total = total + probe(i)
)
print("${total > 0}")
"##;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, vec!["true"]);
    }
}

#[test]
fn test_reduce_by_name_with_anonymous_record_param_runs() {
    let out = run(r##"import { print } from "std/io"
import { reduce } from "std/iter"
val g = (a: { "s": Int32 }, x: Int32) => if x > 1 then { "s": a["s"] + x } else a
val h = (a: { "s": Int32 }, x: Int32) => { "s": a["s"] + x }
val k = (a: { "s": Int32 }, x: Int32): { "s": Int32 } => if x > 1 then { "s": a["s"] + x } else a
print("${[3, 1, 2, 5].reduce({ "s": 0 }, g)}")
print("${[3, 1, 2, 5].reduce({ "s": 0 }, h)}")
print("${[3, 1, 2, 5].reduce({ "s": 0 }, k)}")
"##);
    assert_eq!(out, vec![r#"{"s": 10}"#, r#"{"s": 11}"#, r#"{"s": 10}"#]);
}

const ANON_PARAM_CALLBACK_SRC: &str = r##"import { print } from "std/io"
import { map, filter, reduce } from "std/iter"
import { length } from "std/array"
val nm = (p: { "n": String }) => p["n"]
val big = (p: { "a": Int32 }) => p["a"] > 1
val bump = (p: { "a": Int32 }) => { "a": p["a"] + 1 }
val addA = (acc: { "t": Int32 }, p: { "a": Int32 }) => { "t": acc["t"] + p["a"] }
val keep = (acc: { "t": Int32 }, p: { "a": Int32 }) => if p["a"] > 1 then { "t": acc["t"] + p["a"] } else acc
val mk = (a: Int32) => { "n": "p${a}", "a": a, "z": true }
val ps = [1, 2, 3].map(mk)
print("${ps.map(nm)}")
print("${ps.filter(big).length()}")
print("${ps.map(bump)}")
print("${ps.reduce({ "t": 0 }, addA)}")
print("${ps.reduce({ "t": 0 }, keep)}")
val app = (f: ({ "a": Int32 }) => Boolean, x: { "a": Int32 }) => f(x)
print("${app(big, ps[2])}")
val fs = [big, big]
print("${fs[0](ps[2])}")
"##;

#[test]
fn test_anonymous_record_param_functions_as_callbacks_over_sealed_records() {
    let out = run(ANON_PARAM_CALLBACK_SRC);
    assert_eq!(
        out,
        vec![
            r#"["p1", "p2", "p3"]"#,
            "2",
            r#"[{"a": 2}, {"a": 3}, {"a": 4}]"#,
            r#"{"t": 6}"#,
            r#"{"t": 5}"#,
            "true",
            "true"
        ]
    );
}

#[test]
fn test_anonymous_record_param_callbacks_are_leak_free_under_asan() {
    if let Some(out) = run_asan_case(ANON_PARAM_CALLBACK_SRC, true, true) {
        assert_eq!(out.len(), 7);
    }
}

const BY_NAME_MUTATION_SRC: &str = r##"import { print } from "std/io"
import { for, map, filter, reduce, find, some, every } from "std/iter"
import { sortBy, groupBy, scan, length, push } from "std/array"
import { async, await } from "std/async"
type S = { "s": Int32 }
type W = { "s": Int32, "w": Int32 }
type N = { "in": S, "k": Int32 }
val bn = (r: { "s": Int32 }): Null => r["s"] = r["s"] + 10
val bb = (r: { "s": Int32 }): Boolean =>
  r["s"] = r["s"] + 10
  return true
val bi = (r: { "s": Int32 }): Int32 =>
  r["s"] = r["s"] + 10
  return r["s"]
val bk = (r: { "s": Int32 }): String =>
  r["s"] = r["s"] + 10
  return "k${r["s"] % 2}"
val bacc = (a: Int32, r: { "s": Int32 }): Int32 =>
  r["s"] = r["s"] + 10
  return a + r["s"]
val bid = (r: { "s": Int32 }) => r
val bnest = (r: { "in": { "s": Int32 } }): Null => r["in"]["s"] = r["in"]["s"] + 10
var held: S[] = []
val bst = (r: { "s": Int32 }): Null => held.push(r)
val bcap = (r: { "s": Int32 }): (() => Int32) => () => r["s"]
val ap = (f: (S) => Null, x: S): Null => f(x)
val mk = (): S[] => [{ "s": 1 }, { "s": 2 }]

val a1 = mk()
a1.for(bn)
print("for ${a1}")
val a2 = mk()
print("map ${a2.map(bi)} ${a2}")
val a3 = mk()
print("filter ${a3.filter(bb).length()} ${a3}")
val a4 = mk()
print("find ${a4.find(bb)} ${a4}")
val a4b = mk()
print("some ${a4b.some(bb)} ${a4b}")
val a4c = mk()
print("every ${a4c.every(bb)} ${a4c}")
val a5 = mk()
print("reduce ${a5.reduce(0, bacc)} ${a5}")
val a6 = mk()
print("sortBy ${a6.sortBy(bi)} ${a6}")
val a7 = mk()
print("groupBy ${a7.groupBy(bk)} ${a7}")
val a8 = mk()
print("scan ${a8.scan(0, bacc)} ${a8}")
val w1: W[] = [{ "s": 1, "w": 5 }, { "s": 2, "w": 6 }]
w1.for(bn)
print("wide ${w1}")
val w2: W[] = [{ "s": 1, "w": 5 }, { "s": 2, "w": 6 }]
print("wide filter ${w2.filter(bb).length()} ${w2}")
val n1: N[] = [{ "in": { "s": 1 }, "k": 1 }, { "in": { "s": 2 }, "k": 2 }]
n1.for(bnest)
print("nested ${n1}")
val i1 = mk()
val i2 = bid(i1[0])
i2["s"] = 77
print("identity ${i1}")
val s1 = mk()
s1.for(bst)
held[0]["s"] = 55
print("store ${s1}")
val c1 = mk()
val cs = c1.map(bcap)
c1[0]["s"] = 50
print("capture ${cs[0]()}")
val h = bn
val l1 = mk()
h(l1[1])
print("alias ${l1}")
val u1 = mk()
ap(bn, u1[0])
print("hof ${u1}")
val y1 = await(async(() =>
  val z = mk()
  z.for(bn)
  return z
))
print("async ${y1}")
"##;

#[test]
fn test_by_name_callback_with_anonymous_record_param_writes_through_to_the_caller_record() {
    let out = run(BY_NAME_MUTATION_SRC);
    let expected: Vec<&str> = vec![
        r#"for [{"s": 11}, {"s": 12}]"#,
        r#"map [11, 12] [{"s": 11}, {"s": 12}]"#,
        r#"filter 2 [{"s": 11}, {"s": 12}]"#,
        r#"find {"s": 11} [{"s": 11}, {"s": 2}]"#,
        r#"some true [{"s": 11}, {"s": 2}]"#,
        r#"every true [{"s": 11}, {"s": 12}]"#,
        r#"reduce 23 [{"s": 11}, {"s": 12}]"#,
        r#"sortBy [{"s": 11}, {"s": 12}] [{"s": 11}, {"s": 12}]"#,
        r#"groupBy {"k1": [{"s": 11}], "k0": [{"s": 12}]} [{"s": 11}, {"s": 12}]"#,
        r#"scan [0, 11, 23] [{"s": 11}, {"s": 12}]"#,
        r#"wide [{"s": 11, "w": 5}, {"s": 12, "w": 6}]"#,
        r#"wide filter 2 [{"s": 11, "w": 5}, {"s": 12, "w": 6}]"#,
        r#"nested [{"in": {"s": 11}, "k": 1}, {"in": {"s": 12}, "k": 2}]"#,
        r#"identity [{"s": 77}, {"s": 2}]"#,
        r#"store [{"s": 55}, {"s": 2}]"#,
        r#"capture 50"#,
        r#"alias [{"s": 1}, {"s": 12}]"#,
        r#"hof [{"s": 11}, {"s": 2}]"#,
        r#"async [{"s": 11}, {"s": 12}]"#
    ];
    assert_eq!(out, expected);
}

#[test]
fn test_by_name_callbacks_with_anonymous_record_param_are_leak_free_under_asan() {
    if let Some(out) = run_asan_case(BY_NAME_MUTATION_SRC, true, true) {
        assert_eq!(out.len(), 19);
    }
}

#[test]
fn test_anon_record_param_value_forms_retval() {
    let out = run(r##"import { print } from "std/io"
import { push, sortBy } from "std/array"
import { map, for, filter, reduce } from "std/iter"
val idr = (r: { "s": Int32 }) => r
val o = { "f": idr }
print("${o["f"]({ "s": 3 })}")
"##);
    assert_eq!(out, vec![r#"{"s": 3}"#]);
}

#[test]
fn test_anon_record_param_value_forms_pushcap() {
    let out = run(r##"import { print } from "std/io"
import { push, sortBy } from "std/array"
import { map, for, filter, reduce } from "std/iter"
type S = { "s": Int32 }
val seen: S[] = []
val keep = (r: { "s": Int32 }): Null => seen.push(r)
val fs = [keep]
fs[0]({ "s": 1 })
print("${seen}")
"##);
    assert_eq!(out, vec![r#"[{"s": 1}]"#]);
}

#[test]
fn test_anon_record_param_value_forms_handler() {
    let out = run(r##"import { print } from "std/io"
import { push, sortBy } from "std/array"
import { map, for, filter, reduce } from "std/iter"
type Route = { "path": String, "run": ({ "path": String }) => { "path": String, "body": String } }
val show = (r: { "path": String }) => { "path": r["path"], "body": "hi ${r["path"]}" }
val routes: Route[] = [{ "path": "/a", "run": show }]
print(routes[0]["run"]({ "path": "/a" })["body"])
"##);
    assert_eq!(out, vec![r#"hi /a"#]);
}

#[test]
fn test_anon_record_param_value_forms_forA() {
    let out = run(r##"import { print } from "std/io"
import { push, sortBy } from "std/array"
import { map, for, filter, reduce } from "std/iter"
type S = { "s": Int32 }
val bump = (r: { "s": Int32 }): Null => r["s"] = r["s"] + 10
val qs: S[] = [{ "s": 1 }]
qs.for(bump)
print("${qs}")
"##);
    assert_eq!(out, vec![r#"[{"s": 11}]"#]);
}

#[test]
fn test_anon_record_param_value_forms_forL() {
    let out = run(r##"import { print } from "std/io"
import { map, for } from "std/iter"
type S = { "s": Int32 }
type B = { "s": Int32, "t": String }
val bump = (r: { "s": Int32 }): Null => r["s"] = r["s"] + 10
val bumpN = (r: S): Null => r["s"] = r["s"] + 10
val qs: S[] = [{ "s": 1 }]
qs.for(e => bump(e))
print("${qs}")
"##);
    assert_eq!(out, vec![r#"[{"s": 11}]"#]);
}

#[test]
fn test_anon_record_param_value_forms_forN() {
    let out = run(r##"import { print } from "std/io"
import { map, for } from "std/iter"
type S = { "s": Int32 }
type B = { "s": Int32, "t": String }
val bump = (r: { "s": Int32 }): Null => r["s"] = r["s"] + 10
val bumpN = (r: S): Null => r["s"] = r["s"] + 10
val qs: S[] = [{ "s": 1 }]
qs.for(bumpN)
print("${qs}")
"##);
    assert_eq!(out, vec![r#"[{"s": 11}]"#]);
}

#[test]
fn test_anon_record_param_value_forms_forW() {
    let err = run_expect_err(r##"import { print } from "std/io"
import { map, for } from "std/iter"
type S = { "s": Int32 }
type B = { "s": Int32, "t": String }
val bump = (r: { "s": Int32 }): Null => r["s"] = r["s"] + 10
val bumpN = (r: S): Null => r["s"] = r["s"] + 10
val qs: B[] = [{ "s": 1, "t": "x" }]
qs.for(bumpN)
print("${qs}")
"##);
    assert!(err.contains("would not reach"), "{err}");
}

#[test]
fn test_anon_record_param_value_forms_hof() {
    let out = run(r##"import { print } from "std/io"
import { map, for } from "std/iter"
type S = { "s": Int32 }
type B = { "s": Int32, "t": String }
val bump = (r: { "s": Int32 }): Null => r["s"] = r["s"] + 10
val bumpN = (r: S): Null => r["s"] = r["s"] + 10
val q: S = { "s": 1 }
val app = (f: (S) => Null, x: S): Null => f(x)
app(bump, q)
print("${q}")
"##);
    assert_eq!(out, vec![r#"{"s": 11}"#]);
}

#[test]
fn test_anon_record_param_value_forms_direct() {
    let out = run(r##"import { print } from "std/io"
import { map, for } from "std/iter"
type S = { "s": Int32 }
type B = { "s": Int32, "t": String }
val bump = (r: { "s": Int32 }): Null => r["s"] = r["s"] + 10
val bumpN = (r: S): Null => r["s"] = r["s"] + 10
val q: S = { "s": 1 }
bump(q)
print("${q}")
"##);
    assert_eq!(out, vec![r#"{"s": 11}"#]);
}

#[test]
fn test_anon_record_param_value_forms_directN() {
    let out = run(r##"import { print } from "std/io"
import { map, for } from "std/iter"
type S = { "s": Int32 }
type B = { "s": Int32, "t": String }
val bump = (r: { "s": Int32 }): Null => r["s"] = r["s"] + 10
val bumpN = (r: S): Null => r["s"] = r["s"] + 10
val q: S = { "s": 1 }
bumpN(q)
print("${q}")
"##);
    assert_eq!(out, vec![r#"{"s": 11}"#]);
}

#[test]
fn test_anon_record_param_value_forms_orig() {
    let out = run(r##"import { print } from "std/io"
import { sort, sortBy, groupBy, scan, push } from "std/array"
import { map, for, filter, reduce } from "std/iter"
import { async, await } from "std/async"
val g = (a: { "s": Int32 }, x: Int32) => if x > 1 then { "s": a["s"] + x } else a
print("${[3, 1, 2, 5].reduce({ "s": 0 }, g)}")
"##);
    assert_eq!(out, vec![r#"{"s": 10}"#]);
}

#[test]
fn test_anon_record_param_value_forms_wide() {
    let out = run(r##"import { print } from "std/io"
import { map, for } from "std/iter"
type S = { "s": Int32 }
type B = { "s": Int32, "t": String }
val bump = (r: { "s": Int32 }): Null => r["s"] = r["s"] + 10
val bumpN = (r: S): Null => r["s"] = r["s"] + 10
val q: B = { "s": 1, "t": "x" }
bump(q)
print("${q}")
"##);
    assert_eq!(out, vec![r#"{"s": 11, "t": "x"}"#]);
}

#[test]
fn test_anon_record_param_value_forms_wideN() {
    let err = run_expect_err(r##"import { print } from "std/io"
import { map, for } from "std/iter"
type S = { "s": Int32 }
type B = { "s": Int32, "t": String }
val bump = (r: { "s": Int32 }): Null => r["s"] = r["s"] + 10
val bumpN = (r: S): Null => r["s"] = r["s"] + 10
val q: B = { "s": 1, "t": "x" }
bumpN(q)
print("${q}")
"##);
    assert!(err.contains("would not reach"), "{err}");
}

#[test]
#[ignore = "the accumulator is copied after the first iteration, so the caller's record sees only the first write"]
fn test_anon_record_param_value_forms_mutreduce() {
    let out = run(r##"import { print } from "std/io"
import { sort, sortBy, groupBy, scan, push } from "std/array"
import { map, for, filter, reduce } from "std/iter"
import { async, await } from "std/async"
type S = { "s": Int32 }
val init: S = { "s": 0 }
val add = (a: { "s": Int32 }, x: Int32) =>
  a["s"] = a["s"] + x
  return a
val r = [1, 2, 3].reduce(init, add)
print("${r} ${init}")
"##);
    assert_eq!(out, vec![r#"{"s": 6} {"s": 6}"#]);
}

#[test]
#[ignore = "a function value with an anonymous record parameter receives a copy of a packed record; the write is lost"]
fn test_anon_record_param_value_forms_curry() {
    let out = run(r##"import { print } from "std/io"
import { push, sortBy } from "std/array"
import { map, for, filter, reduce } from "std/iter"
type S = { "s": Int32 }
val by = (n: Int32) => (r: { "s": Int32 }): Null => r["s"] = r["s"] + n
val qs: S[] = [{ "s": 1 }]
qs.for(by(10))
print("${qs}")
"##);
    assert_eq!(out, vec![r#"[{"s": 11}]"#]);
}

#[test]
#[ignore = "a function value with an anonymous record parameter receives a copy of a packed record; the write is lost"]
fn test_anon_record_param_value_forms_ifval() {
    let out = run(r##"import { print } from "std/io"
import { push, sortBy } from "std/array"
import { map, for, filter, reduce } from "std/iter"
type S = { "s": Int32 }
val a = (r: { "s": Int32 }): Null => r["s"] = r["s"] + 10
val b = (r: { "s": Int32 }): Null => r["s"] = r["s"] + 20
val c = true
val qs: S[] = [{ "s": 1 }]
qs.for(if c then a else b)
print("${qs}")
"##);
    assert_eq!(out, vec![r#"[{"s": 11}]"#]);
}

#[test]
#[ignore = "a function value with an anonymous record parameter receives a copy of a packed record; the write is lost"]
fn test_anon_record_param_value_forms_localval() {
    let out = run(r##"import { print } from "std/io"
import { push, sortBy } from "std/array"
import { map, for, filter, reduce } from "std/iter"
type S = { "s": Int32 }
val go = (): Null =>
  val qs: S[] = [{ "s": 1 }]
  val bump = (r: { "s": Int32 }): Null => r["s"] = r["s"] + 10
  qs.for(bump)
  print("${qs}")
go()
"##);
    assert_eq!(out, vec![r#"[{"s": 11}]"#]);
}

#[test]
#[ignore = "a function value with an anonymous record parameter receives a copy of a packed record; the write is lost"]
fn test_anon_record_param_value_forms_recLit() {
    let out = run(r##"import { print } from "std/io"
import { push, sortBy } from "std/array"
import { map, for, filter, reduce } from "std/iter"
type S = { "s": Int32 }
val o = { "f": (r: { "s": Int32 }): Null => r["s"] = r["s"] + 10 }
val q: S = { "s": 1 }
o["f"](q)
print("${q}")
"##);
    assert_eq!(out, vec![r#"{"s": 11}"#]);
}

#[test]
#[ignore = "a function value with an anonymous record parameter receives a copy of a packed record; the write is lost"]
fn test_anon_record_param_value_forms_recAnonArg() {
    let out = run(r##"import { print } from "std/io"
import { push, sortBy } from "std/array"
import { map, for, filter, reduce } from "std/iter"
val o = { "f": (r: { "s": Int32 }): Null => r["s"] = r["s"] + 10 }
val q = { "s": 1 }
o["f"](q)
print("${q}")
"##);
    assert_eq!(out, vec![r#"{"s": 11}"#]);
}


#[test]
fn test_module_var_keeps_its_initial_value_when_a_closure_in_a_narrowed_branch_uses_it() {
    let out = run(r#"import { print } from "std/io"
var x: Int32 | Null = 1
print("before ${x}")
if x != null then
  val f = (): Null => x = null
  print("inside")
print("after ${x}")
"#);
    assert_eq!(out, ["before 1", "inside", "after 1"]);
}

#[test]
fn test_module_var_closures_in_narrowed_branches_share_the_global() {
    let out = run(r#"import { print } from "std/io"
var x: Float64 | Null = 1.5
var s: String | Null = "q"
var c: Int32 = 0
if x != null then
  if s != null then
    val f1 = (): Null => x = 2.5
    val f2 = (): Null => s = "r"
    val f3 = (): Int32 => c = c + 10
    f1()
    f2()
    f3()
    print("in ${x} ${s} ${c}")
print("after ${x} ${s} ${c}")
var y: Int32 | Null = 1
val read = (): Int32 | Null => y
if y != null then
  val g = (): Int32 => y + 1
  print("${g()} ${read()}")
else print("else")
"#);
    assert_eq!(out, ["in 2.5 r 10", "after 2.5 r 10", "2 1"]);
}

#[test]
fn test_module_var_closure_in_narrowed_loop_body_sees_the_global() {
    let out = run(r#"import { print } from "std/io"
import { for, range } from "std/iter"
var x: Int32 | Null = 1
range(0, 3).for(i => if x != null then
  val f = (): Null => x = null
  print("${i} ${x}")
  f()
)
print("after ${x}")
"#);
    assert_eq!(out, ["0 1", "after null"]);
}

#[test]
fn test_lambda_declaring_a_val_in_a_branch_can_be_inlined_twice() {
    let src = r#"import { print } from "std/io"
import { for, range } from "std/iter"
val f = (n: Int32): Null =>
  val g = (x: Int32) =>
    if x > 1 then
      val k = x * 2
      print(k)
    else
      val j = x - 1
      print(j)
  range(0, n).for(g)
  range(0, n).for(g)
  return null
f(4)
"#;
    // Unoptimised builds verify the module, which rejects a phi over another copy's temp.
    build_ir(src);
    assert_eq!(run(src), ["-1", "0", "4", "6", "-1", "0", "4", "6"]);
}

#[test]
fn test_var_captured_through_two_closure_levels_passes_the_exact_verifier() {
    let src = r#"import { print } from "std/io"
val again = (w: Int32, f: (Int32) => Null): Null =>
  if w > 0 then
    again(w - 1, f)
    f(w - 1)
val make = (w: Int32): ((Int32) => Null) =>
  var next = 0
  return (i: Int32) =>
    next = next + 1
    again(w, j => print(next + j))
    print(next)
val f = make(3)
f(0)
f(1)
"#;
    let want: Vec<String> = ["1", "2", "3", "1", "2", "3", "4", "2"].iter().map(|s| s.to_string()).collect();
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_default_parameters_of_a_local_function_are_filled_and_read_its_captures() {
    let src = r#"import { print } from "std/io"
import { push } from "std/array"
val g = (a: Int32, name: String): Null =>
  val constant = (x: Int32 = 1): Int32 => x
  val captured = (x: Int32 = a): Int32 => x
  val heap = (x: String = name, y: String = "${name}!"): String => "${x}${y}"
  val after = (x: Int32, y: Int32 = x + a): Int32 => y
  var total = a
  val cell = (x: Int32 = total): Int32 => x
  total = total + 1
  val calls: Int32[] = [constant(), constant(2), captured(), captured(3), after(10), after(10, 4), cell()]
  print(calls)
  print(heap())
  print(heap("p"))
  print(heap("p", "q"))
g(5, "n")
g(7, "m")
"#;
    let want: Vec<String> = [
        "[1, 2, 5, 3, 15, 4, 6]", "nn!", "pn!", "pq",
        "[1, 2, 7, 3, 17, 4, 8]", "mm!", "pm!", "pq",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_default_parameters_of_a_local_function_in_recursion_values_and_threads() {
    let src = r#"import { print } from "std/io"
import { map } from "std/iter"
import { async, await } from "std/async"

val g = (a: Int32, name: String): Null =>
  val down = (n: Int32, acc: Int32 = a): Int32 => if n == 0 then acc else down(n - 1, acc + 1)
  val again = (n: Int32, step: Int32 = a): Int32 => if n <= 0 then 0 else step + again(n - 1)
  print([down(3), down(3, 0), again(3), again(3, 1)])
  val greet = (who: String = name): String => "hi ${who}"
  val h = greet
  print([h(), h("z")])
  val add = (x: Int32, y: Int32 = a): Int32 => x + y
  print([1, 2].map(add))
  val apply = (f: (Int32, Int32) => Int32): Int32 => f(10, 20)
  print(apply(add))
  print(await(async(() => "${greet()} ${greet("t")} ${down(2)}")))
  val even = (n: Int32, k: Int32 = a): Boolean => if n == 0 then true else odd(n - 1)
  val odd = (n: Int32, k: Int32 = a): Boolean => if n == 0 then false else even(n - 1)
  print([even(4), odd(4)])

g(5, "n")
g(7, "m")
"#;
    let want: Vec<String> = [
        "[8, 3, 15, 11]", r#"["hi n", "hi z"]"#, "[1, 3]", "30", "hi n hi t 7", "[true, false]",
        "[10, 3, 21, 15]", r#"["hi m", "hi z"]"#, "[1, 3]", "30", "hi m hi t 9", "[true, false]",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

const CALLBACK_SPEC_LIB: &str = r#"
import { for } from "std/iter"
import { push } from "std/array"
export val eachTwice = (xs: Int32[], f: (Int32) => Int32): Int32[] =>
  val out: Int32[] = []
  xs.for(x => push(out, f(f(x))))
  return out
val helper = (n: Int32, f: (Int32) => Int32): Int32 => if n == 0 then 0 else f(n) + helper(n - 1, f)
export val sumDown = (n: Int32, f: (Int32) => Int32): Int32 => helper(n, f)
export val both = (xs: Int32[], f: (Int32) => Int32, g: (Int32) => Boolean): Int32 =>
  var t = 0
  xs.for(x =>
    if g(x) then t = t + f(x)
  )
  return t
"#;

/// Functions given capturing lambdas, in every shape the specialisation accepts or must refuse: captured vals,
/// records, lists and `var`s, forwarded, recursive, tail-recursive and mutually recursive callees, callees that
/// keep or return the callback, generic, imported and stdlib callees, and a captured value whose source changes.
#[test]
fn test_callback_specialisation_keeps_meaning() {
    let src = r#"
import { print } from "std/io"
import { range, map, reduce, for, filter } from "std/iter"
import { push, length, sortBy, minBy, partition, groupBy } from "std/array"
import { toString } from "std/string"
import { eachTwice, sumDown, both } from "./{LIB}"

type P = { "name": String, "age": Int32 }

val apply = (xs: Int32[], f: (Int32) => Int32): Int32 =>
  var t = 0
  xs.for(x => t = t + f(x))
  return t
val forward = (xs: Int32[], f: (Int32) => Int32): Int32 => apply(xs, f) + apply(xs, f)
val rec = (n: Int32, f: (Int32) => String): String => if n == 0 then "" else "${f(n)}${rec(n - 1, f)}"
val tail = (n: Int32, acc: Int32, f: (Int32) => Int32): Int32 => if n == 0 then acc else tail(n - 1, acc + f(n), f)
val store = (keep: ((Int32) => Int32)[], f: (Int32) => Int32): Int32 =>
  push(keep, f)
  return f(1)
val give = (f: (Int32) => Int32): (Int32) => Int32 =>
  f(0)
  return f
val gen = <T, U>(xs: T[], f: (T) => U): U[] =>
  val out: U[] = []
  xs.for(x => push(out, f(x)))
  return out
val twice = (f: () => Null): Null =>
  f()
  f()
  return null
val mutual1 = (n: Int32, f: (Int32) => Int32): Int32 => if n == 0 then 0 else f(n) + mutual2(n - 1, f)
val mutual2 = (n: Int32, f: (Int32) => Int32): Int32 => if n == 0 then 0 else f(n) * 2 + mutual1(n - 1, f)
val nest = (n: Int32, f: (Int32) => Int32): Int32 =>
  if n == 0 then
    return f(0)
  return nest(n - 1, x => f(x) + n)
val two = (f: (Int32) => Int32, g: (Int32) => Int32): Int32 => f(1) * 100 + g(2)

val run = (k: Int32): Null =>
  val xs = [1, 2, 3, 4]
  var seen = 0
  var label = "s"
  val names = ["a", "b"]
  val person: P = { "name": "bo", "age": k }
  print(apply(xs, x => x + k))
  print(apply(xs, x =>
    seen = seen + 1
    return x * seen
  ))
  print(seen)
  print(forward(xs, x => x + person["age"]))
  print(rec(3, i => "${label}${i}${person["name"]}"))
  print(tail(1000, 0, i => i % k + names.length()))
  val keep: ((Int32) => Int32)[] = []
  print(store(keep, x => x + k + seen))
  print(keep[0](10))
  val g = give(x => x + k + names.length())
  print(g(5))
  print(gen(xs, x => "${x}-${label}"))
  print(gen(xs, x => { "n": x, "s": label }))
  twice(() =>
    label = "${label}!"
    return null
  )
  print(label)
  print(mutual1(5, x => x + k))
  print(nest(4, x => x * k))
  print(two(x => x + k, x => x * seen))
  val name = person["name"]
  val f = (i: Int32): String => name
  person["name"] = "changed"
  print(rec(2, f))
  print(rec(2, f))
  var cur = [0]
  print(apply(xs, x =>
    cur = [x]
    return cur[0] + k
  ))
  print(cur)
  val grow = [1]
  print(apply(grow, x =>
    if length(grow) < 5 then push(grow, x + 1)
    return x
  ))
  print(grow)
  print(eachTwice(xs, x => x * k))
  print(sumDown(4, x => x * k + seen))
  print(both(xs, x => x * k, x => x > seen - 9))
  print(xs.sortBy(x => (x * k) % 5))
  print(xs.minBy(x => (x - k) * (x - k)))
  print(xs.partition(x => x < k))
  var total = 0
  range(0, 3).for(i =>
    total = total + apply(xs, x => x * i + total)
  )
  print(total)
  return null

range(1, 4).for(k => run(k))
val empty: Int32[] = []
val z = 7
print(apply(empty, x => x + z))
"#;
    let want = [r#"14"#, r#"30"#, r#"4"#, r#"28"#, r#"s3bos2bos1bo"#, r#"2000"#, r#"6"#, r#"15"#, r#"8"#, r#"["1-s", "2-s", "3-s", "4-s"]"#, r#"[{"n": 1, "s": "s"}, {"n": 2, "s": "s"}, {"n": 3, "s": "s"}, {"n": 4, "s": "s"}]"#, r#"s!!"#, r#"28"#, r#"10"#, r#"208"#, r#"bobo"#, r#"bobo"#, r#"14"#, r#"[4]"#, r#"1"#, r#"[1, 2]"#, r#"[1, 2, 3, 4]"#, r#"26"#, r#"10"#, r#"[1, 2, 3, 4]"#, r#"1"#, r#"[[], [1, 2, 3, 4]]"#, r#"70"#, r#"18"#, r#"30"#, r#"4"#, r#"36"#, r#"s3bos2bos1bo"#, r#"2500"#, r#"7"#, r#"16"#, r#"9"#, r#"["1-s", "2-s", "3-s", "4-s"]"#, r#"[{"n": 1, "s": "s"}, {"n": 2, "s": "s"}, {"n": 3, "s": "s"}, {"n": 4, "s": "s"}]"#, r#"s!!"#, r#"35"#, r#"10"#, r#"308"#, r#"bobo"#, r#"bobo"#, r#"18"#, r#"[4]"#, r#"1"#, r#"[1, 2]"#, r#"[4, 8, 12, 16]"#, r#"36"#, r#"20"#, r#"[3, 1, 4, 2]"#, r#"2"#, r#"[[1], [2, 3, 4]]"#, r#"70"#, r#"22"#, r#"30"#, r#"4"#, r#"44"#, r#"s3bos2bos1bo"#, r#"3000"#, r#"8"#, r#"17"#, r#"10"#, r#"["1-s", "2-s", "3-s", "4-s"]"#, r#"[{"n": 1, "s": "s"}, {"n": 2, "s": "s"}, {"n": 3, "s": "s"}, {"n": 4, "s": "s"}]"#, r#"s!!"#, r#"42"#, r#"10"#, r#"408"#, r#"bobo"#, r#"bobo"#, r#"22"#, r#"[4]"#, r#"1"#, r#"[1, 2]"#, r#"[9, 18, 27, 36]"#, r#"46"#, r#"30"#, r#"[2, 4, 1, 3]"#, r#"3"#, r#"[[1, 2], [3, 4]]"#, r#"70"#, r#"0"#];
    let out = run_asan_case_lib(src, Some(CALLBACK_SPEC_LIB), false, false).expect("build");
    assert_eq!(out, want);
    if let Some(out) = run_asan_case_lib(src, Some(CALLBACK_SPEC_LIB), true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_capturing_lambda_to_user_function_needs_no_closure() {
    let ir = build_ir(
        r#"
import { print } from "std/io"
import { for } from "std/iter"

val apply = (xs: Int32[], f: (Int32) => Int32): Int32 =>
  var t = 0
  xs.for(x => t = t + f(x))
  return t

val go = (k: Int32): Int32 =>
  var seen = 0
  val total = apply([1, 2, 3], x =>
    seen = seen + 1
    return x + k
  )
  return total + seen

print(go(1))
"#,
    );
    let go = ir_function(&ir, "go");
    assert!(!go.is_empty(), "no @go in the IR");
    assert!(!go.contains("lin_closure_release") && !go.contains("call ptr @lin_alloc"), "{go}");
}

/// A fault inside an imported function keeps its location when the function is copied into its caller.
#[test]
fn test_specialised_imported_function_keeps_fault_location() {
    let dir = std::env::temp_dir().join(format!("lin_callback_loc_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("lib.lin"), "export val pick = (xs: Int32[], i: Int32, f: (Int32) => Int32): Int32 =>\n  return f(xs[i])\n").unwrap();
    fs::write(
        dir.join("main.lin"),
        "import { print } from \"std/io\"\nimport { pick } from \"./lib\"\nval go = (n: Int32): Int32 => pick([5], n, x => x + n)\nprint(go(3))\n",
    )
    .unwrap();
    let bin = dir.join("m.out");
    let built = lin_cmd().args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()]).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let out = Command::new(&bin).output().unwrap();
    let _ = fs::remove_dir_all(&dir);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("lib.lin:2:") && err.contains("array index 3 out of bounds"), "{err}");
}

#[test]
fn test_a_lambda_applied_where_it_is_written() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type R = { "k": Int32 }

val log: String[] = []
val v = (n: Int32): Int32 =>
  push(log, "a${n}")
  return n
val diff = ((a, b) =>
  push(log, "body")
  return a - b
)(v(5), v(3))
print("${diff} ${toString(log)}")

val rs: R[] = [{ "k": 1 }]
val same = ((r) => r)(rs[0])
same["k"] = 10
print("${toString(rs)} ${((r) => r["k"])(rs[0])} ${((x) => x + 1)(2)}")

val sign = (n: Int32): String =>
  val word = ((m) =>
    if m > 1 then return "big"
    return "small"
  )(n)
  return "${word}!"
print("${sign(0)} ${sign(5)}")

val down = (n: Int32): Int32 => if n <= 0 then 0 else ((m) => down(m - 1))(n) + 1
print(toString(down(5)))
"#);
    assert_eq!(
        output,
        [r#"2 ["a5", "a3", "body"]"#, r#"[{"k": 10}] 10 3"#, "small! big!", "5"]
    );
}

/// Each argument is typed once, so nesting applied lambdas does not double the checking per level.
#[test]
fn test_applied_lambdas_nested_thirty_deep() {
    let output = run(r#"import { print } from "std/io"
print(((x29) => x29 + 1)(((x28) => x28 + 1)(((x27) => x27 + 1)(((x26) => x26 + 1)(((x25) => x25 + 1)(((x24) => x24 + 1)(((x23) => x23 + 1)(((x22) => x22 + 1)(((x21) => x21 + 1)(((x20) => x20 + 1)(((x19) => x19 + 1)(((x18) => x18 + 1)(((x17) => x17 + 1)(((x16) => x16 + 1)(((x15) => x15 + 1)(((x14) => x14 + 1)(((x13) => x13 + 1)(((x12) => x12 + 1)(((x11) => x11 + 1)(((x10) => x10 + 1)(((x9) => x9 + 1)(((x8) => x8 + 1)(((x7) => x7 + 1)(((x6) => x6 + 1)(((x5) => x5 + 1)(((x4) => x4 + 1)(((x3) => x3 + 1)(((x2) => x2 + 1)(((x1) => x1 + 1)(((x0) => x0 + 1)(1)))))))))))))))))))))))))))))))
"#);
    assert_eq!(output, ["31"]);
}

/// A partial application makes a function value of its callee with no `MakeClosure` to show for it. A
/// `var` the callee writes must still be held while a call of that value can run.
#[test]
fn test_a_partial_application_that_writes_a_var_being_read_under_asan() {
    let program = r#"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
import { maxBy, length } from "std/array"
var zs: Int32[] = [33, 41, 44]
var ys: Int32[] = [5]
val cb = (n: Int32, x: Int32): Int32 =>
  zs = [x, x]
  ys = [x]
  return x
val apply = (f: (Int32) => Int32, v: Int32): Int32 => f(v)
val p = cb(7,)
val r2 = zs.map(p)
val xs: String[] = ["w0"]
val k = length(xs)
print(toString(r2))
print(toString(ys.map(p)))
print(toString(apply(x => x + k, 1)))
print(toString(xs.maxBy(x => length(x))))
"#;
    if let Some(out) = run_asan_case(program, true, true) {
        assert_eq!(out, vec!["[33, 41, 44]", "[44]", "2", "w0"]);
    }
}

/// The arguments a partial application leaves open are unknown to the bounds checker: a direct call
/// that passes a non-negative index proves nothing about them.
#[test]
fn test_a_partial_application_keeps_the_bounds_check_on_its_open_argument() {
    let program = r#"import { print } from "std/io"
import { toString } from "std/string"
val xs: Int32[] = [1, 2, 3, 4]
val at = (n: Int32, i: Int32): Int32 =>
  if i < 4 then
    return xs[i]
  return n
val go = (below: Int32) =>
  print(toString(at(0, 1)))
  val p = at(0,)
  print(toString(p(below)))
go(0 - 100000000)
"#;
    let dir = std::env::temp_dir().join(format!("lin_partial_bounds_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("main.lin"), program).unwrap();
    let bin = dir.join("m.out");
    let built = lin_cmd().args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()]).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let out = Command::new(&bin).output().unwrap();
    let _ = fs::remove_dir_all(&dir);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("array index -100000000 out of bounds"), "{err}");
}

/// Builds the files of a program under ASan in a directory of their own and returns what `main.lin` prints.
/// `None` when the ASan runtime has not been built.
fn run_asan_files(files: &[(&str, &str)]) -> Option<Vec<String>> {
    if leak_runtime::fresh_asan_runtime().is_none() {
        eprintln!("skipped: ASan runtime not built (scripts/build-asan-runtime.sh)");
        return None;
    }
    let dir = std::env::temp_dir().join(format!("lin_module_var_{}_{}", std::process::id(), TEST_COUNTER.fetch_add(1, Ordering::SeqCst)));
    fs::create_dir_all(&dir).unwrap();
    for (name, source) in files {
        fs::write(dir.join(name), source).unwrap();
    }
    let bin = dir.join("m.out");
    let built = lin_cmd()
        .env("LIN_SANITIZE", "address")
        .env("LIN_VERIFY_RC", "exact")
        .env_remove("LIN_RUNTIME_LIB")
        .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let out = Command::new(&bin).env("ASAN_OPTIONS", "detect_leaks=0").output().unwrap();
    let _ = fs::remove_dir_all(&dir);
    assert!(out.status.success(), "binary failed: {}", String::from_utf8_lossy(&out.stderr));
    Some(String::from_utf8_lossy(&out.stdout).lines().map(|l| l.to_string()).collect())
}

/// Module state that is written by a callback while the module reads it.
const STATEFUL_LIB: &str = r#"import { map } from "std/iter"
var zs: Int32[] = [33, 41, 44]
var names: String[] = ["a${1}", "b${2}"]
var who = "name"
var rec: { "n": Int32, "s": String } = { "n": 1, "s": "one" }
var table: { String: String } = { "k": "v${1}" }
var step: () => String = () => "first${1}"
export val put = (x: Int32): Int32 =>
  zs = [x, x]
  return x
export val each = (f: (Int32) => Int32): Int32[] => zs.map(f)
export val rename = (s: String): String =>
  names = ["${s}!"]
  return s
export val eachName = (f: (String) => String): String[] => names.map(f)
export val setWho = (s: String): Null =>
  who = "${s}${s}"
  return null
export val withWho = (f: () => Null): String =>
  who = "heap${who}"
  val w = who
  f()
  return "${w}!"
export val setRec = (n: Int32): Null =>
  rec = { "n": n, "s": "s${n}" }
  return null
export val readRec = (f: (Int32) => Null): String =>
  rec = { "n": 2, "s": "two${2}" }
  val s = rec["s"]
  f(5)
  f(6)
  return "${s} ${rec["s"]}"
export val setKey = (k: String): Null =>
  table = { "k": "new${k}" }
  return null
export val withKey = (f: (String) => Null): String =>
  val v = table["k"]
  f("x")
  return "${v} ${table["k"]}"
export val setStep = (s: String): Null =>
  step = () => "second${s}"
  return null
export val runStep = (f: (String) => Null): String =>
  val old = step
  f("y")
  return "${old()} ${step()}"
"#;

#[test]
fn test_an_imported_modules_var_is_held_while_a_callback_writes_it_under_asan() {
    let main = r#"import { print } from "std/io"
import { toString } from "std/string"
import { put, each, rename, eachName, setWho, withWho, setRec, readRec, setKey, withKey, setStep, runStep } from "./lib"
print(toString(each(x => put(x))))
print(toString(each(put)))
print(toString(eachName(rename)))
print(withWho(() => setWho("longer string here")))
print(readRec(setRec))
print(readRec(n => setRec(n * 2)))
print(withKey(setKey))
print(runStep(s => setStep(s)))
"#;
    if let Some(out) = run_asan_files(&[("main.lin", main), ("lib.lin", STATEFUL_LIB)]) {
        assert_eq!(
            out,
            vec!["[33, 41, 44]", "[44, 44]", r#"["a1", "b2"]"#, "heapname!", "two2 s6", "two2 s12", "v1 newx", "first1 secondy"]
        );
    }
}

/// The writer is made into a function value by a third module, by partial application of the importer, and
/// stored by the library to be called later from a call that takes no function.
#[test]
fn test_a_module_var_written_through_a_third_module_or_a_stored_callback_under_asan() {
    let lib = r#"import { map } from "std/iter"
var zs: Int32[] = [33, 41, 44]
export val put = (n: Int32, x: Int32): Int32 =>
  zs = [x, x]
  return x
export val each = (f: (Int32) => Int32): Int32[] => zs.map(f)
"#;
    let mid = r#"import { put, each } from "./lib"
export val viaMid = (): Int32[] =>
  val p = put(0,)
  return each(p)
"#;
    let store = r#"var held: ((Int32) => Int32)[] = []
export val on = (f: (Int32) => Int32): Null =>
  held = [f]
  return null
export val fire = (x: Int32): Int32 => held[0](x)
"#;
    let main = r#"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
import { viaMid } from "./mid"
import { on, fire } from "./store"
var zs: Int32[] = [3, 4, 5]
val keep = (x: Int32): Int32 =>
  zs = [x, x]
  return x
print(toString(viaMid()))
on(keep)
print(toString(zs.map(fire)))
print(toString(zs))
"#;
    if let Some(out) = run_asan_files(&[("main.lin", main), ("lib.lin", lib), ("mid.lin", mid), ("store.lin", store)]) {
        assert_eq!(out, vec!["[33, 41, 44]", "[3, 4, 5]", "[5, 5]"]);
    }
}

/// Module state is shared by every thread, so a thread may not reach the writer at all.
#[test]
fn test_a_thread_may_not_reach_an_imported_modules_var() {
    let dir = std::env::temp_dir().join(format!("lin_module_var_thread_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("lib.lin"), STATEFUL_LIB).unwrap();
    let main = r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"
import { put, each } from "./lib"
val t = async(() => each(x => put(x)))
print(toString(await(t)))
"#;
    fs::write(dir.join("main.lin"), main).unwrap();
    let built = lin_cmd().args(["build", dir.join("main.lin").to_str().unwrap(), "-o", dir.join("m.out").to_str().unwrap()]).output().unwrap();
    let _ = fs::remove_dir_all(&dir);
    assert!(!built.status.success());
    let err = String::from_utf8_lossy(&built.stderr);
    assert!(err.contains("which every thread shares"), "{err}");
}

/// A `val`'s once-only store is not a reassignment, but any other store its initialiser makes is one:
/// here the first read of `extra` runs inside `walk`'s map and reassigns the list being mapped.
#[test]
fn test_an_initialiser_that_reassigns_a_var_being_read_under_asan() {
    let lib = r#"import { map } from "std/iter"
var zs: Int32[] = [33, 41, 44]
export val extra: Int32[] = if true then zs = [9, 9, 9] else []
export val walk = (): Int32[] => zs.map(x => x + extra[0])
"#;
    let main = r#"import { print } from "std/io"
import { toString } from "std/string"
import { walk } from "./lib"
print(toString(walk()))
print(toString(walk()))
"#;
    if let Some(out) = run_asan_files(&[("main.lin", main), ("lib.lin", lib)]) {
        assert_eq!(out, vec!["[42, 50, 53]", "[18, 18, 18]"]);
    }
}

/// An import cycle reads a `val` of the module that is still being initialised from, through the
/// once-guard: the value read is always the stored one.
#[test]
fn test_vals_read_across_an_import_cycle_during_initialisation_under_asan() {
    let a = r#"import { map } from "std/iter"
import { fromB } from "./libb"
export val inA: Int32[] = [1, 2, 3]
export val useB = (): Int32[] => inA.map((x: Int32): Int32 => x + fromB[0])
export val backA = (): Int32 => inA[0]
"#;
    let b = r#"import { backA } from "./main_a"
export val fromB: Int32[] = [backA() + 10]
"#;
    let main = r#"import { print } from "std/io"
import { toString } from "std/string"
import { useB } from "./main_a"
print(toString(useB()))
"#;
    if let Some(out) = run_asan_files(&[("main.lin", main), ("main_a.lin", a), ("libb.lin", b)]) {
        assert_eq!(out, vec!["[12, 13, 14]"]);
    }
}

/// Function values whose signatures take or return something other than a scalar or a string, each
/// called through a parameter. `n` rounds.
fn typed_entry_program(n: u32) -> String {
    format!(
        r#"import {{ print }} from "std/io"
import {{ for, range }} from "std/iter"
import {{ push, length }} from "std/array"
import {{ toString }} from "std/string"

val callNull = (f: (Int32) => Null, n: Int32): Null => f(n)
val callUnion = (f: (Int32 | String) => Int32 | String, a: Int32 | String): Int32 | String => f(a)
val callArr = (f: (Int32[]) => Int32[], a: Int32[]): Int32[] => f(a)
val callMap = (f: ({{ String: Int32 }}) => {{ String: Int32 }}, m: {{ String: Int32 }}): {{ String: Int32 }} => f(m)
val callFn = (f: (Int32) => (Int32) => Int32, n: Int32): Int32 => f(n)(1)
val callUnit = (f: (Null) => Null): Null => f(null)
val widerResult = (f: (Int32) => Int32 | String, n: Int32): Int32 | String => f(n)
val widerParam = (f: (String) => Int32, s: String): Int32 => f(s)
val callLiteral = (f: (3) => Int32): Int32 => f(3)
val callBigLiteral = (f: (3000000000) => Int64): Int64 => f(3000000000)
val callLiteralResult = (f: (5) => 5): Int32 => f(5) + 0

var seen: Int32[] = []
var names: String[] = []
val off = 7
val tag = "t"
val visit = (n: Int32): Null => push(seen, n + off)
val named = (s: String, n: Int32): Null => push(seen, length("${{s}}${{toString(n)}}"))
val same = (v: Int32 | String): Int32 | String => v
val grow = (a: Int32[]): Int32[] =>
  push(a, off)
  return a
val keep = (m: {{ String: Int32 }}): {{ String: Int32 }} =>
  m["k"] = off
  return m
val adder = (n: Int32): (Int32) => Int32 => (m: Int32) => n + m + off
val unit = (v: Null): Null => push(names, tag)
val number = (n: Int32): Int32 => n + off
val measure = (v: String | Int32): Int32 => length(toString(v)) + off
val three = (n: 3): Int32 => n + off
val big = (n: 3000000000): Int64 => n + 1
val five = (n: 5): 5 => n

var total = 0
range(0, {n}).for(i =>
  callNull(visit, i)
  callNull(named("p",), i)
  callUnit(unit)
  val s = "s${{toString(i)}}"
  total = total + length(toString(callUnion(same, s))) + length(toString(callUnion(same, i)))
  val a = [i]
  val grown = callArr(grow, a)
  val m: {{ String: Int32 }} = {{ "a": i }}
  val kept = callMap(keep, m)
  total = total + length(grown) + length(a) + (m["k"] ?? 0) + (kept["a"] ?? 0) + callFn(adder, i)
  total = total + length(toString(widerResult(number, i))) + widerParam(measure, s)
  total = total + callLiteral(three) + callLiteralResult(five)
  total = total + (if callBigLiteral(big) == 3000000001 then 1 else 0)
)
print("${{total}} ${{length(seen)}} ${{length(names)}}")
print(toString(seen.length() + names.length()))"#
    )
}

#[test]
fn test_function_values_of_any_signature_called_through_the_typed_entry_under_asan() {
    let n = 30u32;
    let digits = |i: u32| i.to_string().len() as u32;
    let total: u32 = (0..n)
        .map(|i| {
            let s = 1 + digits(i);
            s + digits(i) + 2 + 2 + 7 + i + (i + 1 + 7) + digits(i + 7) + (s + 7) + 10 + 5 + 1
        })
        .sum();
    let want = vec![format!("{total} {} {n}", 2 * n), (3 * n).to_string()];
    let source = typed_entry_program(n);
    assert_eq!(run(&source), want);
    if let Some(out) = run_asan_case(&source, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_function_values_of_any_signature_called_through_the_typed_entry_do_not_leak_per_call() {
    assert_no_per_call_leak(typed_entry_program, "typed_entry_signatures");
}

#[test]
fn test_calls_through_a_function_value_take_the_typed_entry_for_boxed_and_pointer_signatures() {
    let ir = build_ir(&typed_entry_program(3));
    for caller in ["callNull", "callUnion", "callArr", "callMap", "callFn", "callUnit", "callLiteral", "callBigLiteral", "callLiteralResult"] {
        assert!(ir_function(&ir, caller).contains("%ir_typed("), "{caller} has no typed call");
    }
}

/// A closure inside a closure shares the `var` with the function that made it: the cell is passed on as
/// a cell, whatever it holds and however long each closure lives.
#[test]
fn test_a_var_captured_through_nested_closures_is_shared() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map } from "std/iter"

type R = { "n": Int32 }
type Circle = { "type": "circle", "r": Int32 }
type Square = { "type": "square", "side": Int32 }
type Shape = Circle | Square

val size = (s: Shape): Int32 => if s is Circle then s["r"] else s["side"]

val numbers = (p: Int32): Null =>
  var v: Int32 = p
  val w: Int32 = p + 1
  val direct = (): Null =>
    v = v + 1
    print("number ${v} ${w}")
  val outer = (): (() => Null) =>
    return (): Null =>
      v = v + 10
      print("number nested ${v} ${w}")
  val nested = outer()
  direct()
  nested()
  v = v + 100
  nested()
  print("number after ${v}")

val booleans = (p: Boolean): Null =>
  var v: Boolean = p
  val w: Boolean = !p
  val outer = (): (() => Null) =>
    return (): Null =>
      v = !v
      print("boolean nested ${v} ${w}")
  val nested = outer()
  nested()
  print("boolean after ${v}")
  v = p
  nested()

val strings = (p: String): Null =>
  var v: String = "${p}-var"
  val w: String = "${p}-val"
  val outer = (): (() => Null) =>
    return (): Null =>
      print("string nested ${v} ${w}")
      v = "${v}!"
  val nested = outer()
  nested()
  print("string after ${v}")
  v = "${p}-again"
  nested()
  print("string after ${v}")

val records = (p: Int32): Null =>
  var v: R = { "n": p }
  val w: R = { "n": p + 1 }
  val outer = (): (() => Null) =>
    return (): Null =>
      print("record nested ${v["n"]} ${w["n"]}")
      v = { "n": v["n"] + 10 }
  val nested = outer()
  nested()
  print("record after ${v["n"]}")
  v = w
  nested()
  print("record after ${toString(v)} ${toString(w)}")

val maps = (p: Int32): Null =>
  var v: { String: R } = { "a": { "n": p } }
  val w: { String: R } = { "a": { "n": p + 1 } }
  val outer = (): (() => Null) =>
    return (): Null =>
      print("map nested ${toString(v)} ${toString(w)}")
      v = { "a": { "n": p + 10 } }
  val nested = outer()
  nested()
  print("map after ${toString(v)}")
  v = w
  nested()
  print("map after ${toString(v)}")

val sums = (p: Int32): Null =>
  var v: Shape = { "type": "circle", "r": p }
  val w: Shape = { "type": "square", "side": p + 1 }
  val outer = (): (() => Null) =>
    return (): Null =>
      print("sum nested ${size(v)} ${size(w)}")
      v = { "type": "square", "side": size(v) + 10 }
  val nested = outer()
  nested()
  print("sum after ${size(v)}")
  v = w
  nested()
  print("sum after ${toString(v)}")

val unions = (p: String): Null =>
  var v: String | Int32 = "${p}-var"
  val w: String | Int32 = 7
  val outer = (): (() => Null) =>
    return (): Null =>
      print("union nested ${toString(v)} ${toString(w)}")
      v = if v is String then 3 else "${p}-back"
  val nested = outer()
  nested()
  print("union after ${toString(v)}")
  v = w
  nested()
  print("union after ${toString(v)}")

val lists = (p: Int32): Null =>
  var v: Int32[] = [p]
  val w: String[] = ["w${p}"]
  val outer = (): (() => Null) =>
    return (): Null =>
      print("list nested ${toString(v)} ${toString(w)}")
      v = [p, p]
  val nested = outer()
  nested()
  print("list after ${toString(v)}")
  v = [p + 1]
  nested()
  print("list after ${toString(v)}")

val functions = (p: Int32): Null =>
  var v: (Int32) => Int32 = (x: Int32): Int32 => x + p
  val w: (Int32) => Int32 = (x: Int32): Int32 => x * p
  val outer = (): (() => Null) =>
    return (): Null =>
      print("function nested ${v(1)} ${w(2)}")
      v = (x: Int32): Int32 => x - p
  val nested = outer()
  nested()
  print("function after ${v(1)}")
  v = w
  nested()
  print("function after ${v(1)}")

val deeper = (p: String): Null =>
  var v: String = p
  val one = (): (() => (() => Null)) =>
    return (): (() => Null) =>
      return (): Null =>
        v = "${v}+"
        print("deeper ${v}")
  val g = one()()
  g()
  g()
  print("deeper after ${v}")

val escaping = (p: String): (() => String) =>
  var v: String = p
  val mk = (): (() => String) =>
    return (): String =>
      v = "${v}."
      return v
  return mk()

type Holder = { "f": () => Null }
var saved: (() => Null)[] = []

val later = (f: () => Null): Null =>
  f()
  f()

val make = (p: String): (() => Null)[] =>
  var s: String = "${p}-s"
  var r: R = { "n": 1 }
  var xs: String[] = [p]
  var m: Shape = { "type": "circle", "r": 2 }
  var u: String | Int32 = "${p}-u"
  val outer = (): (() => (() => Null)[]) =>
    return (): (() => Null)[] =>
      val write = (): Null =>
        s = "${s}!"
        r = { "n": r["n"] + 1 }
        xs = [xs[0], s]
        m = { "type": "square", "side": size(m) + 1 }
        u = if u is String then 4 else "${p}-back"
      val read = (): Null => print("${s} ${r["n"]} ${toString(xs)} ${size(m)} ${toString(u)}")
      return [write, read]
  return outer()()

val pair = (p: String): Null =>
  var s: String = p
  val mk = (): (() => (() => Null)) =>
    return (): (() => Null) =>
      return (): Null =>
        s = "${s}~"
        print("pair ${s}")
  val first = mk()()
  first()
  val second = mk()()
  second()

val stored = (p: String): Null =>
  val fs = make(p)
  val h: Holder = { "f": fs[0] }
  val byName: { String: () => Null } = { "read": fs[1] }
  saved = [fs[0], fs[1]]
  h["f"]()
  val read = byName["read"]
  if read != null then read()
  later(fs[0])
  fs[1]()

val looped = (p: String): Null =>
  var total: String = p
  val mk = (): (() => Null)[] =>
    return range(0, 3).map(i =>
      return (): Null =>
        total = "${total}${i}")
  mk().for(f => f())
  print("looped ${total}")

val three = (p: String): (() => (() => (() => String))) =>
  var s: String = p
  return (): (() => (() => String)) =>
    return (): (() => String) =>
      return (): String =>
        s = "${s}^"
        return s

val inLoop = (p: Int32): Null =>
  var fs: (() => Null)[] = []
  range(0, 3).for(i =>
    var s: String = "loop${p}-${i}"
    val mk = (): (() => Null) =>
      return (): Null =>
        s = "${s}'"
        print(s)
    fs = [mk(), mk()])
  fs.for(f => f())

range(0, 3).for(i =>
  numbers(i)
  booleans(i == 0)
  strings("s${i}")
  records(i)
  maps(i)
  sums(i)
  unions("u${i}")
  lists(i)
  functions(i + 2)
  deeper("d${i}")
  val g = escaping("e${i}")
  print("${g()} ${g()}")
  pair("p${i}")
  stored("h${i}")
  looped("l${i}")
  val t = three("t${i}")()()
  print("${t()} ${t()}")
  inLoop(i))
saved.for(f => f())
"##;
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, [
            r#"number 1 1"#,
            r#"number nested 11 1"#,
            r#"number nested 121 1"#,
            r#"number after 121"#,
            r#"boolean nested false false"#,
            r#"boolean after false"#,
            r#"boolean nested false false"#,
            r#"string nested s0-var s0-val"#,
            r#"string after s0-var!"#,
            r#"string nested s0-again s0-val"#,
            r#"string after s0-again!"#,
            r#"record nested 0 1"#,
            r#"record after 10"#,
            r#"record nested 1 1"#,
            r#"record after {"n": 11} {"n": 1}"#,
            r#"map nested {"a": {"n": 0}} {"a": {"n": 1}}"#,
            r#"map after {"a": {"n": 10}}"#,
            r#"map nested {"a": {"n": 1}} {"a": {"n": 1}}"#,
            r#"map after {"a": {"n": 10}}"#,
            r#"sum nested 0 1"#,
            r#"sum after 10"#,
            r#"sum nested 1 1"#,
            r#"sum after {"type": "square", "side": 11}"#,
            r#"union nested u0-var 7"#,
            r#"union after 3"#,
            r#"union nested 7 7"#,
            r#"union after u0-back"#,
            r#"list nested [0] ["w0"]"#,
            r#"list after [0, 0]"#,
            r#"list nested [1] ["w0"]"#,
            r#"list after [0, 0]"#,
            r#"function nested 3 4"#,
            r#"function after -1"#,
            r#"function nested 2 4"#,
            r#"function after -1"#,
            r#"deeper d0+"#,
            r#"deeper d0++"#,
            r#"deeper after d0++"#,
            r#"e0. e0.."#,
            r#"pair p0~"#,
            r#"pair p0~~"#,
            r#"h0-s! 2 ["h0", "h0-s!"] 3 4"#,
            r#"h0-s!!! 4 ["h0", "h0-s!!!"] 5 4"#,
            r#"looped l0012"#,
            r#"t0^ t0^^"#,
            r#"loop0-2'"#,
            r#"loop0-2''"#,
            r#"number 2 2"#,
            r#"number nested 12 2"#,
            r#"number nested 122 2"#,
            r#"number after 122"#,
            r#"boolean nested true true"#,
            r#"boolean after true"#,
            r#"boolean nested true true"#,
            r#"string nested s1-var s1-val"#,
            r#"string after s1-var!"#,
            r#"string nested s1-again s1-val"#,
            r#"string after s1-again!"#,
            r#"record nested 1 2"#,
            r#"record after 11"#,
            r#"record nested 2 2"#,
            r#"record after {"n": 12} {"n": 2}"#,
            r#"map nested {"a": {"n": 1}} {"a": {"n": 2}}"#,
            r#"map after {"a": {"n": 11}}"#,
            r#"map nested {"a": {"n": 2}} {"a": {"n": 2}}"#,
            r#"map after {"a": {"n": 11}}"#,
            r#"sum nested 1 2"#,
            r#"sum after 11"#,
            r#"sum nested 2 2"#,
            r#"sum after {"type": "square", "side": 12}"#,
            r#"union nested u1-var 7"#,
            r#"union after 3"#,
            r#"union nested 7 7"#,
            r#"union after u1-back"#,
            r#"list nested [1] ["w1"]"#,
            r#"list after [1, 1]"#,
            r#"list nested [2] ["w1"]"#,
            r#"list after [1, 1]"#,
            r#"function nested 4 6"#,
            r#"function after -2"#,
            r#"function nested 3 6"#,
            r#"function after -2"#,
            r#"deeper d1+"#,
            r#"deeper d1++"#,
            r#"deeper after d1++"#,
            r#"e1. e1.."#,
            r#"pair p1~"#,
            r#"pair p1~~"#,
            r#"h1-s! 2 ["h1", "h1-s!"] 3 4"#,
            r#"h1-s!!! 4 ["h1", "h1-s!!!"] 5 4"#,
            r#"looped l1012"#,
            r#"t1^ t1^^"#,
            r#"loop1-2'"#,
            r#"loop1-2''"#,
            r#"number 3 3"#,
            r#"number nested 13 3"#,
            r#"number nested 123 3"#,
            r#"number after 123"#,
            r#"boolean nested true true"#,
            r#"boolean after true"#,
            r#"boolean nested true true"#,
            r#"string nested s2-var s2-val"#,
            r#"string after s2-var!"#,
            r#"string nested s2-again s2-val"#,
            r#"string after s2-again!"#,
            r#"record nested 2 3"#,
            r#"record after 12"#,
            r#"record nested 3 3"#,
            r#"record after {"n": 13} {"n": 3}"#,
            r#"map nested {"a": {"n": 2}} {"a": {"n": 3}}"#,
            r#"map after {"a": {"n": 12}}"#,
            r#"map nested {"a": {"n": 3}} {"a": {"n": 3}}"#,
            r#"map after {"a": {"n": 12}}"#,
            r#"sum nested 2 3"#,
            r#"sum after 12"#,
            r#"sum nested 3 3"#,
            r#"sum after {"type": "square", "side": 13}"#,
            r#"union nested u2-var 7"#,
            r#"union after 3"#,
            r#"union nested 7 7"#,
            r#"union after u2-back"#,
            r#"list nested [2] ["w2"]"#,
            r#"list after [2, 2]"#,
            r#"list nested [3] ["w2"]"#,
            r#"list after [2, 2]"#,
            r#"function nested 5 8"#,
            r#"function after -3"#,
            r#"function nested 4 8"#,
            r#"function after -3"#,
            r#"deeper d2+"#,
            r#"deeper d2++"#,
            r#"deeper after d2++"#,
            r#"e2. e2.."#,
            r#"pair p2~"#,
            r#"pair p2~~"#,
            r#"h2-s! 2 ["h2", "h2-s!"] 3 4"#,
            r#"h2-s!!! 4 ["h2", "h2-s!!!"] 5 4"#,
            r#"looped l2012"#,
            r#"t2^ t2^^"#,
            r#"loop2-2'"#,
            r#"loop2-2''"#,
            r#"h2-s!!!! 5 ["h2", "h2-s!!!!"] 6 h2-back"#,
        ]);
    }
}

#[test]
fn test_a_nested_closure_over_vars_and_a_record_value_runs() {
    let src = r##"import { print } from "std/io"
type R = { "n": Int32 }
val main = (): Null =>
  var q: R = { "n": 2 }
  val rs: R[] = [{ "n": 3 }]
  var c: Int32 = 0
  val o = { "go": (k: Int32): Null => print("go") }
  val mk = (t: R): ((Int32) => Null) =>
    return (k: Int32): Null =>
      c = c + k
      rs[0] = q
      return null
  val g = mk(q)
  print("done")
  return null
main()
"##;
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, ["done"]);
    }
}

#[test]
fn test_a_fault_releases_the_cells_of_nested_closures() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"
import { range, for } from "std/iter"

val work = (i: Int32): Int32 =>
  var s: String = "s${i}"
  var xs: String[] = [s]
  val mk = (): (() => (() => Null)) =>
    return (): (() => Null) =>
      return (): Null =>
        s = "${s}!"
        xs = [s, s]
        print("${s} ${xs[i]}")
  val g = mk()()
  g()
  return 0

range(0, 3).for(i =>
  val r = async(() => work(i)).await()
  print(if r is Error then "fault" else toString(r)))
"##;
    if let Some(out) = run_asan_case_full_env(src, None, true, true, true, &[("LIN_UNWIND_PADS", "1")]) {
        assert_eq!(out, ["s0! s0!", "0", "s1! s1!", "0", "fault"]);
    }
}

// A local function is built only once the bindings it captures exist, wherever another local
// function that needs it later is written.
#[test]
fn test_local_functions_are_built_after_the_values_they_capture() {
    let src = r##"import { print } from "std/io"

val main = (): Null =>
  val inc = (k: Int32): Null => print("inc ${k}")
  val mk = (): ((Int32) => Null) =>
    return (k: Int32): Null => inc(k)
  val g = mk()
  val f = (): Null => g(9)
  f()
  val tag = "t${1}"
  val outer = (): Null => inner()
  val mid = "m${2}"
  val inner = (): Null => print("${tag} ${mid}")
  val twice = "${mid}${mid}"
  val last = (): Null =>
    outer()
    print(twice)
  last()
  return null
main()
"##;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, ["inc 9", "t1 m2", "m2m2"]);
    }
}

// A local function may use its own name as a value in its body, where no closure nests it.
#[test]
fn test_a_local_function_passes_itself_as_a_value() {
    let src = r##"import { print } from "std/io"
import { for, range } from "std/iter"
import { push, length } from "std/array"

type Tree = { "kids": Tree[], "n": Int32 }
type Step = (Int32) => Null

val visit = <T>(x: T, f: (T) => Null): Null =>
  f(x)
  return null

val call = (k: Int32, f: Step): Null => f(k)

val go = (t: Tree, label: String): Null =>
  var s: Int32 = 0
  val v = (x: Tree): Null =>
    s = s + x["n"]
    x["kids"].for(k => visit(k, v))
    return null
  visit(t, v)
  print("${label} ${s}")
  val down = (k: Int32): Null =>
    s = s * 10 + k
    if k > 0 then call(k - 1, down)
    return null
  down(3)
  print(s)
  val deep = (k: Int32): Null =>
    print("${label}:${k}")
    if k > 0 then range(0, 1).for(i => range(0, 1).for(j => call(k - 1, deep)))
    return null
  deep(2)
  val d = (k: Int32, step: Int32 = 1): Null =>
    print("${label} ${k} ${step}")
    val fs = [d]
    if k > 0 then fs[0](k - step, step)
    return null
  d(2)
  return null

val free = (): Null =>
  val down = (k: Int32): Int32 =>
    if k == 0 then return 0
    val fs: ((Int32) => Int32)[] = [down]
    return fs[0](k - 1) + 1
  print(down(3))
  return null

val returned = (start: Int32): Step =>
  var total: Int32 = start
  val me = (k: Int32): Null =>
    total = total + k
    print(total)
    if k > 0 then call(k - 1, me)
    return null
  return me

go({ "kids": [{ "kids": [], "n": 2 }], "n": 3 }, "g")
free()
val held = returned(5)
held(1)
held(0)
"##;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, ["g 5", "53210", "g:2", "g:1", "g:0", "g 2 1", "g 1 1", "g 0 1", "3", "6", "6", "6"]);
    }
}

// A tail call of a local function by its own name is a jump: it builds no closure.
#[test]
fn test_a_local_tail_recursion_builds_no_closure_of_itself() {
    let ir = build_ir(r#"
import { print } from "std/io"
val go = (step: Int32): Null =>
  val count = (i: Int32, total: Int32): Int32 =>
    return if i == 0 then total else count(i - 1, total + step)
  print(count(1000, 0))
  return null
go(3)
"#);
    let count = ir_function(&ir, "count");
    assert!(!count.contains("lin_closure_alloc") && !count.contains("lin_alloc"), "the loop allocates:\n{count}");
}

// A closure nested in a local function captures that function like any other binding.
#[test]
fn test_a_closure_nested_in_a_local_function_captures_it() {
    let src = r##"import { print } from "std/io"
import { async, await } from "std/async"

type Step = (Int32) => Null

val call = (k: Int32, f: Step): Null => f(k)

val mutual = (base: Int32): Null =>
  var n: Int32 = base
  val ping = (k: Int32): Null =>
    n = n + k
    if k > 0 then
      val next = (): Null =>
        call(k - 1, pong)
        call(0, ping)
        return null
      val fs = [next]
      fs[0]()
    return null
  val pong = (k: Int32): Null =>
    n = n + k * 100
    if k > 0 then
      val next = (): Null =>
        call(k - 1, ping)
        call(0, pong)
        return null
      val fs = [next]
      fs[0]()
    return null
  ping(3)
  print(n)
  return null

val deferred = (tag: String): Null =>
  val make = (k: Int32): (() => Null) =>
    val again = (j: Int32): Null =>
      print("${tag}${k}${j}")
      if j > 0 then
        val later = (): Null => call(j - 1, again)
        later()
      return null
    return () => again(k)
  val a = make(1)
  val b = make(2)
  b()
  a()
  return null

val threaded = (base: Int32): Null =>
  val sum = (k: Int32): Int32 =>
    if k == 0 then return base
    val p = async(() => sum(k - 1))
    val r = p.await()
    if r is Int32 then return r + k
    return 0
  print(sum(2))
  return null

mutual(1)
deferred("d")
threaded(10)
"##;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, ["205", "d22", "d21", "d20", "d11", "d10", "13"]);
    }
}

const BOXED_FALLBACK_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map } from "std/iter"

type Row = { "id": Int32, "name": String }

val add = (x: Int64, y: Int64 = 10i64): Int64 => x + y
val wide = (x: AnyVal): Int64 => 7i64
val opaque: Function = add
val fs: ((Int64) => Int64)[] = [wide, (x: Int64): Int64 => x + 1i64]
val named: ((String) => String)[] = [(x: AnyVal): String => "any ${toString(x)}"]
val anyRow = (x: AnyVal): Row => { "id": 3, "name": "row" }
val rows: ((Int32) => Row)[] = [anyRow]

val call = (f: Function): Int64 => f(1i64)

var total = 0i64
range(0, 12).for(i =>
  fs.for(f => total = total + f(2i64))
  total = total + call(opaque)
  named.for(f => total = total + if f("a${toString(i)}") == "any a0" then 1i64 else 0i64)
  rows.for(f => total = total + if f(i)["name"] == "row" then 1i64 else 0i64)
)
print(toString(total))
"#;

#[test]
fn test_a_typed_closure_call_of_a_differently_typed_closure_takes_the_boxed_path() {
    // 12 turns of (7 + 3) + 11 + 1, and one "any a0".
    assert!(build_ir(BOXED_FALLBACK_SRC).contains("__cls_boxed_"), "the boxed path should be out of line");
    assert_eq!(run(BOXED_FALLBACK_SRC), vec!["265"]);
    if let Some(out) = run_asan_case(BOXED_FALLBACK_SRC, true, true) {
        assert_eq!(out, ["265"]);
    }
}

#[test]
fn test_an_inlined_body_returns_its_own_union_typed_var() {
    let source = r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { length } from "std/array"
val n = length([1, 2, 3])
range(0, 2).for(k =>
  val y = ((m: Int32): String | Null =>
    var s: String | Null = null
    range(0, m).for(i => s = "heap${i}${k}")
    return s)(n)
  print("${y}")
)
"#;
    let expected = vec!["heap20", "heap21"];
    assert_eq!(run(source), expected);
    if let Some(out) = run_asan_case(source, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_an_inlined_body_in_a_functions_entry_block_frees_its_var_once() {
    let source = r#"import { print } from "std/io"
import { range, for } from "std/iter"

val last = (m: Int32): String | Null =>
  val y = ((n: Int32): String | Null =>
    var s: String | Null = null
    range(0, n).for(i => s = "heap${i}")
    return s)(m)
  return y

print("${last(3)} ${last(2)}")
"#;
    let expected = vec!["heap2 heap1"];
    assert_eq!(run(source), expected);
    if let Some(out) = run_asan_case(source, true, true) {
        assert_eq!(out, expected);
    }
}

const INLINED_SEARCHES: &str = r#"import { print } from "std/io"
import { toString, join } from "std/string"
import { range, for, map, findMap, tryMap } from "std/iter"
import { findLast, push, length } from "std/array"
import { fromJson } from "std/json"

type Leg = { "from": String, "minutes": Int32 }
type Missing = { "type": "error", "message": String }

val legs: Leg[] = [{ "from": "a", "minutes": 3 }, { "from": "b", "minutes": 5 }, { "from": "c", "minutes": 7 }]
val names: String[] = ["a", "b", "c"]

val departure = (walk: Leg[]): Int32 | Null =>
  var walked = 0
  return walk.findMap(leg =>
    walked = walked + leg["minutes"]
    if walked < 8 then return null
    return walked
  )

print("${departure(legs)} ${departure([])}")

val label = (n: Int32): String | Int32 =>
  return range(0, n).map(i => i).findMap((i, at) =>
    if i < 2 then return null
    return if at > 2 then "late" else i
  ) ?? "none"

print("${label(2)} ${label(3)}")

var seen: String[] = []
val last = legs.findLast((leg, i) =>
  seen.push("${leg["from"]}${i}")
  return leg["minutes"] < 6
)
print("${if last != null then last["from"] else "none"} ${seen.join(",")}")
print(toString(names.findLast(n => n == "z")))

var calls = 0
val doubled = legs.tryMap(leg =>
  calls = calls + 1
  return leg["minutes"] * 2
)
print("${doubled} ${calls}")

val checked = (limit: Int32): Int32[] | Missing =>
  var tried = 0
  val out = legs.tryMap(leg =>
    tried = tried + 1
    if leg["minutes"] > limit then return { "type": "error", "message": "${leg["from"]} after ${tried}" }
    return leg["minutes"]
  )
  return out

print("${checked(4)} ${checked(9)}")

val nested = names.findMap(outer =>
  var tries = 0
  return names.findMap(inner =>
    tries = tries + 1
    return if "${outer}${inner}" == "bc" then "${outer}${inner}${tries}" else null
  )
)
print("${nested}")

val raw: AnyVal = [{ "from": "x", "minutes": 1 }, { "from": "y", "minutes": 2 }]
val tagged = Leg[].fromJson(raw)
if tagged is Leg[] then
  print("${tagged.findMap(l => if l["minutes"] > 1 then l["from"] else null)} ${tagged.findLast(l => true)}")
"#;

#[test]
fn test_searches_with_a_lambda_at_the_call_behave_as_the_library_functions() {
    let expected = vec![
        "8 null",
        "none 2",
        "b a0,b1,c2",
        "null",
        "[6, 10, 14] 3",
        r#"{"type": "error", "message": "b after 2"} [3, 5, 7]"#,
        "bc3",
        r#"y {"from": "y", "minutes": 2}"#,
    ];
    assert_eq!(run(INLINED_SEARCHES), expected);
    if let Some(out) = run_asan_case(INLINED_SEARCHES, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_a_search_of_a_reversed_list_reads_it_backwards() {
    let source = r#"import { print } from "std/io"
import { toString, join } from "std/string"
import { findMap, find, some, every, while } from "std/iter"
import { reverse, push, findIndex, length } from "std/array"

type R = { "n": Int32, "name": String }

val numbers: Int32[] = [1, 2, 3, 4]
val names: String[] = ["a", "b", "c"]
val rows: R[] = [{ "n": 1, "name": "x" }, { "n": 2, "name": "y" }, { "n": 3, "name": "z" }]

val run = (): Null =>
  var seen = ""
  val found = rows.reverse().findMap((r, i) =>
    seen = "${seen}${r["name"]}${i}"
    return if r["n"] < 3 then "${r["name"]}@${i}" else null
  )
  print("${found} ${seen}")
  print("${numbers.reverse().find(n => n < 3)} ${names.reverse().find(n => n != "c")} ${rows.reverse().find(r => r["n"] > 1)}")
  print("${numbers.reverse().some(n => n == 4)} ${numbers.reverse().every(n => n > 1)} ${numbers.reverse().findIndex(n => n == 3)}")

  // A callback that writes the list sees the copy made before the walk.
  val grown: Int32[] = [1, 2]
  var walked = ""
  val none = grown.reverse().findMap(n =>
    walked = "${walked}${n}"
    grown[0] = 9
    grown.push(n)
    return null
  )
  print("${none} ${walked} ${grown}")
  print("${numbers} ${numbers.reverse().findMap(n => null)}")
  return null

run()
"#;
    let expected = vec!["y@1 z0y1", "2 b {\"n\": 3, \"name\": \"z\"}", "true false 1", "null 21 [9, 2, 2, 1]", "[1, 2, 3, 4] null"];
    assert_eq!(run(source), expected);
    if let Some(out) = run_asan_case(source, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_a_search_of_a_reversed_record_or_string_list_makes_no_copy() {
    let source = r#"import { print } from "std/io"
import { toString } from "std/string"
import { find, some, every } from "std/iter"
import { reverse, findIndex } from "std/array"

type P = { "n": Int32 }

val records = (ps: P[], n: Int32): Null =>
  print(toString(ps.reverse().find(p => p["n"] == n)))
  print(toString(ps.reverse().some(p => p["n"] == n)))
  print(toString(ps.reverse().every(p => p["n"] != n)))
  print(toString(ps.reverse().findIndex(p => p["n"] == n)))

val strings = (ss: String[], want: String): Null =>
  print(toString(ss.reverse().find(s => s == want)))
  print(toString(ss.reverse().some(s => s == want)))
  print(toString(ss.reverse().every(s => s != want)))

records([{ "n": 1 }, { "n": 2 }, { "n": 3 }], 3)
strings(["a", "b"], "a")
"#;
    let expected = vec!["{\"n\": 3}", "true", "false", "0", "a", "true", "false"];
    assert_eq!(run(source), expected);
    let ir = build_ir(source);
    // The closure entry points of `reverse` itself only forward to it.
    let copies: Vec<&str> = ir
        .lines()
        .filter(|l| l.contains("call ptr @\"reverse$") && !l.contains("%tfwd") && !l.contains("%wfwd"))
        .collect();
    assert!(copies.is_empty(), "{copies:?}");
}

const LOCAL_CLOSURE_SHAPES: &str = r#"
import { print } from "std/io"
import { range, for, map, reduce, while } from "std/iter"
import { push, length } from "std/array"
import { async, await } from "std/async"
import { toString } from "std/string"

type Ops = { "f": (Int32) => Int32 }

val apply = (f: (Int32) => Int32, v: Int32): Int32 => f(v)
val applyWide = (f: (Int32) => Int32 | String, v: Int32): Int32 | String => f(v)

val shapes = (n: Int32): Int32 =>
  val add = (v: Int32): Int32 => v + n
  val same = add
  val ops: Ops = { "f": add }
  val list: ((Int32) => Int32)[] = [add, same]
  val outer = (v: Int32): Int32 => add(v) * 2
  print("${add(1)} ${same(2)} ${apply(add, 3)} ${ops["f"](4)} ${list[0](5)} ${list[1](6)} ${outer(7)}")
  print("${range(0, 5).map(add)} ${applyWide(add, 8)}")
  val wide: (Int32) => Int32 | String = add
  return range(0, 100).reduce(0, (t, i) => t + add(i) + outer(i)) + (if wide(1) is Int32 then 1 else 0)

val maker = (n: Int32): (Int32) => Int32 =>
  val add = (v: Int32): Int32 => v - n
  return add

val scalars = (n: Int32): String =>
  val flag = (v: Int32): Boolean => v > n
  val half = (v: Float64): Float64 => v / 2.0 + n
  val step: Float32 = 1.5
  val narrow = (v: Float32): Float32 => v + step + step
  val long = (v: Int64): Int64 => v * 1000000007 + n
  val small = (v: UInt8): UInt8 => v + 1
  val nothing = (): Int32 | Null => if n > 0 then n else null
  val either = (): Int32 | String => if n > 100 then n else "low"
  val small8: UInt8 = 200
  return "${flag(1)} ${flag(9)} ${half(3.0)} ${narrow(2.25)} ${long(12345678)} ${small(small8)} ${nothing()} ${either()}"

val early = (xs: Int32[]): Int32 =>
  var seen = 0
  val find = (wanted: Int32): Int32 =>
    var i = 0
    while(() =>
      if i >= xs.length() || xs[i] == wanted then return false
      i = i + 1
      return true
    )
    seen = seen + 1
    if i == xs.length() then return -1
    return i
  val a = find(2)
  val b = find(9)
  return a * 100 + b + seen

val recursive = (n: Int32): String =>
  val count = (v: Int32, acc: Int32): Int32 => if v == 0 then acc + n else count(v - 1, acc + 1)
  val even = (v: Int32): Boolean => if v == 0 then n > 0 else odd(v - 1)
  val odd = (v: Int32): Boolean => if v == 0 then n < 0 else even(v - 1)
  return "${count(100000, 0)} ${even(10)} ${odd(10)}"

val partial = (n: Int32): Int32 =>
  val add3 = (a: Int32, b: Int32, c: Int32): Int32 => a * 100 + b * 10 + c + n
  val one = add3(1,)
  val two = one(2,)
  return two(3) + one(4, 5)

val defaults = (n: Int32): Int32 =>
  val add = (a: Int32, b: Int32 = 10): Int32 => a + b + n
  val f = add
  return add(1) * 10000 + add(1, 2) * 100 + f(3)

val oneVar = (n: Int32): Int32 =>
  val add = (v: Int32): Int32 => v + n
  val mul = (v: Int32): Int32 => v * n
  val anon: (Int32) => Int32 = (v) => v - n
  var total = 0
  var f = add
  range(0, 9).for(i =>
    total = total + f(i)
    f = if i % 3 == 0 then mul else if i % 3 == 1 then anon else add
  )
  return total

val inAsync = (n: Int32): Int32 =>
  val add = (v: Int32): Int32 => v + n
  val job = async(() => add(1))
  val direct: () => Int32 = () => add(2)
  val other = async(direct)
  val a = await(job)
  val b = await(other)
  return (if a is Int32 then a else 0) * 100 + (if b is Int32 then b else 0)

print("${shapes(3)}")
print("${apply(maker(2), 50)}")
print(scalars(4))
print("${early([1, 2, 3])}")
print(recursive(2))
print("${partial(1)}")
print("${defaults(1)}")
print("${oneVar(3)}")
print("${inAsync(5)}")
"#;

// A local function that captures returns its scalar unboxed, however it comes to be called.
#[test]
fn test_local_closure_scalar_returns_through_every_caller() {
    assert_eq!(run(LOCAL_CLOSURE_SHAPES), vec![r#"4 5 6 7 8 9 20"#, r#"[3, 4, 5, 6, 7] 11"#, r#"15751"#, r#"48"#, r#"false true 5.5 5.25 12345678086419750 201 4 low"#, r#"101"#, r#"100002 true false"#, r#"270"#, r#"120414"#, r#"60"#, r#"607"#]);
}

#[test]
fn test_local_closure_fault_in_a_scalar_return() {
    let source = r#"
import { print } from "std/io"

val read = (xs: Int32[]): Int32 =>
  val at = (i: Int32): Int32 => xs[i]
  return at(1) + at(7)

print("${read([1, 2])}")
"#;
    assert!(run_expecting_fault(source).contains("array index 7 out of bounds (len 2)"));
}

#[test]
fn test_local_closure_scalar_return_is_not_boxed() {
    let ir = build_ir(
        r#"
import { print } from "std/io"

val sum = (n: Int32): Int32 =>
  val add = (v: Int32): Int32 => v + n
  val again = add
  return add(1) + again(2)

print("${sum(3)}")
"#,
    );
    let body = ir_function(&ir, "add");
    assert!(body.contains("ret i32"), "{body}");
    assert!(!body.contains("lin_box_int32"), "{body}");
}

const RECURSIVE_CLOSURE_SHAPES: &str = r#"
import { print } from "std/io"
import { range, map, for } from "std/iter"
import { async, await } from "std/async"
import { push } from "std/array"

type Fn = (Int32) => Int32

val apply = (f: Fn, x: Int32): Int32 => f(x)

val shapes = (step: Int32): Null =>
  val seen: Int32[] = []
  val count = (n: Int32): Int32 =>
    if n <= 0 then return 0
    seen.push(n)
    return count(n - 1) + step
  print("${count(4)} ${seen}")

  val alias = count
  print("${alias(3)} ${apply(count, 2)} ${[1, 2, 3].map(count)}")

  val self = (n: Int32): Int32 =>
    if n <= 0 then return step
    val me = self
    return apply(me, n - 1) + [n - 1].map(self)[0]
  print("${self(3)}")

  val even = (n: Int32): Boolean =>
    if n == 0 then return step > 0
    return odd(n - 1)
  val odd = (n: Int32): Boolean =>
    if n == 0 then return step <= 0
    return even(n - 1)
  print("${even(10)} ${odd(10)} ${even(100001)}")

  val ping = (n: Int32): Int32 =>
    if n <= 0 then return step
    return pong(n - 1) + 1
  val pong = (n: Int32): Int32 =>
    if n <= 0 then return -step
    val back = ping
    return apply(back, n - 1) * 2
  print("${ping(9)} ${apply(pong, 6)}")

  val sum = (n: Int32, acc: Int32 = step): Int32 =>
    if n <= 0 then return acc
    return sum(n - 1, acc + n)
  val deep = (n: Int32, by: Int32 = step): Int32 =>
    if n <= 0 then return 0
    return deep(n - 1) + by
  print("${sum(5)} ${sum(5, 100)} ${deep(5)} ${deep(5, 10)} ${[1, 2].map(deep)}")

  val base: Float32 = 1.5
  val one: Float32 = 1.0
  val half = (n: Int32): Float32 =>
    if n <= 0 then return base
    return half(n - 1) + one
  val wide = (n: Int32): Int64 =>
    if n <= 0 then return step
    return wide(n - 1) * 100
  val small = (n: Int32): UInt8 =>
    if n <= 0 then return 200
    return small(n - 1)
  print("${half(3)} ${wide(6)} ${small(3)}")

  val maybe = (n: Int32): Int32 | Null =>
    if n <= 0 then return null
    if n == 1 then return step
    return maybe(n - 2)
  val either = (n: Int32): Int32 | String =>
    if n <= 0 then return "zero ${step}"
    if n == 1 then return step
    return either(n - 2)
  print("${maybe(4)} ${maybe(5)} ${either(4)} ${either(5)}")

  val inAsync = async(() =>
    val down = (n: Int32): Int32 =>
      if n <= 0 then return step
      return down(n - 1) + 1
    return down(50) + apply(down, 1)
  )
  print("${await(inAsync)}")

  val far = (n: Int32): Int32 =>
    if n == 0 then return step
    return (far(n - 1) + 1) % 1000003
  print("${far(100000)}")

shapes(2)
shapes(7)
"#;

#[test]
fn test_recursive_local_closure_scalar_returns() {
    assert_eq!(run(RECURSIVE_CLOSURE_SHAPES), vec![r#"8 [4, 3, 2, 1]"#, r#"6 4 [2, 4, 6]"#, r#"16"#, r#"true false false"#, r#"-1 -2"#, r#"17 115 10 18 [0, 3]"#, r#"4.5 2000000000000 200"#, r#"null 2 zero 2 2"#, r#"55"#, r#"100002"#, r#"28 [4, 3, 2, 1]"#, r#"21 14 [7, 14, 21]"#, r#"56"#, r#"true false false"#, r#"-81 -42"#, r#"22 115 35 38 [0, 8]"#, r#"4.5 7000000000000 200"#, r#"null 7 zero 7 7"#, r#"65"#, r#"100007"#]);
}

#[test]
fn test_recursive_local_closure_scalar_returns_are_not_boxed() {
    let ir = build_ir(RECURSIVE_CLOSURE_SHAPES);
    for (name, ret) in [("count", "i32"), ("even", "i1"), ("odd", "i1"), ("ping", "i32"), ("sum", "i32"), ("wide", "i64"), ("far", "i32")] {
        let body = ir_function(&ir, name);
        assert!(body.contains(&format!("ret {ret}")), "{body}");
        assert!(!body.contains("lin_box_"), "{body}");
    }
}

#[test]
fn test_recursive_local_closure_fault_in_a_scalar_return() {
    let source = r#"
import { print } from "std/io"

val read = (xs: Int32[]): Int32 =>
  val at = (i: Int32): Int32 =>
    if i > 4 then return xs[i]
    return at(i + 1) + 1
  return at(0)

print("${read([1, 2])}")
"#;
    assert!(run_expecting_fault(source).contains("array index 5 out of bounds (len 2)"));
}

const RECURSIVE_CALLBACK_SHAPES: &str = r#"
import { print } from "std/io"
import { range, for, map, filter, reduce, while, some, every, find } from "std/iter"
import { push, length } from "std/array"
import { async, await } from "std/async"

type Fn = (Int32) => Int32

val apply = (f: Fn, x: Int32): Int32 => f(x)

val positions = (step: Int32): Null =>
  val log: Int32[] = []
  val last = (n: Int32): Null =>
    log.push(n)
    range(0, n).for(i => last(i))
  last(3)
  print("${log}")

  val arms = (n: Int32): Int32 =>
    var t = step
    range(0, n).for(i =>
      if i % 2 == 0 then
        t = t + arms(i)
      else
        match i
          is 1 => t = t + arms(1 - 1)
          else => t = t + arms(i - 1)
    )
    return t
  print("${arms(6)}")

  val others = (n: Int32): Int32 =>
    val doubled = range(0, n).map(i => others(i))
    val kept = range(0, n).filter(i => others(i) > 0)
    val total = range(0, n).reduce(0, (a: Int32, i: Int32) => a + others(i))
    val any = range(0, n).some(i => others(i) > 100)
    val all = range(0, n).every(i => others(i) > 0)
    val first = doubled.find(v => v == others(0))
    return total + kept.reduce(0, (a: Int32, i: Int32) => a + i) + (if any then 1 else 0) + (if all then 1 else 0) + (first ?? step)
  print("${others(5)}")

  val condition = (n: Int32): Int32 =>
    var i = 0
    var t = 1
    while(() =>
      if i >= n || condition(i) > 1000000 then return false
      i = i + 1
      t = t + condition(i - 1)
      return true
    )
    return t % 1000 + step
  print("${condition(5)}")

  val early = (n: Int32): Int32 =>
    var t = 0
    range(0, n).for(i =>
      if i > 2 then return null
      t = t + early(i)
    )
    val m = range(0, n).map((i: Int32): Int32 =>
      if i == 0 then return early(0)
      return early(i - 1)
    )
    return t + m.reduce(1, (a: Int32, b: Int32) => a + b)
  print("${early(4)}")

val locals = (step: Int32): Null =>
  val own = (n: Int32): Int32 =>
    var mine = n * 10
    var seen = 0
    range(0, n).for(i =>
      val below = own(i)
      seen = seen + 1
      mine = mine + below + seen
    )
    val read = () => mine + seen
    return read() + step
  print("${own(5)}")

  val held: (() => Int32)[] = []
  val kept = (n: Int32): Int32 =>
    var v = n
    range(0, n).for(i =>
      v = v + kept(i)
    )
    held.push(() => v)
    return v
  print("${kept(4)} ${held.map(f => f())}")

  val waits = (n: Int32): Int32 =>
    var v = n
    range(0, n).for(i =>
      v = v + waits(i)
    )
    val got = v
    val r = await(async(() => got + step))
    return if r is Int32 then r else 0
  print("${waits(4)}")

val values = (step: Int32): Null =>
  val self = (n: Int32): Int32 =>
    var t = step
    val stored: Fn[] = []
    range(0, n).for(i =>
      val me = self
      stored.push(me)
      t = t + apply(self, i) + stored[i](i) + [i].map(self)[0]
    )
    return t
  print("${self(3)}")

  val given = (n: Int32): Fn =>
    var out: Fn = (x) => x + step
    range(0, n).for(i =>
      val inner = given(i)
      val before = out
      out = (x) => inner(before(x))
    )
    return out
  print("${given(3)(1)}")

  val shadow = (n: Int32): Int32 =>
    var t = 0
    range(0, n).for(i =>
      val shadow = (x: Int32): Int32 => x + step
      t = t + shadow(i)
    )
    range(0, n).map(shadow => shadow * 2).for(v => t = t + v)
    return if n == 0 then t else t + shadow(n - 1)
  print("${shadow(4)}")

  val dflt = (n: Int32, acc: Int32 = step): Int32 =>
    var t = acc
    range(0, n).for(i =>
      t = t + dflt(i) + dflt(i, 1)
    )
    return t
  print("${dflt(4)} ${dflt(3, 100)}")

  val even = (n: Int32): Boolean =>
    var r = true
    range(0, n).for(i =>
      r = !odd(i)
    )
    return r
  val odd = (n: Int32): Boolean =>
    var r = false
    range(0, n).for(i =>
      val e = even
      r = !e(i)
    )
    return r
  print("${even(4)} ${odd(5)} ${even(step)}")

val count = <T>(xs: T[], depth: Int32): Int32 =>
  val go = (n: Int32): Int32 =>
    var t = xs.length()
    range(0, n).for(i => t = t + go(i))
    return t
  return go(depth)

val deep = (step: Int32): Null =>
  val down = (n: Int32): Int32 =>
    var t = 0
    var i = 0
    while(() =>
      if i == 1 then return false
      if n > 0 then
        t = down(n - 1) + step
      i = i + 1
      return true
    )
    return t % 1000003
  print("${down(100000)}")

positions(2)
positions(5)
locals(1)
locals(3)
values(1)
values(4)
print("${count([1, 2], 4)} ${count(["a"], 5)}")
deep(3)
"#;

#[test]
fn test_recursive_local_function_named_in_its_callbacks() {
    assert_eq!(run(RECURSIVE_CALLBACK_SHAPES), vec![r#"[3, 0, 1, 0, 2, 0, 1, 0]"#, r#"54"#, r#"138"#, r#"96"#, r#"24"#, r#"[3, 0, 1, 0, 2, 0, 1, 0]"#, r#"135"#, r#"235"#, r#"192"#, r#"24"#, r#"430"#, r#"15 [0, 0, 1, 0, 0, 1, 3, 0, 0, 1, 0, 0, 1, 3, 7, 15]"#, r#"31"#, r#"494"#, r#"15 [0, 0, 1, 0, 0, 1, 3, 0, 0, 1, 0, 0, 1, 3, 7, 15]"#, r#"63"#, r#"64"#, r#"9"#, r#"40"#, r#"81 126"#, r#"true false true"#, r#"256"#, r#"33"#, r#"70"#, r#"204 165"#, r#"true false true"#, r#"32 32"#, r#"300000"#]);
}

#[test]
fn test_recursive_local_function_callbacks_are_inlined() {
    let ir = build_ir(
        r#"
import { print } from "std/io"
import { while } from "std/iter"

val solve = (n: Int32): Int32 =>
  val place = (row: Int32): Int32 =>
    if row == n then return 1
    var found = 0
    var col = 0
    while(() =>
      if col == n then return false
      found = found + place(row + 1)
      col = col + 1
      return true
    )
    return found
  return place(0)

print("${solve(3)}")
"#,
    );
    let body = ir_function(&ir, "place");
    assert!(body.contains("call i32 @place("), "{body}");
    assert!(!body.contains("lin_cell_alloc") && !body.contains("lin_alloc"), "{body}");
}

#[test]
fn test_recursive_local_function_fault_in_a_callback() {
    let source = r#"
import { print } from "std/io"
import { range, for } from "std/iter"
import { async, await } from "std/async"
import { push, length } from "std/array"

val run = (step: Int32): Int32 =>
  val walk = (n: Int32): Int32 =>
    var seen: String[] = []
    var total = 0
    range(0, 2).for(i =>
      seen.push("held ${n} ${i}")
      if n > 0 then
        total = total + walk(n - 1)
      else
        total = seen[step].length()
    )
    return total
  return walk(3)

print("${await(async(() => run(9)))}")
print("${run(9)}")
"#;
    assert!(run_expecting_fault(source).contains("array index 9 out of bounds"));
}

const SPLICED_HELPER_SHAPES: &str = r#"
import { print } from "std/io"
import { range, for, map, filter, reduce, while, some, every, find, flatMap } from "std/iter"
import { push, pop, length } from "std/array"
import { async, await } from "std/async"

type Point = { "x": Int32, "name": String }
type Fn = (Int32) => Int32

val order = (step: Int32): Null =>
  val log: String[] = []
  val note = (s: String): String =>
    log.push(s)
    return s
  val join = (a: String, b: String): String => "${a}+${b}"
  print("${join(note("a${step}"), note("b"))} ${join(join(note("c"), note("d")), note("e"))} ${log}")

val owned = (step: Int32): Null =>
  var words = "w${step}"
  var list = ["l${step}"]
  val swap = (old: String): String =>
    words = "new${step}"
    return "${old} ${words}"
  val replace = (old: String[]): Int32 =>
    list = ["n1", "n2"]
    return old.length() * 10 + list.length()
  val read = (): String => words
  val keep: String[] = []
  keep.push(swap(words))
  keep.push(read())
  print("${keep} ${replace(list)} ${list}")

val captured = (step: Int32): Null =>
  val held: (() => Int32)[] = []
  val hold = (v: Int32): Null =>
    held.push(() => v + step)
  range(0, 3).for(i => hold(i))
  hold(10)
  print("${held.map(f => f())}")

val returns = (step: Int32): Null =>
  val xs = [1, 2, 3, 4, 5]
  val firstOver = (limit: Int32): Int32 =>
    var found = 0
    xs.for(x =>
      if found == 0 && x > limit then
        found = x
    )
    if found > 0 then return found + step
    return -1
  val early = (n: Int32): String =>
    if n > 2 then return "big ${n}"
    val label = "small ${n}"
    return label
  val either = (n: Int32): Int32 | String =>
    if n == 0 then return "zero"
    return n * step
  val maybe = (n: Int32): String | Null =>
    if n == 0 then return null
    return "m${n}"
  val point = (n: Int32): Point =>
    return { "x": n + step, "name": "p${n}" }
  val nothing = (n: Int32): Null =>
    if n > 1 then return null
    print("low ${n}")
  val p = point(1)
  val q = point(2)
  print("${firstOver(2)} ${firstOver(9)} ${early(1)} ${early(3)} ${either(0)} ${either(4)}")
  print("${maybe(0)} ${maybe(2)} ${p["x"] + q["x"]} ${p["name"]}${q["name"]}")
  nothing(1)
  nothing(2)

val records = (step: Int32): Null =>
  val p: Point = { "x": step, "name": "r${step}" }
  val bump = (target: Point, by: Int32): Null =>
    target["x"] = target["x"] + by
  val list: Point[] = [{ "x": 1, "name": "one${step}" }, { "x": 2, "name": "two" }]
  val touch = (i: Int32): String =>
    val item = list[i]
    list[i] = { "x": 100, "name": "gone" }
    return "${item["name"]} ${item["x"]}"
  bump(p, 2)
  bump(p, 3)
  print("${p["x"]} ${touch(0)} ${touch(1)} ${list[0]["name"]}")

val widths = (step: Int32): Null =>
  val wide = (n: Int64): Int64 => n * 1000000000
  val frac = (n: Float64): Float64 => n / 4.0
  val byte: UInt8 = 200
  val pass = (b: UInt8): UInt8 => b
  val big: Int64 = 5
  print("${wide(big)} ${wide(step)} ${frac(step)} ${pass(byte)}")

val nested = (step: Int32): Null =>
  var total = 0
  val add = (n: Int32): Null =>
    total = total + n
  val twice = (n: Int32): Null =>
    add(n)
    add(n * step)
  val thrice = (n: Int32): Null =>
    twice(n)
    add(n)
  range(0, 5).for(i => thrice(i))
  twice(100)
  var i = 0
  val more = (): Boolean =>
    i = i + 1
    return i < 4
  while(() => more())
  val positive = (n: Int32): Boolean => n > step
  print("${total} ${i} ${[1, 5, 9].filter(x => positive(x))} ${[1, 5].some(x => positive(x))} ${[1, 5].every(x => positive(x))} ${[1, 5, 9].find(x => positive(x))} ${range(0, 4).reduce(0, (a: Int32, b: Int32) => a + (if positive(b) then b else 0))}")

val tails = (n: Int32, acc: Int32): Int32 =>
  if n == 0 then return acc
  val back = (m: Int32): Int32 => tails(m - 1, acc + m)
  val loop = (m: Int32): Int32 => back(m)
  return loop(n)

val notTail = (n: Int32): Int32 =>
  if n <= 0 then return 0
  var t = 0
  val self = (m: Int32): Null =>
    t = t + notTail(m)
  self(n - 1)
  self(n - 2)
  return t + 1

val valueUses = (step: Int32): Null =>
  val a = (n: Int32): Int32 => n + step
  val b = (n: Int32): Int32 => n * step
  val c = (n: Int32): Int32 => n - step
  val d = (n: Int32): Int32 => n + 1
  val alias = a
  val box = { "f": b }
  val later = () => c(10)
  print("${alias(1)} ${a(1)} ${box["f"](3)} ${b(3)} ${later()} ${c(1)} ${await(async(() => d(step)))} ${[1, 2].map(d)}")

val generic = <T>(xs: T[], step: Int32): Null =>
  val seen: T[] = []
  val keep = (i: Int32): T =>
    seen.push(xs[i])
    return xs[i]
  val last = keep(1)
  print("${keep(0)} ${last} ${seen}")

val chains = (step: Int32): Null =>
  val scale = (x: Int32): Int32 => x * step
  val keep = (x: Int32): Boolean => x % 2 == 0
  var seen = 0
  val see = (x: Int32): Null =>
    seen = seen + x
  val list: Point[] = [{ "x": 1, "name": "a" }, { "x": 2, "name": "b" }]
  val label = (p: Point): String => "${p["name"]}${p["x"] + step}"
  range(0, 6).map(x => scale(x)).filter(x => keep(x)).for(x => see(x))
  [1, 2].flatMap(x => [scale(x), x]).for(x => see(x))
  range(0, 3).for(i =>
    range(0, i).for(j => see(scale(j)))
  )
  var count = 0
  val tick = (): Int32 =>
    var local = count
    val bump = () => local = local + 1
    bump()
    bump()
    count = local
    return local
  val ticks = range(0, 3).map(_ => tick())
  print("${seen} ${list.map(p => label(p))} ${ticks} ${count}")

order(1)
owned(2)
captured(3)
returns(4)
records(5)
widths(6)
nested(3)
print("${tails(10, 0)} ${notTail(10)}")
valueUses(7)
chains(1)
chains(4)
generic([1, 2], 1)
generic(["a${tails(1, 0)}", "b"], 1)
"#;

#[test]
fn test_spliced_local_helpers() {
    assert_eq!(run(SPLICED_HELPER_SHAPES), vec![r#"a1+b c+d+e ["a1", "b", "c", "d", "e"]"#, r#"["w2 new2", "new2"] 12 ["n1", "n2"]"#, r#"[3, 4, 5, 13]"#, r#"7 -1 small 1 big 3 zero 16"#, r#"null m2 11 p1p2"#, r#"low 1"#, r#"10 one5 1 two 2 gone"#, r#"5000000000 6000000000 1.5 200"#, r#"450 4 [5, 9] true false 5 0"#, r#"55 143"#, r#"8 8 21 21 3 -6 8 [2, 3]"#, r#"13 ["a2", "b3"] [2, 4, 6] 6"#, r#"79 ["a5", "b6"] [2, 4, 6] 6"#, r#"1 2 [2, 1]"#, r#"a1 b ["b", "a1"]"#]);
}

#[test]
fn test_helper_only_ever_called_is_not_built() {
    let ir = build_ir(
        r#"
import { print } from "std/io"
import { range, for, while } from "std/iter"

val run = (n: Int32): Int32 =>
  var total = 0
  var i = 0
  val add = (v: Int32): Null =>
    total = total + v
  val step = (): Boolean =>
    i = i + 1
    return i < n
  val both = (v: Int32): Null =>
    add(v)
    add(v)
  range(0, n).for(v => both(v))
  while(() => step())
  return total + i

print("${run(10)}")
"#,
    );
    let body = ir_function(&ir, "run");
    assert!(!body.contains("lin_alloc") && !body.contains("lin_cell_alloc") && !body.contains("@add("), "{body}");
    assert!(!ir.contains("@add(") && !ir.contains("@step(") && !ir.contains("@both("), "{ir}");
}

#[test]
fn test_fault_in_a_spliced_helper() {
    let source = r#"
import { print } from "std/io"
import { range, for } from "std/iter"
import { async, await } from "std/async"
import { push } from "std/array"

val run = (limit: Int32): Int32 =>
  val xs = [1, 2, 3]
  var held: String[] = []
  var total = 0
  val add = (i: Int32): Null =>
    var label = "item ${i}"
    held.push(label)
    total = total + xs[i]
  range(0, limit).for(i => add(i))
  return total

print("${await(async(() => run(5)))}")
print("${run(5)}")
"#;
    assert!(run_expecting_fault(source).contains("array index 3 out of bounds (len 3)"));
}

#[test]
fn test_unread_nullable_rename_of_a_record_is_not_a_use_of_it() {
    let out = run(
        r#"
import { print } from "std/io"

type P = { "x": Int32, "name": String }

val once = (i: Int32): Int32 =>
  val v0: P | Null = { "x": i, "name": "q" }
  val v1: P | Null = v0
  return i

print(once(2))
"#,
    );
    assert_eq!(out, vec!["2"]);
}

#[test]
fn test_debug_build_keeps_a_helper_as_its_own_function() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src = ws.join(format!("target/lin_test_dbg_{}.lin", id));
    let bin = ws.join(format!("target/lin_test_dbg_{}", id));
    let ll = ws.join(format!("target/lin_test_dbg_{}.ll", id));
    fs::write(
        &src,
        r#"
import { print } from "std/io"

val run = (n: Int32): Int32 =>
  var total = 0
  val bump = (v: Int32): Null =>
    total = total + v
  bump(n)
  return total

print("${run(3)}")
"#,
    )
    .unwrap();
    let compile = lin_cmd()
        .args(["build", "--debug", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let ir = fs::read_to_string(&ll);
    for path in [&src, &bin, &ll] {
        let _ = fs::remove_file(path);
    }
    assert!(compile.status.success(), "{}", String::from_utf8_lossy(&compile.stderr));
    let ir = ir.expect("LLVM IR .ll not emitted");
    assert!(ir.contains("DISubprogram(name: \"bump\""), "{ir}");
}

#[test]
fn test_releasing_a_function_that_captures_nothing_makes_no_call() {
    let ir = build_ir(r#"import { print } from "std/io"
type Op = { "run": (Int32) => Int32 }
val apply = (op: Op, x: Int32): Int32 => op["run"](x)
print("${apply({ "run": (x) => x + 1 }, 2)}")
"#);
    assert!(ir.contains("clsrel_imm"), "{ir}");
}

/// Every function a program defines is local to its object but `main`, so a helper made for a
/// function's value does not keep it from being inlined.
#[test]
fn test_functions_a_program_defines_are_local_to_its_object() {
    let ws = workspace_root().join("target").join(format!("internal_fns_{}", std::process::id()));
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        ws.join("leaf.lin"),
        "export val add = (a: Int32, b: Int32 = 2): Int32 => a + b\n",
    )
    .unwrap();
    fs::write(
        ws.join("main.lin"),
        r#"import { print } from "std/io"
import { map, reduce, for } from "std/iter"
import { add } from "./leaf"

val once = (x: Int32): Int32 => x * 3
val apply = (f: (Int32) => Int32, x: Int32): Int32 => f(x)
val addTen = add(10, _)
val held: ((Int32) => Int32)[] = [once, addTen]
held.for(f => print(apply(f, 4)))
print([1, 2, 3].map(once).reduce(0, add))
val byDefault = add
print(byDefault(5))
"#,
    )
    .unwrap();
    let out = lin_cmd()
        .args(["build", "main.lin", "-o", "main_bin"])
        .env("LIN_EMIT_IR", "1")
        .current_dir(&ws)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ir = fs::read_to_string(ws.join("main_bin.ll")).expect("IR not emitted");
    let exported: Vec<&str> = ir
        .lines()
        .filter(|l| l.starts_with("define ") && !["define internal ", "define private ", "define available_externally "]
            .iter()
            .any(|local| l.starts_with(local)))
        .collect();
    assert!(exported.len() == 1 && exported[0].contains("@main("), "{exported:#?}");
    let run = Command::new(ws.join("main_bin")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "12\n14\n18\n7\n");
    let _ = fs::remove_dir_all(&ws);
}
