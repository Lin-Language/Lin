//! Arrays, iteration, and combinators over arrays.

#[allow(unused_imports)]
use super::*;

// #831: bounds elision derived "this parameter is never negative" from the visible direct calls of a
// function even when its value is passed on, so a call through the value with -1 read `a[-1]` unchecked.
// A function whose value escapes (to another module's higher-order function, or into a record or
// array) has unknown callers.
#[test]
fn test_function_value_passed_on_keeps_its_bounds_checks() {
    let proj = TempProject::new("bounds_escaping_fn", &[(
        "lib.lin",
        "export val callWith = (f: (Int32) => Int32, i: Int32): Int32 => f(i)\n",
    )]);
    let imported = format!(
        r#"import {{ print }} from "std/io"
import {{ length }} from "std/array"
import {{ callWith }} from "{}"
val a: Int32[] = [10, 20, 30]
val get = (i: Int32): Int32 => if i < a.length() then a[i] else 0 - 1
print(get(1))
print(callWith(get, 2))
print(callWith(get, 0 - 1))
"#,
        proj.path("lib")
    );
    let err = run_failing_binary(&imported);
    assert!(err.contains("array index -1 out of bounds"), "{err}");
    assert_eq!(run_failing_binary_stdout(&imported), "20\n30\n");

    let stored = r#"import { print } from "std/io"
import { length } from "std/array"
val a: Int32[] = [10, 20, 30]
val get = (i: Int32): Int32 => if i < a.length() then a[i] else 0 - 1
val box = { "f": get }
val fs = [get]
val callBox = (neg: Int32): Int32 => box["f"](neg)
val callArr = (neg: Int32): Int32 => fs[0](neg)
print(get(1))
print(callBox(2))
print(callArr(0 - 1))
"#;
    let err = run_failing_binary(stored);
    assert!(err.contains("array index -1 out of bounds"), "{err}");
    assert_eq!(run_failing_binary_stdout(stored), "20\n30\n");

    let direct_only = r#"import { print } from "std/io"
import { length } from "std/array"
val a: Int32[] = [10, 20, 30]
val get = (i: Int32): Int32 => if i < a.length() then a[i] else 0 - 1
print(get(1))
print(get(2))
"#;
    assert_eq!(run(direct_only), vec!["20", "30"]);
}

const PUSH_RECORD_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { push, length } from "std/array"
type Tok = { "kind": Int32, "text": String }
val mk = (i: Int32): Tok => { "kind": i % 5, "text": "t${toString(i)}" }
val build = (n: Int32): Tok[] =>
  val toks: Tok[] = []
  range(0, n).for(i => push(toks, mk(i)))
  toks
val usedAfter = (n: Int32): Int32 =>
  val toks: Tok[] = []
  val t = mk(n)
  push(toks, t)
  push(toks, t)
  toks.length() + t["text"].length() + toks[1]["kind"]
val viaLocal = (n: Int32): Int32 =>
  val toks: Tok[] = []
  range(0, n).for(i =>
    val t = mk(i)
    if i % 2 == 0 then push(toks, t) else push(toks, mk(i + 1))
  )
  toks.length() + toks[0]["text"].length()
var total: Int64 = 0
range(0, 600).for(i =>
  val a = build(5)
  total = total + a.length() + a[4]["text"].length() + usedAfter(i) + viaLocal(4)
)
print(toString(total))
print(build(3)[2]["text"])
"#;

#[test]
fn test_push_of_a_last_use_record_into_a_record_array_takes_over_the_reference() {
    let out = run(PUSH_RECORD_SRC);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0], "12490");
    assert_eq!(out[1], "t2");
    let few = leak_counts_with_leak_runtime_env(PUSH_RECORD_SRC, "push_rec_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&PUSH_RECORD_SRC.replace("range(0, 600)", "range(0, 1200)"), "push_rec_b", &[]);
    if let (Some((live_a, _)), Some((live_b, _))) = (few, many) {
        assert_eq!(live_a, live_b, "pushed records leaked per iteration");
    }
}

const CONST_EMPTY_DEFAULT_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
import { push, length } from "std/array"

type Row = { "id": Int64, "tags": String[] | Null }

val rows: Row[] = [{ "id": 1, "tags": null }, { "id": 2, "tags": ["a", "b"] }, { "id": 3, "tags": null }]
var sum: Int64 = 0
range(0, 200).for(i =>
  val r = rows[i % 3]
  val t: String[] = r["tags"] ?? []
  sum = sum + t.length()
)
print(toString(sum))
"#;

#[test]
fn test_empty_array_default_read_only_is_a_shared_constant() {
    assert_eq!(run(CONST_EMPTY_DEFAULT_SRC), vec!["134"]);
    let ws = workspace_root();
    let src = ws.join("target/lin_const_empty_default.lin");
    let bin = ws.join("target/lin_const_empty_default");
    let ll_path = ws.join("target/lin_const_empty_default.ll");
    fs::write(&src, CONST_EMPTY_DEFAULT_SRC).unwrap();
    let out = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ll = fs::read_to_string(&ll_path).unwrap();
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&bin);
    let _ = fs::remove_file(&ll_path);
    assert!(ll.contains("__imm_empty_arr_255"), "the read-only `?? []` default must use the immortal constant");
}

#[test]
fn test_empty_array_default_read_only_allocates_nothing_per_iteration() {
    let few = CONST_EMPTY_DEFAULT_SRC.replace("range(0, 200)", "range(0, 30)");
    let many = CONST_EMPTY_DEFAULT_SRC.replace("range(0, 200)", "range(0, 3000)");
    let (Some((_, t_few)), Some((_, t_many))) = (
        leak_counts_with_leak_runtime_env(&few, "const_empty_few", &[]),
        leak_counts_with_leak_runtime_env(&many, "const_empty_many", &[]),
    ) else {
        return;
    };
    assert_eq!(t_few, t_many, "iterations must not allocate: {t_few} vs {t_many}");
}

#[test]
fn test_empty_array_default_that_is_pushed_to_stays_a_fresh_array() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"

val grow = (xs: String[] | Null): Int32 =>
  val t: String[] = xs ?? []
  push(t, "x")
  push(t, "y")
  t.length()

val a = grow(null)
val b = grow(null)
val c = grow(["q"])
print(toString(a))
print(toString(b))
print(toString(c))
"#;
    assert_eq!(run(src), vec!["2", "2", "3"]);
}

#[test]
fn test_empty_array_default_copy_mutation_does_not_touch_the_constant() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"

val dflt = (xs: Int32[] | Null): Int32[] => xs ?? []
val a = dflt(null)
push(a, 5)
val b = dflt(null)
print(toString(a.length()))
print(toString(b.length()))
"#;
    assert_eq!(run(src), vec!["1", "0"]);
}

#[test]
fn test_empty_array_default_escaping_to_a_worker_stays_a_heap_array() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, close } from "std/async"
import { length } from "std/array"

val sizer = worker((xs: String[]): Int32 => xs.length(), () => null)
val pick = (tags: String[] | Null): Int32 | Error =>
  val t: String[] = tags ?? []
  request(sizer, t)
print(toString(pick(null)))
print(toString(pick(["a", "b"])))
print(toString(pick(null)))
close(sizer)
"#;
    assert_eq!(run(src), vec!["0", "2", "0"]);
}

const CONST_TABLE_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

val daysIn = (m: Int32): Int32 =>
  val table = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
  table[m]

val scale = (i: Int32): Float64 =>
  val t: Float64[] = [0.5, 1.5, 2.25]
  t[i % 3]

val small = (i: Int32): UInt8 =>
  val t: UInt8[] = [7, 200, 255]
  t[i % 3]

var sum: Int64 = 0
var fsum: Float64 = 0.0
var bsum: Int64 = 0
range(0, 3000).for(i =>
  sum = sum + daysIn(i % 12)
  fsum = fsum + scale(i)
  bsum = bsum + small(i)
)
print(toString(sum))
print(toString(fsum))
print(toString(bsum))
"#;

#[test]
fn test_constant_scalar_table_read_by_index_is_a_shared_constant() {
    assert_eq!(run(CONST_TABLE_SRC), vec!["91250", "4250.0", "462000"]);
    let ws = workspace_root();
    let src = ws.join("target/lin_const_table.lin");
    let bin = ws.join("target/lin_const_table");
    let ll_path = ws.join("target/lin_const_table.ll");
    fs::write(&src, CONST_TABLE_SRC).unwrap();
    let out = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ll = fs::read_to_string(&ll_path).unwrap();
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&bin);
    let _ = fs::remove_file(&ll_path);
    for (tag, what) in [(lin_common::tags::TAG_INT32, "Int32"), (lin_common::tags::TAG_FLOAT64, "Float64"), (lin_common::tags::TAG_UINT8, "UInt8")] {
        assert!(ll.contains(&format!("@__imm_arr_{tag}_")), "the {what} table must be an immortal constant");
    }
}

#[test]
fn test_constant_scalar_table_allocates_nothing_per_call() {
    let few = CONST_TABLE_SRC.replace("range(0, 3000)", "range(0, 30)");
    let many = CONST_TABLE_SRC.replace("range(0, 3000)", "range(0, 1000)");
    let (Some((_, t_few)), Some((_, t_many))) = (
        leak_counts_with_leak_runtime_env(&few, "const_table_few", &[]),
        leak_counts_with_leak_runtime_env(&many, "const_table_many", &[]),
    ) else {
        return;
    };
    assert!(t_many <= t_few + 4, "calls must not allocate: {t_few} vs {t_many}");
}

#[test]
fn test_constant_scalar_table_that_is_written_stays_a_fresh_array() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"

val grown = (): Int32 =>
  val t = [1, 2, 3]
  push(t, 4)
  t.length()

val setFirst = (): Int32 =>
  val t = [10, 20, 30]
  t[0] = t[0] + 5
  t[0]

val aliased = (): Int32 =>
  val t = [1, 2, 3]
  val u = t
  u[2] = 99
  t[2]

val bump = (xs: Int32[]): Int32 =>
  xs[1] = xs[1] + 1
  xs[1]

val viaCall = (): Int32 =>
  val t = [5, 6, 7]
  bump(t)

print(toString(grown()))
print(toString(grown()))
print(toString(setFirst()))
print(toString(setFirst()))
print(toString(aliased()))
print(toString(aliased()))
print(toString(viaCall()))
print(toString(viaCall()))
"#;
    assert_eq!(run(src), vec!["4", "4", "15", "15", "99", "99", "7", "7"]);
}

#[test]
fn test_constant_scalar_table_out_of_bounds_index_still_faults() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"

val pick = (i: Int32): Int32 =>
  val t = [1, 2, 3]
  t[i]

print(toString(pick(1)))
print(toString(pick(3)))
"#;
    let err = run_expect_err(src);
    assert!(err.to_lowercase().contains("index") || err.to_lowercase().contains("bounds"), "{err}");
}

#[test]
fn test_constant_scalar_table_escaping_to_a_worker_stays_a_heap_array() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, close } from "std/async"

val total = worker((xs: Int32[]): Int32 => xs[0] + xs[1] + xs[2], () => null)
val go = (): Int32 | Error =>
  val t = [1, 2, 3]
  request(total, t)
print(toString(go()))
print(toString(go()))
close(total)
"#;
    assert_eq!(run(src), vec!["6", "6"]);
}

#[test]
fn test_range_reduce_counts_without_materialising_the_range() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, filter, reduce } from "std/iter"
val lo: Int64 = 3
val hi: Int64 = 8
val r = range(0, 5)
print(toString(range(0, 5).reduce(0, (a, x) => a + x)))
print(toString(range(5, 0).reduce(0, (a, x) => a + x)))
print(toString(range(-3, 2).reduce(0, (a, x) => a + x)))
print(toString(range(2, 2).reduce(7, (a, x) => a + x)))
print(toString(range(lo, hi).reduce(0i64, (a, x) => a + x)))
print(toString(range(0, 6).map(x => x * 2).filter(x => x % 4 == 0).reduce(0i64, (a, x) => a + x)))
print(toString(range(10, 14).reduce(0, (a, x, i) => a + x * i)))
print(toString(range(10, 14).map((x, i) => x + i).reduce(0, (a, x) => a + x)))
print(toString(r.reduce(0, (a, x) => a + x) + r.reduce(0, (a, x) => a + x)))
print(toString(range(0, 5).map(x => x * x).reduce(0.5, (a, x) => a + x)))
"#;
    assert_eq!(run(src), vec!["10", "0", "-5", "7", "25", "12", "74", "52", "20", "30.5"]);
}

#[test]
fn test_map_preallocates_the_result_without_changing_it() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map } from "std/iter"
import { length } from "std/array"
type P = { "id": Int32, "w": Int32 }
val empty: Int32[] = []
val big: Int32[] = range(0, 1100000).map(i => i)
val recs: P[] = big.map(i => { "id": i, "w": i % 7 })
val names: String[] = range(0, 5).map(i => "n${toString(i)}")
print(toString(length(empty.map(x => x + 1))))
print(toString(length(recs)))
print(toString(recs[1099999]["id"]))
print(toString(big.map(x => x * 2)[1099999]))
print(names.map(s => s)[4])
"#;
    assert_eq!(run(src), vec!["0", "1100000", "1099999", "2199998", "n4"]);
}

#[test]
fn test_user_defined_range_keeps_its_own_semantics_in_reduce_and_for() {
    let proj = TempProject::new("user_range_fusion", &[(
        "utils.lin",
        "import { range as stdRange, map } from \"std/iter\"\n\
         export val range = (a: Int32, b: Int32) => stdRange(a, b + 1)\n",
    )]);
    let main = format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ reduce, for, map }} from "std/iter"
import {{ range }} from "{}"
var seen = 0
range(1, 3).for(i => seen = seen * 10 + i)
print(toString(range(1, 4).reduce(0, (a, x) => a + x)))
print(toString(range(1, 4).map(x => x * 2).reduce(0, (a, x) => a + x)))
print(toString(seen))
"#,
        proj.path("utils")
    );
    assert_eq!(run(&main), vec!["10", "20", "123"]);
}

#[test]
fn test_union_of_array_and_int_map_writes_and_reads_by_runtime_shape() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"

val emptyMap: { Int32: Int64 } = {}
var holder: Int64[] | { Int32: Int64 } = [0, 0, 0]
val k = 1
print(toString(holder[k] ?? -1))
holder[k] = 5
print(toString(holder[k] ?? -1))
print(toString(holder[0] ?? -1))
range(0, 5).for(i =>
  val j = i % 2
  val cur = holder[j]
  match cur
    is Int64 => holder[j] = cur + 1
    else => holder[j] = 1
)
print(toString(holder[0] ?? -1))
print(toString(holder[1] ?? -1))
holder = emptyMap
print(toString(holder[k] ?? -1))
holder[k] = 7
print(toString(holder[k] ?? -1))
range(0, 5).for(i =>
  val j = i % 2
  val cur = holder[j]
  match cur
    is Int64 => holder[j] = cur + 1
    else => holder[j] = 1
)
print(toString(holder[0] ?? -1))
print(toString(holder[1] ?? -1))
"#);
    assert_eq!(output, vec!["0", "5", "0", "3", "7", "-1", "7", "3", "9"]);
}

#[test]
fn test_union_of_array_and_int_map_with_a_union_key_dispatches_on_the_receiver() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val emptyMap: { Int32: Int64 } = {}
var holder: Int64[] | { Int32: Int64 } = emptyMap
val key: Int32 | String = 3
holder[key] = 9
print(toString(holder[3] ?? -1))
holder = [1, 2, 3, 4]
holder[key] = 8
print(toString(holder[3] ?? -1))
print(toString(holder[0] ?? -1))
"#);
    assert_eq!(output, vec!["9", "8", "1"]);
}

#[test]
fn test_union_of_nullable_array_and_int_map_accepts_a_nullable_scalar_value_in_both_states() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"

val e: { Int32: Int64 | Null } = {}
val arr: (Int64 | Null)[] = [null, null, null, null, null, null]
var h: (Int64 | Null)[] | { Int32: Int64 | Null } = e
range(0, 6).for(i =>
  val v: Int64 | Null = if i % 2 == 0 then i * 10 else null
  h[i] = v
)
print(toString(h[4] ?? -1))
print(toString(h[5] ?? -1))
h = arr
range(0, 6).for(i =>
  val v: Int64 | Null = if i % 2 == 0 then i * 10 else null
  h[i] = v
)
print(toString(h[4] ?? -1))
print(toString(h[5] ?? -1))
"#);
    assert_eq!(output, vec!["40", "-1", "40", "-1"]);
}

#[test]
fn test_union_of_string_array_and_int_map_writes_by_runtime_shape() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val emptyMap: { Int32: String } = {}
var holder: String[] | { Int32: String } = ["a", "b", "c"]
val k = 1
holder[k] = "x${toString(k)}"
print(holder[k] ?? "none")
print(holder[2] ?? "none")
holder = emptyMap
holder[k] = "y${toString(k)}"
print(holder[k] ?? "none")
print(holder[2] ?? "none")
"#);
    assert_eq!(output, vec!["x1", "c", "y1", "none"]);
}

#[test]
fn test_tuples_compare_by_value() {
    // `==` over a `[A, B]` tuple fell through to a pointer compare: two equal tuples were unequal unless they were
    // the same object.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val pair = (a: Float64): [Float64, Float64] => [a + 0.1, 0.0]
val ints = (a: Int32): [Int32, Int32] => [a + 1, 0]
val mixed = (s: String): [String, Int32] => [s, 1]
val y: [Float64, Float64] = [0.1, 0.0]
print("${toString(pair(0.0) == y)} ${toString(pair(0.0) == [0.1, 0.0])} ${toString(pair(0.0) == [0.2, 0.0])}")
print("${toString(ints(0) == [1, 0])} ${toString(ints(0) != [1, 0])} ${toString(ints(1) == [1, 0])}")
print("${toString(mixed("a") == ["a", 1])} ${toString(mixed("a") == ["b", 1])}")
"#);
    assert_eq!(out, vec!["true true false", "true false false", "true false"]);
}

#[test]
fn test_flat_float_arrays_compare_by_value() {
    // `==` over `Float32[]` / `Float64[]` called `lin_flat_array_eq_f32` / `_f64`, which the runtime did not define,
    // so the program failed to link.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val a: Float64[] = [0.5, 0.25]
val b: Float64[] = [0.5, 0.25]
val c: Float64[] = [0.5, 0.75]
val f: Float32[] = [0.5, 0.25]
val g: Float32[] = [0.5, 0.25]
val h: Float32[] = [0.5]
val nan: Float64[] = [0.0 / 0.0]
print("${toString(a == b)} ${toString(a == c)} ${toString(a == [0.5, 0.25])} ${toString(a != c)}")
print("${toString(f == g)} ${toString(f == h)} ${toString(f != h)}")
print(toString(nan == nan))
"#);
    assert_eq!(out, vec!["true false true true", "true false true", "false"]);
}

#[test]
fn test_sort_min_max_partition_over_sealed_record_arrays_scalar_and_heap_records() {
    // These combinators run natively over a packed record array (they were once routed through the boxed
    // fallback): results alias the source elements, callbacks may mutate them, and nested, nullable, array,
    // float and recursive fields all survive. The expected output is the boxed-path output.
    let src = r#"import { print } from "std/io"
import { push, length, sortBy, minBy, maxBy, partition } from "std/array"
import { for, range } from "std/iter"

type Pt = { "x": Int32, "y": Int32 }
type Inner = { "k": Int32, "label": String }
type Row = { "id": Int32, "name": String, "inner": Inner, "opt": String | Null, "w": Int64 }

val pts: Pt[] = []
range(0, 9).for(i => push(pts, { "x": (i * 7) % 5, "y": i }))

val rows: Row[] = []
range(0, 9).for(i =>
  push(rows, {
    "id": i,
    "name": "n${(i * 7) % 5}",
    "inner": { "k": (i * 3) % 4, "label": "L${i}" },
    "opt": if i % 3 == 0 then null else "o${i}",
    "w": (i * 11) % 7i64
  })
)

val fmtP = (a: Pt[]): String =>
  var s = ""
  a.for(p => s = "${s}${p["x"]}:${p["y"]} ")
  s
val fmtR = (a: Row[]): String =>
  var s = ""
  a.for(r => s = "${s}${r["id"]}${r["name"]}${r["inner"]["label"]}${r["opt"] ?? "-"} ")
  s

// scalar records
val sp = pts.sortBy(p => p["x"] * 100 + p["y"])
print(fmtP(sp))
print(fmtP(pts))
val mn = pts.minBy(p => p["x"] * 100 + p["y"])
val mx = pts.maxBy(p => p["x"] * 100 + p["y"])
print("${mn["x"]}:${mn["y"]} ${mx["x"]}:${mx["y"]}")
val pp = pts.partition(p => p["x"] >= 2)
print("${fmtP(pp[0])}| ${fmtP(pp[1])}")

// aliasing: results alias the source elements (records are reference types)
sp[0]["x"] = 99
print("${pts[0]["x"]} ${pts[(length(pts) - 1)]["x"]} ${sp[0]["x"]}")
val mn2 = pts.minBy(p => p["y"])
mn2["y"] = 77
print("${pts[0]["y"]}")
pp[0][0]["y"] = -5
print(fmtP(pp[0]))

// mutation inside the callback
val mut: Pt[] = []
range(0, 5).for(i => push(mut, { "x": i, "y": 0 }))
val sm = mut.sortBy(p =>
  p["y"] = p["y"] + 1
  0 - p["x"]
)
print("${fmtP(sm)}| ${fmtP(mut)}")
val pm = mut.partition(p =>
  p["y"] = p["y"] + 10
  p["x"] % 2 == 0
)
print("${fmtP(pm[0])}| ${fmtP(pm[1])}")

// heap-field / nested / nullable records
val sr = rows.sortBy(r => r["w"] * 100 + r["id"])
print(fmtR(sr))
val sk = rows.sortBy(r => r["inner"]["k"] * 100 + r["id"])
print(fmtR(sk))
val rmin = rows.minBy(r => r["inner"]["k"] * 100 + r["id"])
val rmax = rows.maxBy(r => r["inner"]["k"] * 100 + r["id"])
print("${rmin["id"]}${rmin["inner"]["label"]} ${rmax["id"]}${rmax["inner"]["label"]}")
val pr = rows.partition(r => r["opt"] == null)
print("${fmtR(pr[0])}| ${fmtR(pr[1])}")
sr[0]["inner"]["k"] = 42
sr[0]["name"] = "changed"
print("${rows[0]["inner"]["k"]} ${rows[0]["name"]} ${rows[1]["inner"]["k"]}")
pr[1][0]["opt"] = null
print(fmtR(pr[1]))
rmax["opt"] = "set"
print(fmtR(rows))

// empty and single-element inputs
val none: Row[] = []
print("${length(none.sortBy(r => r["id"]))} ${length(none.partition(r => true)[0])}")
val one: Row[] = [rows[3]]
print("${one.sortBy(r => r["id"])[0]["id"]} ${one.minBy(r => r["id"])["id"]} ${one.maxBy(r => r["id"])["id"]}")
"#;
    let expected: Vec<&str> = vec![
        "0:0 0:5 1:3 1:8 2:1 2:6 3:4 4:2 4:7 ",
        "0:0 2:1 4:2 1:3 3:4 0:5 2:6 4:7 1:8 ",
        "0:0 4:7",
        "2:1 4:2 3:4 2:6 4:7 | 0:0 1:3 0:5 1:8 ",
        "99 1 99",
        "77",
        "2:-5 4:2 3:4 2:6 4:7 ",
        "4:1 3:1 2:1 1:1 0:1 | 0:1 1:1 2:1 3:1 4:1 ",
        "0:11 2:11 4:11 | 1:11 3:11 ",
        "0n0L0- 7n4L7o7 2n4L2o2 4n3L4o4 6n2L6- 1n2L1o1 8n1L8o8 3n1L3- 5n0L5o5 ",
        "0n0L0- 4n3L4o4 8n1L8o8 3n1L3- 7n4L7o7 2n4L2o2 6n2L6- 1n2L1o1 5n0L5o5 ",
        "0L0 5L5",
        "0n0L0- 3n1L3- 6n2L6- | 1n2L1o1 2n4L2o2 4n3L4o4 5n0L5o5 7n4L7o7 8n1L8o8 ",
        "42 changed 3",
        "1n2L1- 2n4L2o2 4n3L4o4 5n0L5o5 7n4L7o7 8n1L8o8 ",
        "0changedL0- 1n2L1- 2n4L2o2 3n1L3- 4n3L4o4 5n0L5set 6n2L6- 7n4L7o7 8n1L8o8 ",
        "0 0",
        "3 3 3",
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_sort_min_max_partition_over_sealed_record_arrays_nested_array_recursive_and_generic() {
    // These combinators run natively over a packed record array (they were once routed through the boxed
    // fallback): results alias the source elements, callbacks may mutate them, and nested, nullable, array,
    // float and recursive fields all survive. The expected output is the boxed-path output.
    let src = r#"import { print } from "std/io"
import { push, length, sortBy, minBy, maxBy, partition } from "std/array"
import { for, range } from "std/iter"

type Tr = { "a": Int32, "tags": String[], "ok": Boolean, "f": Float64 }
type Node = { "v": Int32, "next": Node | Null }
type Hold = { "name": String, "items": Tr[] }

val trs: Tr[] = []
range(0, 7).for(i => push(trs, { "a": (i * 5) % 7, "tags": ["t${i}", "u${i}"], "ok": i % 2 == 0, "f": i * 0.5 }))

val fmt = (a: Tr[]): String =>
  var s = ""
  a.for(t => s = "${s}${t["a"]}${t["tags"][1]}${t["ok"]}${t["f"]} ")
  s

print(fmt(trs.sortBy(t => t["f"])))
print(fmt(trs.sortBy(t => t["tags"][0])))
val m1 = trs.minBy(t => t["f"])
val m2 = trs.maxBy(t => t["a"])
print("${m1["a"]} ${m2["tags"][0]}")
val parts = trs.partition(t => t["ok"])
print("${fmt(parts[0])}| ${fmt(parts[1])}")
parts[0][0]["tags"][0] = "mutated"
print(trs[0]["tags"][0])

val nodes: Node[] = []
range(0, 6).for(i =>
  val prev: Node | Null = if i == 0 then null else nodes[i - 1]
  push(nodes, { "v": (i * 3) % 4, "next": prev })
)
val sn = nodes.sortBy(n => n["v"] * 10 + (if n["next"] == null then 0 else 1))
var out = ""
sn.for(n => out = "${out}${n["v"]}${if n["next"] == null then "n" else "c"} ")
print(out)
val pn = nodes.partition(n => n["next"] == null)
print("${length(pn[0])} ${length(pn[1])}")
val mn = nodes.maxBy(n => n["v"])
print("${mn["v"]}")

val holds: Hold[] = []
range(0, 4).for(i => push(holds, { "name": "h${3 - i}", "items": [trs[i], trs[i + 1]] }))
val sh = holds.sortBy(h => h["name"])
var hs = ""
sh.for(h => hs = "${hs}${h["name"]}${h["items"][1]["a"]} ")
print(hs)
val hp = holds.partition(h => h["items"][0]["ok"])
print("${length(hp[0])} ${length(hp[1])} ${hp[1][0]["items"][1]["tags"][1]}")
sh[0]["items"][0]["a"] = 1000
print("${trs[3]["a"]}")

val gsort = <T, K>(xs: T[], k: (T) => K): T[] => xs.sortBy(k)
print(fmt(gsort(trs, t => t["a"])))
"#;
    let expected: Vec<&str> = vec![
        "0u0true0.0 5u1false0.5 3u2true1.0 1u3false1.5 6u4true2.0 4u5false2.5 2u6true3.0 ",
        "0u0true0.0 5u1false0.5 3u2true1.0 1u3false1.5 6u4true2.0 4u5false2.5 2u6true3.0 ",
        "0 t4",
        "0u0true0.0 3u2true1.0 6u4true2.0 2u6true3.0 | 5u1false0.5 1u3false1.5 4u5false2.5 ",
        "mutated",
        "0n 0c 1c 2c 3c 3c ",
        "1 5",
        "3",
        "h06 h11 h23 h35 ",
        "2 2 u2",
        "1000",
        "0u0true0.0 2u6true3.0 3u2true1.0 4u5false2.5 5u1false0.5 6u4true2.0 1000u3false1.5 ",
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}


#[test]
fn test_sort_by_min_by_max_by_partition_specialise_over_a_sealed_record_array() {
    // They used to be routed through the boxed generic body; over a packed record array each now gets a native
    // specialisation (`sortBy$…`), so the key callback sees the element without boxing it per call.
    let ir = build_ir(r#"import { print } from "std/io"
import { push, sortBy, minBy, maxBy, partition } from "std/array"
type Pt = { "x": Int32, "name": String }
val pts: Pt[] = []
push(pts, { "x": 2, "name": "b" })
push(pts, { "x": 1, "name": "a" })
val s = pts.sortBy(p => p["x"])
val lo = pts.minBy(p => p["x"])
val hi = pts.maxBy(p => p["x"])
val ps = pts.partition(p => p["x"] > 1)
print("${s[0]["x"]}${lo["x"]}${hi["x"]}${ps[0][0]["x"]}")
"#);
    for name in ["sortBy", "minBy", "maxBy", "partition"] {
        assert!(
            ir.lines().any(|l| l.starts_with("define") && l.contains(&format!("{name}$"))),
            "{name} was not specialised over the record array"
        );
    }
}


const SEALED_COMBINATOR_SHAPES_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length, sort, reverse, unique, slice, chunk, sortBy } from "std/array"
import { take, drop, filter, map, for, range, concat } from "std/iter"
import { keys } from "std/object"

type Pt = { "x": Int32, "y": Int32 }
type Row = { "id": Int32, "name": String }
type Tree = { "v": Int32, "next": Tree | Null }

val p = (a: Int32, b: Int32): Pt => { "x": a, "y": b }
val showP = (xs: Pt[]): String => toString(xs.map(q => q["x"] * 10 + q["y"]))

// nullable element
val ns: (Pt | Null)[] = [p(3, 1), null, p(1, 2), null, p(3, 1)]
val showNP = (xs: (Pt | Null)[]): String => toString(xs.map(q => match q
  is Null => -1
  else => q["x"] * 10 + q["y"]))
print(showNP(reverse(ns)))
print(showNP(unique(ns)))
print(showNP(take(ns, 3)))
print(showNP(drop(ns, 2)))
print(showNP(slice(ns, 1, 4)))
print(showNP(filter(ns, q => q != null)))
print(toString(chunk(ns, 2).map(c => showNP(c))))

// nested arrays of records
val pp: Pt[][] = [[p(1, 1), p(2, 2)], [], [p(3, 3)]]
val showPP = (xs: Pt[][]): String => toString(xs.map(c => showP(c)))
print(showPP(reverse(pp)))
print(showPP(take(pp, 2)))
print(showPP(drop(pp, 1)))
print(showPP(slice(pp, 0, 2)))
print(showPP(filter(pp, c => length(c) > 0)))
print(showPP(sort(pp, (a, b) => length(a) - length(b))))
print(toString(chunk(pp, 2).map(c => showPP(c))))

// tuples with records
val tp: [Pt, Int32][] = [[p(1, 1), 5], [p(2, 2), 4], [p(3, 3), 6]]
val showTP = (xs: [Pt, Int32][]): String => toString(xs.map(t => t[0]["x"] * 100 + t[1]))
print(showTP(reverse(tp)))
print(showTP(take(tp, 2)))
print(showTP(slice(tp, 1, 3)))
print(showTP(sort(tp, (a, b) => a[1] - b[1])))
print(showTP(filter(tp, t => t[1] > 4)))

// maps of records
val ms: { String: Pt }[] = [{ "a": p(1, 2) }, { "b": p(3, 4), "c": p(5, 6) }]
val showM = (xs: { String: Pt }[]): String => toString(xs.map(m => length(keys(m))))
print(showM(reverse(ms)))
print(showM(take(ms, 1)))
print(showM(slice(ms, 0, 2)))

// recursive record
val t1: Tree = { "v": 1, "next": null }
val t2: Tree = { "v": 2, "next": t1 }
val ts: Tree[] = [t1, t2, t1]
val showT = (xs: Tree[]): String => toString(xs.map(t => t["v"]))
print(showT(reverse(ts)))
print(showT(unique(ts)))
print(showT(take(ts, 2)))
print(showT(slice(ts, 1, 3)))
print(showT(sort(ts, (a, b) => b["v"] - a["v"])))
print(toString(chunk(ts, 2).map(c => showT(c))))

// records with record array fields
type Team = { "name": String, "members": Row[] }
val teams: Team[] = [{ "name": "t1", "members": [{ "id": 1, "name": "a" }] }, { "name": "t2", "members": [] }]
val showTeam = (xs: Team[]): String => toString(xs.map(t => "${t["name"]}:${length(t["members"])}"))
print(showTeam(reverse(teams)))
print(showTeam(slice(teams, 0, 1)))
print(showTeam(take(teams, 1)))
print(showTeam(drop(teams, 1)))
print(showTeam(unique(teams)))
// generic user function over sealed T
val rev2 = <T>(xs: T[]): T[] => reverse(xs)
print(showP(rev2([p(1, 2), p(3, 4)])))
print(showTeam(rev2(teams)))
"#;

const SEALED_COMBINATOR_SPECS_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length, sort, reverse, unique, slice, chunk, zip } from "std/array"
import { take, drop, filter } from "std/iter"
type Pt = { "x": Int32, "name": String }
val pts: Pt[] = []
push(pts, { "x": 2, "name": "b" })
push(pts, { "x": 1, "name": "a" })
push(pts, { "x": 2, "name": "b" })
val a = sort(pts, (p, q) => p["x"] - q["x"])
val b = reverse(pts)
val c = unique(pts)
val d = take(pts, 2)
val e = drop(pts, 1)
val f = filter(pts, p => p["x"] > 1)
val g = slice(pts, 1, 3)
val h = chunk(pts, 2)
print("${a[0]["x"]}${b[0]["x"]}${length(c)}${length(d)}${length(e)}${length(f)}${length(g)}${length(h)}")
"#;

#[test]
fn test_array_combinators_specialise_natively_over_a_sealed_record_array() {
    // `sort`, `reverse`, `unique`, `take`, `drop`, `filter`, `slice` and `chunk` were once routed through the
    // erased generic body for a packed record element type. Pointer-backed record arrays are read soundly
    // by their native specialisation, which keeps the element typed instead of materialising a tagged copy.
    assert_eq!(run(SEALED_COMBINATOR_SPECS_SRC), vec!["12222222"]);
    let ir = build_ir(SEALED_COMBINATOR_SPECS_SRC);
    for name in ["reverse", "unique", "take", "drop", "filter", "slice", "chunk"] {
        assert!(
            ir.lines().any(|l| l.starts_with("define") && l.contains(&format!("{name}$S"))),
            "{name} was not specialised over the record array"
        );
    }
}

#[test]
fn test_array_combinators_over_sealed_shapes_match_their_boxed_results() {
    // Nullable records, arrays of record arrays, tuples holding a record, maps of records, a recursive record
    // and records with a record-array field, through every combinator that now specialises natively.
    let expected: Vec<&str> = vec![
        r#"[31, -1, 12, -1, 31]"#,
        r#"[31, -1, 12]"#,
        r#"[31, -1, 12]"#,
        r#"[12, -1, 31]"#,
        r#"[-1, 12, -1]"#,
        r#"[31, 12, 31]"#,
        r#"["[31, -1]", "[12, -1]", "[31]"]"#,
        r#"["[33]", "[]", "[11, 22]"]"#,
        r#"["[11, 22]", "[]"]"#,
        r#"["[]", "[33]"]"#,
        r#"["[11, 22]", "[]"]"#,
        r#"["[11, 22]", "[33]"]"#,
        r#"["[]", "[33]", "[11, 22]"]"#,
        r#"["["[11, 22]", "[]"]", "["[33]"]"]"#,
        r#"[306, 204, 105]"#,
        r#"[105, 204]"#,
        r#"[204, 306]"#,
        r#"[204, 105, 306]"#,
        r#"[105, 306]"#,
        r#"[2, 1]"#,
        r#"[1]"#,
        r#"[1, 2]"#,
        r#"[1, 2, 1]"#,
        r#"[1, 2]"#,
        r#"[1, 2]"#,
        r#"[2, 1]"#,
        r#"[2, 1, 1]"#,
        r#"["[1, 2]", "[1]"]"#,
        r#"["t2:0", "t1:1"]"#,
        r#"["t1:1"]"#,
        r#"["t1:1"]"#,
        r#"["t2:0"]"#,
        r#"["t1:1", "t2:0"]"#,
        r#"[34, 12]"#,
        r#"["t2:0", "t1:1"]"#
    ];
    let out = run(SEALED_COMBINATOR_SHAPES_SRC);
    assert_eq!(out, expected);
    assert_eq!(run_rc_exact(SEALED_COMBINATOR_SHAPES_SRC), expected);
}

#[test]
fn test_zip_over_sealed_record_arrays_goes_through_the_boxed_fallback() {
    // `zip` stays on the erased body for packed records: its specialisation reads the result of the erased
    // `take(a, n)` as a pointer-backed array (see `combinator_unsound_over_sealed`).
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { length, zip } from "std/array"
import { map } from "std/iter"
type Pt = { "x": Int32, "y": Int32 }
val a: Pt[] = [{ "x": 1, "y": 2 }, { "x": 3, "y": 4 }, { "x": 9, "y": 9 }]
val b: Pt[] = [{ "x": 5, "y": 6 }, { "x": 7, "y": 8 }]
val z = zip(a, b)
print(toString(length(z)))
print(toString(z.map(pr => pr[0]["x"] + pr[1]["y"])))
"#;
    assert_eq!(run(src), vec!["2", "[7, 11]"]);
    let ir = build_ir(src);
    assert!(!ir.lines().any(|l| l.starts_with("define") && l.contains("zip$S")), "zip must not specialise over packed records");
}

const GROUP_BY_RECORDS_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length, groupBy } from "std/array"
import { for, range } from "std/iter"
import { values } from "std/object"
type Row = { "id": Int32, "region": String }
val rows: Row[] = []
range(0, 400).for(i => push(rows, { "id": i, "region": "r${toString(i % 7)}" }))
val groups = rows.groupBy(r => r["region"])
var total = 0
values(groups).for(g => total = total + length(g) * 1000 + g[0]["id"])
print(toString(total))
"#;

#[test]
fn test_group_by_over_a_record_array_keeps_the_records_typed() {
    // 400 rows into 7 groups: 400 * 1000 plus the first id of each group (0..6).
    assert_eq!(run(GROUP_BY_RECORDS_SRC), vec!["400021"]);
    assert_eq!(run_rc_exact(GROUP_BY_RECORDS_SRC), vec!["400021"]);
    let ir = build_ir(GROUP_BY_RECORDS_SRC);
    let mut body = String::new();
    let mut in_fn = false;
    for line in ir.lines() {
        in_fn = in_fn || (line.starts_with("define ") && line.contains("groupBy$S"));
        if in_fn {
            body.push_str(line);
            body.push('\n');
            if line == "}" {
                break;
            }
        }
    }
    assert!(!body.is_empty(), "groupBy was not specialised over the record array");
    assert!(!body.contains("@lin_push_dyn("), "groupBy pushes through the dynamic path:\n{body}");
    assert!(!body.contains("@lin_box_record("), "groupBy boxes each record:\n{body}");
}

// #892: runtime faults report `file:line:col` of the faulting expression, resolved at compile time into
// a static location passed only to the cold fault call.
fn assert_fault_at(err: &str, line: u32, col: u32, msg: &str) {
    let want = format!(".lin:{line}:{col}: Runtime error: {msg}");
    assert!(err.contains(&want), "expected `{want}` in: {err}");
}

#[test]
fn test_runtime_fault_array_read_oob_reports_location() {
    let src = "import { print } from \"std/io\"\nval a: Int32[] = [10, 20, 30]\nval i: Int32 = 5\nprint(\"x\")\nval b = a[i]\n";
    assert_fault_at(&run_failing_binary(src), 5, 10, "array index 5 out of bounds (len 3)");
}

#[test]
fn test_runtime_fault_array_write_oob_reports_location() {
    let src = "import { print } from \"std/io\"\nval a: Int32[] = [10, 20, 30]\nval i: Int32 = 0 - 2\nprint(\"x\")\na[i] = 1\n";
    assert_fault_at(&run_failing_binary(src), 5, 2, "array index -2 out of bounds (len 3)");
}

/// #702 (4): a write past the end of an array faults for every array kind, with the source location
/// of the write; an in-bounds write on the same array is unaffected.
#[test]
fn test_past_the_end_array_write_faults_for_every_array_kind() {
    let prelude = r#"import { print } from "std/io"
import { toString } from "std/string"
import { set } from "std/array"
type R = { "a": Int32 }
type S = { "kind": "a", "v": Int32 } | { "kind": "b", "w": String }
"#;
    let cases = [
        ("Int32[]", "val a: Int32[] = [1]", "a[5] = 3"),
        ("Float64[]", "val a: Float64[] = [1.5]", "a[5] = 3.5"),
        ("String[]", "val a: String[] = [\"x\"]", "a[5] = \"q\""),
        ("AnyVal[]", "val a: AnyVal[] = [1]", "a[5] = 3"),
        ("union[]", "val a: (Int32 | String)[] = [1]", "a[5] = 3"),
        ("record[]", "val a: R[] = [{ \"a\": 1 }]", "a[5] = { \"a\": 2 }"),
        ("sum[]", "val a: S[] = [{ \"kind\": \"a\", \"v\": 1 }]", "a[5] = { \"kind\": \"a\", \"v\": 2 }"),
        ("nested", "val a = [[1], [2]]", "a[1][5] = 3"),
        ("std/array.set Int32[]", "val a: Int32[] = [1]", "a.set(5, 3)"),
        ("std/array.set String[]", "val a: String[] = [\"x\"]", "a.set(5, \"q\")"),
    ];
    for (name, decl, write) in cases {
        let src = format!("{prelude}{decl}\nprint(\"before\")\n{write}\nprint(toString(a))\n");
        let err = run_failing_binary(&src);
        assert!(err.contains("Runtime error: array index 5 out of bounds (len 1)"), "{name}: {err}");
        if !name.starts_with("std/array.set") {
            assert!(err.contains(".lin:"), "{name}: no location: {err}");
        }
        assert_eq!(run_failing_binary_stdout(&src), "before\n", "{name}");
    }
}

#[test]
fn test_array_write_in_bounds_and_negative_still_behave() {
    let ok = run(r#"import { print } from "std/io"
import { toString } from "std/string"
var a: Int32[] = [1, 2]
a[1] = 9
var s: String[] = ["x"]
s[0] = "y"
print("${toString(a)}${toString(s)}")
"#);
    assert_eq!(ok.join("\n"), "[1, 9][\"y\"]");
    let src = "import { print } from \"std/io\"\nval a: Int32[] = [1]\nval i: Int32 = 0 - 1\na[i] = 3\n";
    assert_fault_at(&run_failing_binary(src), 4, 2, "array index -1 out of bounds (len 1)");
}

/// #702 (4) / spec §7.1: a nested write through an ABSENT map key is a silent no-op at any depth, but
/// the same write through a PRESENT key into a too-short array faults.
#[test]
fn test_nested_write_through_absent_key_is_a_noop_but_present_short_array_faults() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type P = { "a": Int32[] }
var m: { String: Int32[] } = {}
m["missing"][0] = 1
m["missing"][3] = 1
var p: { String: P } = {}
p["missing"]["a"][0] = 1
p["missing"]["a"][7] = 1
print("${toString(m)}${toString(p)}")
"#);
    assert_eq!(out.join("\n"), "{}{}");
    let src = r#"import { print } from "std/io"
var m: { String: Int32[] } = {}
m["k"] = [1]
m["k"][0] = 7
print(m["k"][0])
m["k"][3] = 1
print("unreachable")
"#;
    assert_fault_at(&run_failing_binary(src), 6, 7, "array index 3 out of bounds (len 1)");
    assert_eq!(run_failing_binary_stdout(src), "7\n");
}

#[test]
fn test_past_the_end_array_write_in_async_becomes_an_error() {
    let out = run(r#"import { print } from "std/io"
import { async, await } from "std/async"
val r = await(async(() =>
  var a: Int32[] = [1, 2, 3]
  a[9] = 1
  a
))
print(r["message"])
"#);
    let out = out.join("\n");
    assert!(out.contains(".lin:5:") && out.contains(": Runtime error: array index 9 out of bounds (len 3)"), "{out}");
}

#[test]
fn test_runtime_fault_division_and_modulo_by_zero_report_location() {
    let div = "import { print } from \"std/io\"\nval z: Int32 = 0\nval f = (x: Int32): Int32 =>\n  x / z\nprint(f(1))\n";
    assert_fault_at(&run_failing_binary(div), 4, 5, "division by zero");
    let rem = "import { print } from \"std/io\"\nval z: Int32 = 0\nval f = (x: Int32): Int32 =>\n  x % z\nprint(f(1))\n";
    assert_fault_at(&run_failing_binary(rem), 4, 5, "modulo by zero");
}

#[test]
fn test_runtime_fault_lin_panic_reports_location() {
    let src = "import { print } from \"std/io\"\nval n: AnyVal = 5\nprint(\"before\")\nval [z, ...zr] = n\n";
    let err = run_failing_binary(src);
    assert!(err.contains(".lin:4:") && err.contains(": Runtime error: cannot destructure a non-array value"), "{err}");
    assert!(!err.contains("Runtime error at"), "{err}");
}

#[test]
fn test_runtime_fault_in_async_keeps_location_in_error() {
    let src = "import { print } from \"std/io\"\nimport { async, await } from \"std/async\"\nval r = await(async(() =>\n  val a: Int32[] = [1, 2, 3]\n  val i: Int32 = 9\n  a[i]\n))\nprint(r[\"message\"])\n";
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin = ws.join(format!("target/lin_test_{}", id));
    fs::write(&path, src).unwrap();
    let c = lin_cmd().args(["build", path.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws).output().unwrap();
    let _ = fs::remove_file(&path);
    assert!(c.status.success(), "build failed: {}", String::from_utf8_lossy(&c.stderr));
    let out = std::process::Command::new(&bin).output().unwrap();
    let _ = fs::remove_file(&bin);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(stdout.contains(".lin:6:") && stdout.contains(": Runtime error: array index 9 out of bounds (len 3)"), "{stdout}");
}

#[test]
fn test_runtime_fault_locations_are_per_site_not_per_shared_helper() {
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { map } from "std/iter"
val first = await(async(() =>
  val a: Int32[] = [1, 2, 3]
  val i: Int32 = 7
  [1].map(x => a[i] + x)
))
val second = await(async(() =>
  val a: Int32[] = [1, 2, 3]
  val i: Int32 = 8
  [1].map(x => a[i] + x)
))
val third = await(async(() =>
  val z: Int32 = 0
  [1].map(x => x / z)
))
print(first["message"])
print(second["message"])
print(third["message"])
"#;
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin = ws.join(format!("target/lin_test_{}", id));
    fs::write(&path, src).unwrap();
    let c = lin_cmd().args(["build", path.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws).output().unwrap();
    let _ = fs::remove_file(&path);
    assert!(c.status.success(), "build failed: {}", String::from_utf8_lossy(&c.stderr));
    let out = std::process::Command::new(&bin).output().unwrap();
    let _ = fs::remove_file(&bin);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{stdout}");
    assert!(lines[0].contains(".lin:7:") && lines[0].ends_with("array index 7 out of bounds (len 3)"), "{stdout}");
    assert!(lines[1].contains(".lin:12:") && lines[1].ends_with("array index 8 out of bounds (len 3)"), "{stdout}");
    assert!(lines[2].contains(".lin:16:") && lines[2].ends_with("division by zero"), "{stdout}");
}

const RECORD_PUSH_GROWTH: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { push, length, partition } from "std/array"
import { range, for } from "std/iter"

type Row = { "id": Int32, "tag": String }

val rows: Row[] = []
range(0, 1000).for(i => push(rows, { "id": i, "tag": "t${toString(i % 7)}" }))
val parts = rows.partition(r => r["id"] % 3 == 0)
print(toString(length(parts[0])))
print(toString(length(parts[1])))
print(toString(parts[0][333]["id"]))
print(toString(parts[1][665]["tag"]))
"#;

#[test]
fn test_record_array_push_inline_path_grows_and_keeps_every_element() {
    assert_eq!(run(RECORD_PUSH_GROWTH), vec!["334", "666", "999", "t4"]);
    assert!(build_ir(RECORD_PUSH_GROWTH).contains("spush_fast"), "a pointer-backed record push should have an inline fast path");
}
