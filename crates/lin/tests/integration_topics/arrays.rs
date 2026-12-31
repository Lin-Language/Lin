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
  return toks
val usedAfter = (n: Int32): Int32 =>
  val toks: Tok[] = []
  val t = mk(n)
  push(toks, t)
  push(toks, t)
  return toks.length() + t["text"].length() + toks[1]["kind"]
val viaLocal = (n: Int32): Int32 =>
  val toks: Tok[] = []
  range(0, n).for(i =>
    val t = mk(i)
    if i % 2 == 0 then push(toks, t) else push(toks, mk(i + 1))
  )
  return toks.length() + toks[0]["text"].length()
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
    let src = scratch("lin_const_empty_default.lin");
    let bin = scratch("lin_const_empty_default");
    let ll_path = scratch("lin_const_empty_default.ll");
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
  return t.length()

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
  return request(sizer, t)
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
  return table[m]

val scale = (i: Int32): Float64 =>
  val t: Float64[] = [0.5, 1.5, 2.25]
  return t[i % 3]

val small = (i: Int32): UInt8 =>
  val t: UInt8[] = [7, 200, 255]
  return t[i % 3]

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
    let src = scratch("lin_const_table.lin");
    let bin = scratch("lin_const_table");
    let ll_path = scratch("lin_const_table.ll");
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
  return t.length()

val setFirst = (): Int32 =>
  val t = [10, 20, 30]
  t[0] = t[0] + 5
  return t[0]

val aliased = (): Int32 =>
  val t = [1, 2, 3]
  val u = t
  u[2] = 99
  return t[2]

val bump = (xs: Int32[]): Int32 =>
  xs[1] = xs[1] + 1
  return xs[1]

val viaCall = (): Int32 =>
  val t = [5, 6, 7]
  return bump(t)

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
  return t[i]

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
  return request(total, t)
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
  return s
val fmtR = (a: Row[]): String =>
  var s = ""
  a.for(r => s = "${s}${r["id"]}${r["name"]}${r["inner"]["label"]}${r["opt"] ?? "-"} ")
  return s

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
  return 0 - p["x"]
)
print("${fmtP(sm)}| ${fmtP(mut)}")
val pm = mut.partition(p =>
  p["y"] = p["y"] + 10
  return p["x"] % 2 == 0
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
  return s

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
    // `sort`, `reverse`, `unique`, `take`, `drop`, `slice` and `chunk` were once routed through the
    // erased generic body for a packed record element type. Pointer-backed record arrays are read soundly
    // by their native specialisation, which keeps the element typed instead of materialising a tagged copy.
    assert_eq!(run(SEALED_COMBINATOR_SPECS_SRC), vec!["12222222"]);
    let ir = build_ir(SEALED_COMBINATOR_SPECS_SRC);
    for name in ["reverse", "unique", "take", "drop", "slice", "chunk"] {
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
  return a
))
print(r["message"])
"#);
    let out = out.join("\n");
    assert!(out.contains(".lin:5:") && out.contains(": Runtime error: array index 9 out of bounds (len 3)"), "{out}");
}

#[test]
fn test_runtime_fault_division_and_modulo_by_zero_report_location() {
    let div = "import { print } from \"std/io\"\nval z: Int32 = 0\nval f = (x: Int32): Int32 =>\n  return x / z\nprint(f(1))\n";
    assert_fault_at(&run_failing_binary(div), 4, 12, "division by zero");
    let rem = "import { print } from \"std/io\"\nval z: Int32 = 0\nval f = (x: Int32): Int32 =>\n  return x % z\nprint(f(1))\n";
    assert_fault_at(&run_failing_binary(rem), 4, 12, "modulo by zero");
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
    let src = "import { print } from \"std/io\"\nimport { async, await } from \"std/async\"\nval r = await(async(() =>\n  val a: Int32[] = [1, 2, 3]\n  val i: Int32 = 9\n  return a[i]\n))\nprint(r[\"message\"])\n";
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
  return [1].map(x => a[i] + x)
))
val second = await(async(() =>
  val a: Int32[] = [1, 2, 3]
  val i: Int32 = 8
  return [1].map(x => a[i] + x)
))
val third = await(async(() =>
  val z: Int32 = 0
  return [1].map(x => x / z)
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

// Regression for the fused `range(a, b).for(f)` lowering (perf/foreach-closure): the receiver is a
// literal `range(...)` call, so `for` lowers to a counted i32 loop driving the callback directly —
// no materialized range array. This MUST stay observably identical to iterating the array:
//   1. captured-`var` mutation accumulates into the SAME heap cell (sum 0..1000 = 499500), with a
//      bound large enough to exceed the small-int box cache (so the boxed-element path is exercised);
//   2. an `arr.for(...)` over a NON-range array still iterates every element (fusion must not
//      misfire on a non-range receiver);
//   3. a `range(...)` bound to a `val` first (so the `.for` receiver is a LocalGet, not a literal
//      range call) takes the generic array path and still produces the right sum.
#[test]
fn test_range_for_fusion_semantics() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

// 1. fused range-for with captured-var accumulation, past the small-int box cache.
var total = 0i64
range(0, 1000).for(i => total = total + i)
print(toString(total))

// 2. non-range array .for must still iterate every element.
var seen = 0
[10, 20, 30].for(x => seen = seen + x)
print(toString(seen))

// 3. range bound to a val first → generic path, same result.
val r = range(0, 1000)
var total2 = 0i64
r.for(i => total2 = total2 + i)
print(toString(total2))
"#);
    assert_eq!(output, vec!["499500", "60", "499500"]);
}

// Regression (var-cell loop leak, typed record array variant): same as above but uses a typed
// array annotation and reads back a field to confirm no UAF corruption from the cell free.
#[test]
fn test_var_array_in_inline_loop_body_cell_freed_values_correct() {
    let output = run(r#"import { push } from "std/array"
import { range, for } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"
type Q = { "v": Int32 }
var sum = 0
range(0, 20).for(outer =>
  var arr: Q[] = []
  range(0, 100).for(i => push(arr, { "v": i }))
  var s = 0
  arr.for(q => s = s + q["v"])
  sum = sum + s
)
// Each outer iter: sum(0..99) = 4950; 20 outer * 4950 = 99000.
print(toString(sum))
"#);
    assert_eq!(output, vec!["99000"]);
}

// Regression (call-arg-box leak): passing a CONCRETE array to an AnyVal-typed param (`for`'s
// iterable) inside an outer loop boxes the array into a fresh TaggedVal* shell each outer
// iteration. The shell was never freed → one-box-per-iteration leak. Caller now frees the
// shell after the call. This runs the nested loop under churn; correctness here also guards
// against an over-eager shell free corrupting the borrowed array (double-free / wrong result).
#[test]
fn test_nested_for_over_concrete_array_arg_box() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

var k = 0
val xs = [1, 2, 3]
range(0, 5000).for(j => xs.for(s => k = k + 1))
print(toString(k))
"#);
    assert_eq!(output, vec!["15000"]);
}

#[test]
fn test_array_oob_error() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"

val arr = [1, 2, 3]
val x = arr[10]
print(toString(x))
"#);
    assert!(err.contains("out of bounds") || err.contains("index"), "got: {}", err);
}

/// Assigning a value outside the declared integer-literal union is a compile-time type error.
#[test]
fn test_int_lit_type_out_of_range_is_type_error() {
    let err = run_expect_err(r#"type DaysOfWeek = 0 | 1 | 2 | 3 | 4 | 5 | 6
val bad: DaysOfWeek = 9
"#);
    // The error should mention the expected union and the bad literal.
    assert!(
        err.contains("Expected type") && err.contains("9"),
        "expected out-of-range type error, got: {err}"
    );
}

#[test]
fn test_compound_base_index_place_narrows_through_if_null_test() {
    // Index-place null-narrowing through a COMPOUND base: `service["dates"]` is a record-field read
    // reaching an inner `{String:T}` map, and `if service["dates"][date] != null then
    // service["dates"][date]` must narrow the re-read to `T` (drop the safe-bracket `Null`). The
    // narrowing place is the full path `service -> "dates" -> date`, not just a top-level
    // identifier. Run end-to-end: an absent then a present key.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

type Dates = { String: Int32 }
type Service = { "name": String, "dates": Dates }

val lookup = (service: Service, date: String): Int32 =>
  return if service["dates"][date] != null then service["dates"][date]
  else 0 - 1

var d: Dates = {}
d["2026-06-13"] = 42
val s: Service = { "name": "bus", "dates": d }
print(toString(lookup(s, "2026-06-13")))
print(toString(lookup(s, "missing")))
"#);
    assert_eq!(output, vec!["42", "-1"]);
}

// ---------------------------------------------------------------------------
// ADR-015: ASSIGNMENT-based index-place narrowing. After a write of a non-null value to a stable
// index place `m[k]`, a later read of that SAME place narrows to the assigned (non-null) type —
// the `m[k] = m[k] ?? []; m[k].push(x)` idiom — until invalidated (reassign an identifier the path
// mentions, a write through the same base prefix, a call that could mutate the map, or block exit).
// Plus: stable nested place-path keys (`m[row["id"]]`) are admitted as narrowable places.
// ---------------------------------------------------------------------------

#[test]
fn test_assign_narrows_index_place_simple_key() {
    // After `m[k] = m[k] ?? []`, the re-read `m[k]` is the assigned non-null `String[]`, so
    // `m[k].push("x")` (which needs a non-null `String[]` receiver) type-checks and runs.
    let output = run(r#"import { print } from "std/io"
import { push, length } from "std/array"
import { toString } from "std/string"

val f = (m: { String: String[] }, k: String): Int32 =>
  m[k] = m[k] ?? []
  m[k].push("x")
  return length(m[k])

var m: { String: String[] } = {}
print(toString(f(m, "a")))
"#);
    assert_eq!(output, vec!["1"]);
}

#[test]
fn test_assign_narrows_index_place_nested_path_key() {
    // The same idiom keyed on a stable NESTED place-path (`m2[row["id"]]`): the key `row["id"]` is
    // itself a re-readable place, so the place canonicalizes and the narrowing applies. Runs the
    // `addTransfer`/`addLink` shape end-to-end.
    let output = run(r#"import { print } from "std/io"
import { push, length } from "std/array"
import { toString } from "std/string"

val f = (m2: { String: String[] }, row: AnyVal): Int32 =>
  m2[row["id"]] = m2[row["id"]] ?? []
  m2[row["id"]].push("x")
  return length(m2[row["id"]])

var m2: { String: String[] } = {}
val row = { "id": "k1" }
print(toString(f(m2, row)))
"#);
    assert_eq!(output, vec!["1"]);
}

#[test]
fn test_mixed_int_float_array_literal_widens_elements() {
    // A `[int, ..., float, ...]` literal unifies its element type to Float64 (the checker
    // widens via unify_types), so the array is stored in the FLAT f64 scalar repr. The
    // integer literal elements must be converted to f64 BEFORE the flat push — otherwise
    // codegen emitted `lin_flat_array_push_f64(ptr, i32 0)`, an i32 arg to an f64 push
    // ("Call parameter type does not match function signature"). Order must not matter, so
    // exercise int-first, float-first, and float-in-the-middle. Read elements back (sum and
    // direct index) to prove the int operands became the CORRECT floats, not bit garbage.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { reduce } from "std/iter"

val a = [0, -17, 3.14, 1000000]
print(toString(length(a)))                 // 4
print(toString(a[0]))                       // 0.0  (int element widened to float)
print(toString(a[1]))                       // -17.0
print(toString(a[3]))                       // 1000000.0
print(toString(reduce(a, 0.0, (acc, x) => acc + x)))  // 999986.14

val b = [3.0, 1, 2]                          // float first
print(toString(reduce(b, 0.0, (acc, x) => acc + x)))  // 6.0

val c = [1, 2, 3.0]                          // float last
print(toString(reduce(c, 0.0, (acc, x) => acc + x)))  // 6.0
"#);
    assert_eq!(
        output,
        vec!["4", "0.0", "-17.0", "1000000.0", "999986.14", "6.0", "6.0"]
    );
}

#[test]
fn test_flat_array_widening_bind() {
    // Binding a flat scalar array to a slot/return of a WIDER scalar element type is a genuine
    // representation change: a `UInt8[]` stores 1-byte elements, an `Int32[]` 4-byte elements.
    // Reinterpreting the same buffer would read 4 source bytes as one i32 on every INDEXED access
    // (the whole-array toString reads the runtime elem_tag and looked correct, but `arr[0]` used the
    // static dest stride). The fix MATERIALIZES a fresh dest-strided buffer, widening each element
    // (zext/sext/sitofp/fpext) at the coercion site — so indexed reads and the whole-array view AGREE.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
val bytes: UInt8[] = [10, 20, 30, 40]
val asInt: Int32[] = bytes.map((b: UInt8): Int32 => b)
print("whole: ${asInt.toString()}")   // [10, 20, 30, 40]
print("idx0: ${asInt[0].toString()}") // 10 (was 673059850 — 4 bytes read as one i32)
print("idx3: ${asInt[3].toString()}") // 40

// Int32[] -> Float64[]: each element converted via sitofp at the bind, both views agree.
val ints: Int32[] = [1, 2, 3]
val flts: Float64[] = ints.map((i: Int32): Float64 => i)
print("fidx: ${flts[1].toString()}")   // 2.0
print("fwhole: ${flts.toString()}")    // [1.0, 2.0, 3.0]
"#);
    assert_eq!(
        output,
        vec!["whole: [10, 20, 30, 40]", "idx0: 10", "idx3: 40", "fidx: 2.0", "fwhole: [1.0, 2.0, 3.0]"]
    );
}

#[test]
fn test_flat_array_index_set_inline() {
    // The flat-scalar index-assign (`arr[i] = x`) is INLINED in codegen when the element type is a
    // flat scalar AND the value type matches it: a bounds-checked raw store instead of boxing +
    // the cross-staticlib `lin_array_set`. Cover Int32 and Float64 in-bounds stores and read every slot
    // back (a store past the end faults: see `test_past_the_end_array_write_faults_for_every_array_kind`).
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

val a: Int32[] = [10, 20, 30, 40]
a[1] = 99            // in-bounds inline store
print(toString(a[0]))      // 10
print(toString(a[1]))      // 99
print(toString(a[3]))      // 40
print(toString(length(a))) // 4

val f: Float64[] = [1.5, 2.5, 3.5]
f[0] = 9.25
print(toString(f[0]))      // 9.25
print(toString(f[2]))      // 3.5
"#);
    assert_eq!(output, vec!["10", "99", "40", "4", "9.25", "3.5"]);
}

/// #881 (0c): an array write is positive-only, like a read. A negative index is the out-of-bounds
/// error for every array representation, through `[]=` and through `std/array.set`; it used to
/// address the element counted from the end.
#[test]
fn test_array_write_negative_index_is_out_of_bounds() {
    let prelude = r#"import { print } from "std/io"
import { toString } from "std/string"
import { set } from "std/array"
type R = { "a": Int32 }
type S = { "kind": "a", "v": Int32 } | { "kind": "b", "w": String }
val neg = (n: Int32): Int32 => 0 - n
"#;
    let cases = [
        ("flat Int32", "val a = [1, 2, 3]\na[neg(1)] = 9\nprint(toString(a))", "array index -1 out of bounds (len 3)"),
        ("flat Float64", "val a = [1.5, 2.5]\na[neg(2)] = 9.5\nprint(toString(a))", "array index -2 out of bounds (len 2)"),
        ("flat literal index", "val a = [1, 2, 3]\na[-1] = 9\nprint(toString(a))", "array index -1 out of bounds (len 3)"),
        ("flat UInt8", "val a: UInt8[] = [1u8, 2u8]\na[neg(1)] = 9u8\nprint(toString(a))", "array index -1 out of bounds (len 2)"),
        ("String[]", "val a = [\"x\", \"y\", \"z\"]\na[neg(1)] = \"q\"\nprint(toString(a))", "array index -1 out of bounds (len 3)"),
        ("record[]", "val a: R[] = [{ \"a\": 1 }, { \"a\": 2 }]\na[neg(1)] = { \"a\": 9 }\nprint(toString(a))", "array index -1 out of bounds (len 2)"),
        ("sum[]", "val a: S[] = [{ \"kind\": \"a\", \"v\": 1 }, { \"kind\": \"b\", \"w\": \"x\" }]\na[neg(1)] = { \"kind\": \"a\", \"v\": 9 }\nprint(toString(a))", "array index -1 out of bounds (len 2)"),
        ("union[]", "val a: (Int32 | String)[] = [1, \"y\", 3]\na[neg(3)] = 9\nprint(toString(a))", "array index -3 out of bounds (len 3)"),
        ("nested", "val a = [[1, 2], [3, 4]]\na[1][neg(1)] = 9\nprint(toString(a))", "array index -1 out of bounds (len 2)"),
        ("AnyVal", "val a: AnyVal = [1, \"y\"]\na[neg(1)] = 9\nprint(toString(a))", "array index -1 out of bounds (len 2)"),
        ("std/array.set", "val a = [1, 2, 3]\nset(a, neg(1), 9)\nprint(toString(a))", "array index -1 out of bounds (len 3)"),
        ("std/array.set String[]", "val a = [\"x\", \"y\"]\na.set(neg(1), \"q\")\nprint(toString(a))", "array index -1 out of bounds (len 2)"),
    ];
    for (name, body, want) in cases {
        let err = run_expecting_fault(&format!("{prelude}{body}\n"));
        assert!(err.contains(want), "{name}: expected `{want}`, got: {err}");
    }
    // The packed sum-array read is positive-only too.
    let err = run_expecting_fault(&format!(
        "{prelude}val a: S[] = [{{ \"kind\": \"a\", \"v\": 1 }}, {{ \"kind\": \"b\", \"w\": \"x\" }}]\nprint(toString(a[neg(1)]))\n"
    ));
    assert!(err.contains("array index -1 out of bounds (len 2)"), "sum[] read: {err}");
}

#[test]
fn test_array_length_inline_reloads_after_mutation() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { for, range } from "std/iter"

type P = { "a": Int64, "b": Int64 }
type Box = { "xs": Int64[] }

val grow = (a: Int64[]): Null =>
  push(a, 99)
  null

val empty: Int64[] = []
print(toString(length(empty)))

val xs: Int64[] = []
range(0, 5).for(i => push(xs, i))
print(toString(length(xs)))

val before = length(xs)
grow(xs)
val after = length(xs)
print("${before} ${after}")

val ys: Int64[] = []
var n: Int64 = 0
range(0, 3).for(i =>
  push(ys, i)
  n = n + length(ys)
)
print(toString(n))

val ps: P[] = []
push(ps, { "a": 1, "b": 2 })
push(ps, { "a": 3, "b": 4 })
print(toString(length(ps)))

val mixed: AnyVal[] = [1, "two", 3.0]
print(toString(length(mixed)))

val bx: Box = { "xs": [7, 8, 9] }
print(toString(length(bx["xs"])))

val sumRec = (a: Int64[], i: Int32, acc: Int64): Int64 =>
  return if i >= length(a) then
    acc
  else
    sumRec(a, i + 1, acc + a[i])
print(toString(sumRec(xs, 0, 0)))
"#);
    assert_eq!(output, vec!["0", "5", "5 6", "6", "2", "3", "3", "109"]);
}

#[test]
fn test_combinator_optional_index_param() {
    // The iterator combinators OPTIONALLY pass a 0-based Int32 SOURCE index as a trailing
    // callback parameter (`(item, i) => …`); a 1-arg callback stays valid (backward compatible).
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter, for, reduce, find, takeWhile, dropWhile } from "std/iter"

// map with index, and 1-arg map regression
print(toString(["a", "b", "c"].map((x, i) => i)))
print(toString([1, 2, 3].map(x => x * 2)))
// for accumulates "${i}:${x}"
["a", "b"].for((x, i) => print("${i}:${x}"))
// filter index is SOURCE position (keeps 10, 30 at indices 0, 2)
print(toString([10, 20, 30, 40].filter((x, i) => i % 2 == 0)))
// reduce 3-arg: 0 + 0 + 1 + 2 = 3
print(toString([1, 1, 1].reduce(0, (acc, x, i) => acc + i)))
// reduce 2-arg regression: 1 + 2 + 3 = 6
print(toString([1, 2, 3].reduce(0, (acc, x) => acc + x)))
// derived combinator with a 2-arg callback
print(toString([10, 20, 30].find((x, i) => i == 2)))
// takeWhile / dropWhile index correctness
print(toString([5, 6, 7, 8].takeWhile((x, i) => i < 2)))
print(toString([5, 6, 7, 8].dropWhile((x, i) => i < 2)))
"#);
    assert_eq!(
        output,
        vec![
            "[0, 1, 2]", "[2, 4, 6]", "0:a", "1:b", "[10, 30]", "3", "6", "30", "[5, 6]", "[7, 8]",
        ]
    );
}

#[test]
fn test_combinator_index_param_non_int32_annotation_is_error() {
    // An explicitly-annotated index parameter must be Int32; any other annotation is a compile
    // error. Both the PREFIX form `map([..], (x, i: String) => x)` and the DOT form
    // `[..].map((x, i: String) => x)` reject — the dot path now runs the same argument-
    // compatibility loop as the prefix path, so the wrong `String` index annotation is no longer
    // silently ignored.
    let err = run_expect_err(r#"import { print } from "std/io"
import { map } from "std/iter"
print(map([1, 2, 3], (x, i: String) => x))
"#);
    assert!(
        err.contains("Int32"),
        "expected an Int32-index diagnostic (prefix form), got: {}",
        err
    );

    // DOT form: previously slipped past the type check; now rejected.
    let err_dot = run_expect_err(r#"import { print } from "std/io"
import { map } from "std/iter"
import { toString } from "std/string"
print(toString([1, 2, 3].map((x, i: String) => x)))
"#);
    assert!(
        err_dot.contains("Int32"),
        "expected an Int32-index diagnostic (dot form), got: {}",
        err_dot
    );

    // The dedicated diagnostic surfaces when the callback is checked against an explicit
    // `(T, Int32) => …` expected type that is NOT swallowed by the combinator-arg fallback.
    let err2 = run_expect_err(r#"
val apply = (f: (Int32, Int32) => Int32) => f(1, 2)
val r = apply((x, i: String) => x)
"#);
    assert!(
        err2.contains("index parameter of an iterator callback must be Int32")
            || err2.contains("Int32"),
        "got: {}",
        err2
    );
}

// A tuple (tagged elements) assigned to a packed numeric array (`Float64[]`, `Int32[]`) is
// converted to a fresh flat buffer at every boundary.
#[test]
fn test_tuple_converts_to_flat_numeric_array() {
    let output = run(r#"import { print } from "std/io"
import { map, reduce } from "std/iter"
import { length } from "std/array"
type Box = { "xs": Float64[] }
val mk = (): [Float64, Float64] => [1.5, 2.5]
val mk3 = (): [Int32, Int32, Int32] => [7, 8, 9]
val sum = (xs: Float64[]): Float64 => xs.reduce(0.0, (a, x) => a + x)
val asArr = (): Float64[] => mk()
val a: Float64[] = mk()
print(a[1])
print(a.length())
val i: Int32[] = mk3()
print(i[2])
print(i.length())
print(sum(mk()))
print(asArr()[0])
val b: Box = { "xs": mk() }
print(b["xs"][1])
print(b["xs"].length())
print(a.map(x => x * 2.0)[0])
"#);
    assert_eq!(output, vec!["2.5", "2", "9", "3", "4.0", "1.5", "2.5", "2", "3.0"]);
}

// A tuple held in a variable converts (rather than aliases) at array-element, reassignment,
// union-member and widening-argument boundaries, and stays usable afterwards.
#[test]
fn test_tuple_converts_to_flat_numeric_array_other_boundaries() {
    let output = run(r#"import { print } from "std/io"
import { length } from "std/array"
val t: [Float64, Float64] = [1.5, 2.5]
val nested: Float64[][] = [t, t]
print(nested[1][1])
var v: Float64[] = [0.0]
v = t
print(v[1])
val u: Float64[] | Null = t
print(u[0])
val f = (xs: Float64[]) => xs.length()
print(f(t) + f(t))
val k: [Int32, Int32] = [4, 5]
val g = (xs: Int64[]): Int64 => xs[1]
print(g(k))
print(t[1])
print(k[0])
"#);
    assert_eq!(output, vec!["2.5", "2.5", "1.5", "4", "5", "2.5", "4"]);
}

// Arity mismatch against a fixed-length array type is a compile-time error.
#[test]
fn test_fixed_length_array_arity_mismatch() {
    let result = run_expect_err(r#"val p: [String, Int32] = ["only-one"]
print("unreachable")
"#);
    assert!(
        result.contains("2-element") || result.contains("element"),
        "expected an arity error, got: {result}"
    );
}

// Tuple return with arity mismatch in function body is a type error.
#[test]
fn test_tuple_return_arity_mismatch() {
    let result = run_expect_err(r#"val f = (): [Int32, String] => [1]
"#);
    assert!(
        result.contains("2-element") || result.contains("element"),
        "expected arity error, got: {result}"
    );
}

// Tuple return with element type mismatch in function body is a type error.
#[test]
fn test_tuple_return_type_mismatch() {
    let result = run_expect_err(r#"val f = (): [Int32, String] => [1, 2]
"#);
    assert!(
        result.contains("String") || result.contains("type"),
        "expected type error, got: {result}"
    );
}

#[test]
fn test_array_allocate_filled() {
    // Regression: arrayAllocateFilled used to ignore the fill value and return all-null
    // (the generic fill path re-wrapped the already-boxed AnyVal arg in a NULL-tagged box).
    // It must now fill every slot with the value — scalars, strings, and heap values alike,
    // and a heap fill must not double-free when the array drops (each slot owns a reference).
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { arrayAllocateFilled, arrayAllocate, set, length } from "std/array"

print(arrayAllocateFilled(3, 0).toString())
print(arrayAllocateFilled(2, "x").toString())
print(arrayAllocateFilled(3, [1, 2]).toString())
print(toString(length(arrayAllocateFilled(0, 9))))

val buf = arrayAllocate(3)
set(buf, 0, "a")
print(buf.toString())
"#);
    assert_eq!(
        output,
        vec![
            "[0, 0, 0]",
            "[\"x\", \"x\"]",
            "[[1, 2], [1, 2], [1, 2]]",
            "0",
            "[\"a\", null, null]",
        ]
    );
}

#[test]
fn test_array_allocate_filled_flat_scalar_annotated() {
    // Regression: `val a: Int32[] = arrayAllocateFilled(n, v)` (a CONCRETE scalar element type
    // via an annotation) must allocate a FLAT unboxed array, matching the flat read path. The
    // wrapper used to be `(n, fill: AnyVal): AnyVal` — erasing the element type, so it always built
    // a TAGGED array while the `Int32[]`-typed reader read it flat, reinterpreting 16-byte
    // TaggedVal slots as packed scalars (garbage). Making the wrapper generic (`<T>(n, fill: T):
    // T[]`) lets the concrete element type reach the allocator. Covers fill, in-place `set`, and
    // a wider scalar (Int64) so a slot-size mismatch would corrupt neighbours.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { arrayAllocateFilled, set } from "std/array"

val a: Int32[] = arrayAllocateFilled(4, 7)
set(a, 1, 99)
print("${toString(a[0])},${toString(a[1])},${toString(a[2])},${toString(a[3])}")

val b: Float64[] = arrayAllocateFilled(2, 1.5)
set(b, 0, 2.5)
print("${toString(b[0])},${toString(b[1])}")

val c: Int64[] = arrayAllocateFilled(2, 7i64)
set(c, 0, 5000000000i64)
print("${toString(c[0])},${toString(c[1])}")
"#);
    assert_eq!(output, vec!["7,99,7,7", "2.5,1.5", "5000000000,7"]);
}

#[test]
fn test_index_assign() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val hasBeenSeen: { String: Boolean } = { "Linus": false }
val name = "Linus"
hasBeenSeen[name] = true
print(toString(hasBeenSeen[name]))

val arr = [1, 2, 3]
arr[1] = 99
print(toString(arr[1]))
"#);
    assert_eq!(output, vec!["true", "99"]);
}

// std/iter unification (Stage 3/4): concat two streams (3 lines each = 6), counted via reduce.
#[test]
fn test_stream_iter_concat() {
    let inp = std::env::temp_dir().join(format!("lin_ctest_cat_{}.txt", std::process::id()));
    let _ = fs::remove_file(&inp);
    fs::write(&inp, "a\nb\nc").unwrap();
    let inp_s = inp.display().to_string();
    let output = run(&format!(r#"import {{ print }} from "std/io"
import {{ readStream, lines }} from "std/stream"
import {{ concat, reduce }} from "std/iter"

val a = readStream("{inp_s}")
val b = readStream("{inp_s}")
val out = match a
  is Error => "ea"
  else => match b
    is Error => "eb"
    else =>
      val n = a.lines().concat(b.lines()).reduce(0, (acc, l) => acc + 1)
      match n
        is Error => "drive-error"
        else => "n=${{n}}"
print(out)
"#));
    let _ = fs::remove_file(&inp);
    assert_eq!(output, vec!["n=6"]);
}

// Reading a PACKED sealed-record array through an `AnyVal` view, then unboxing a scalar field out of
// the dynamic index read, used to leak ~104 B/call (a LINEAR per-call leak, exit 0, no UAF):
//   (1) `val j: AnyVal = ps` materialized a fresh tagged `Object[]` view of the packed `P[]` but the
//       binding-coercion ALSO dropped the source sealed array's ownership (assuming the box took
//       its +1), orphaning the packed array's header + element buffer (~88 B/call).
//   (2) the function-body return path KEPT the raw pre-coercion box (`raw_ret`) unconditionally,
//       which is correct only for a concrete→union SHELL-box (the box wraps `raw_ret`); for the
//       REVERSE unbox (`AnyVal` body returned as `Int32`: `j[0]["x"]`) the scalar result does NOT own
//       the box, so keeping it orphaned the fresh +1 TaggedVal (~16 B/call) — a generic dynamic
//       field/index-read leak, not sealed-specific.
// The leak itself is gated by the ASan harness; this test guards the CORRECTNESS of both shapes (a
// wrong RC release would corrupt the result or crash).
#[test]
fn test_json_view_packed_array_read_round_trip() {
    // Sealed packed P[] read through an AnyVal view, scalar field unboxed out (fix #1 + #2).
    let sealed_view = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type P = { "x": Int32, "y": Int32 }
val once = (i: Int32): Int32 =>
  val ps: P[] = [{ "x": i, "y": 2 }, { "x": 3, "y": 4 }]
  val j: AnyVal = ps
  return j[0]["x"]
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc else loop(i + 1, n, acc + once(i))
print(toString(loop(0, 10, 0)))
"#);
    assert_eq!(sealed_view, vec!["45"]);

    // Pure-AnyVal object field unboxed to a scalar return (fix #2 in isolation, no sealed array).
    let pure_json = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val once = (i: Int32): Int32 =>
  val j: AnyVal = { "x": i, "y": 2 }
  return j["x"]
val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc else loop(i + 1, n, acc + once(i))
print(toString(loop(0, 10, 0)))
"#);
    assert_eq!(pure_json, vec!["45"]);
}

#[test]
fn test_nested_array_type_postfix() {
    // Regression: the postfix `[]` type suffix must repeat for nested arrays. `T[][]` is
    // `Array(Array(T))`; a single `if` only matched one `[]`, so `Int32[][]` / `UInt8[][]`
    // failed to parse ("expected Eq, got LBracket"). The `Array<Array<T>>` generic form
    // already worked; the postfix form must too.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

val a: Int32[][] = [[1, 2], [3, 4]]
val b: UInt8[][] = [[255], [0, 128]]
val c: String[][][] = [[["x"]]]
print(toString(a[1][0]))
print(toString(length(b)))
print(c[0][0][0])
"#);
    assert_eq!(out, vec!["3", "2", "x"]);
}

#[test]
fn test_uint8_flat_array_index_assign() {
    // In-place index assignment on a flat UInt8 array writes through to the raw buffer.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val buf: UInt8[] = [1, 2, 255]
buf[1] = 200
print(toString(buf[1]))
print(toString(buf))
"#);
    assert_eq!(out, vec!["200", "[1, 200, 255]"]);
}

#[test]
fn test_int8_flat_array_negatives() {
    // Int8[] stores signed bytes; negative literals round-trip. Regression: a `-` immediately
    // after `[` (no space) must lex as a negative literal — `[-1, ...]` — not a `0 - 1`
    // subtraction (which types as Int32 and fails to narrow to Int8). Both spacings now work.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val nospace: Int8[] = [-1, -128, 127]
print(toString(nospace[0]))
print(toString(nospace[1]))
val space: Int8[] = [ -2, 100]
print(toString(space[0]))
"#);
    assert_eq!(out, vec!["-1", "-128", "-2"]);

    // The fix must NOT turn index-position subtraction into a literal: `a[i-1]` and `a[i - 1]`
    // still subtract (the `-` follows `i`, not `[`).
    let idx = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val a = [10, 20, 30]
val i = 2
print(toString(a[i-1]))
print(toString(a[i - 1]))
"#);
    assert_eq!(idx, vec!["20", "20"]);
}

#[test]
fn test_uint32_flat_array_equality() {
    // Structural equality over flat UInt32 arrays (exercises lin_flat_array_eq_u32).
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val a: UInt32[] = [1, 4294967295]
val b: UInt32[] = [1, 4294967295]
val c: UInt32[] = [1, 3]
print(toString(a == b))
print(toString(a == c))
"#);
    assert_eq!(out, vec!["true", "false"]);
}

#[test]
fn test_uint8_flat_array_equality() {
    // Structural equality over flat UInt8 arrays (exercises lin_flat_array_eq_u8).
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val a: UInt8[] = [1, 2]
val b: UInt8[] = [1, 2]
val c: UInt8[] = [1, 3]
print(toString(a == b))
print(toString(a == c))
"#);
    assert_eq!(out, vec!["true", "false"]);
}

#[test]
fn test_uint8_literal_out_of_range_rejected() {
    // A suffixless integer literal that does not fit the target small-integer type's range
    // is a compile-time error (spec §21 context-typed literal + range check).
    let err = run_expect_err(r#"import { print } from "std/io"
val bad: UInt8[] = [256]
print("unreachable")
"#);
    assert!(
        err.contains("out of range for type UInt8"),
        "expected an out-of-range literal error, got:\n{}",
        err
    );
}

#[test]
fn test_int8_scalar_out_of_range_rejected() {
    // Scalar literal range check for a signed small integer.
    let err = run_expect_err(r#"import { print } from "std/io"
val bad: Int8 = -129
print("unreachable")
"#);
    assert!(
        err.contains("out of range for type Int8"),
        "expected an out-of-range literal error, got:\n{}",
        err
    );
}

#[test]
fn test_smallint_binop_literal_out_of_range_rejected() {
    // A bare literal operand that doesn't fit the small-int operand's range in an arithmetic
    // op is a compile-time error (the literal is context-typed to the operand width).
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"

val a: UInt8 = 250
print(toString(a + 300))
"#);
    assert!(
        err.contains("out of range for type UInt8"),
        "expected an out-of-range literal error in a small-int binop, got:\n{}",
        err
    );
}

#[test]
fn test_for_element_box_flat_array_churn_correct() {
    // Regression for the for-element-ARGUMENT box leak. Each `for` iteration boxes the flat
    // Int32 element into a fresh `TaggedVal*` for the AnyVal callback param; that per-iteration box
    // was leaked (~36 B/iter). The fix reclaims the box shell every iteration via
    // `lin_tagged_free_box_if_distinct` (skipping when the callback returned that very box, e.g.
    // an identity body). Over 50000 iterations correctness must be unaffected: a wrong (double)
    // free would abort or corrupt the accumulator. sum(0..50000) = 50000*49999/2 = 1249975000.
    let out = run(r#"import { range, for } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"

var s = 0
range(0, 50000).for(i => s = s + i)
print(toString(s))
"#);
    assert_eq!(out, vec!["1249975000"]);
}

#[test]
fn test_concat_preserves_flat_element_type() {
    // concat dispatches on element type: two flat UInt8[] yield a flat UInt8[], so a
    // byte-level consumer (u32FromBe reads `(*arr).data as *const u8`) sees packed bytes.
    // Previously concat always built a TAGGED array (16-byte elements), so u32FromBe read
    // TaggedVal bytes and decoded garbage (e.g. 33554432 instead of 2864434397).
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { concat } from "std/iter"
import { u32FromBe } from "std/bytes"

val a: UInt8[] = [170, 187]
val b: UInt8[] = [204, 221]
val c = concat(a, b)
print(toString(length(c)))          // 4
print(toString(c[0]))               // 170 (element access)
print(toString(u32FromBe(c, 0)))    // 2864434397 = 0xAABBCCDD (byte-level read)

val ia: Int32[] = [10, 20]
print(toString(concat(ia, [30, 40])[2]))   // 30 (Int32[] stays flat)

val sa = ["x", "y"]
print(concat(sa, ["z"])[2])         // z (tagged stays tagged)

val flat: UInt8[] = [1, 2]
print(toString(concat(flat, ["a"])[0]))  // 1 (mixed → tagged, value preserved)
"#);
    assert_eq!(out, vec!["4", "170", "2864434397", "30", "z", "1"]);
}

#[test]
fn test_index_assign_evaluates_to_assigned_value() {
    // Spec §8 / §27 rule 8: an assignment expression evaluates to the assigned value. This held
    // for `var x = v` (`LocalSet`) but `m[k] = v` (`IndexSet`) wrongly evaluated to `Null`. Now an
    // index/field assignment can be the value of an `if` branch / block tail, so the memoizing
    // cache idiom `if m[k] == null then m[k] = compute() else m[k]` type-checks and returns the
    // stored value directly — no intermediate `val` needed.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { split } from "std/string"
import { parseInt32 } from "std/number"

val createTimeParser = () =>
  val timeCache: { String: Int32 } = {}
  return (time: String): Int32 =>
    return if timeCache[time] == null then
      val [hh, mm, ss] = time.split(":")
      timeCache[time] = parseInt32(hh) * 60 * 60 + parseInt32(mm) * 60 + parseInt32(ss)
    else
      timeCache[time]

val parse = createTimeParser()
print(toString(parse("01:02:03")))
print(toString(parse("01:02:03")))
print(toString(parse("00:01:00")))
"#);
    assert_eq!(out, vec!["3723", "3723", "60"]);
}

#[test]
fn test_index_read_on_var_array_borrows_and_inlines() {
    // Two optimizations on the flat scalar-array read path, both visible in `scan`:
    //  1. RC-elision (borrowed base): reading an element from a module-`var` (global) array must
    //     NOT retain/release the array — the read borrows it; the global outlives the read.
    //  2. Inline flat read: the element load is emitted INLINE (len-load + bounds check + data
    //     load), not a `call lin_flat_array_get_i32` — the runtime accessor can't be inlined by
    //     LLVM (separate staticlib, no LTO), so a call per element dominated tight loops.
    // Together these were the linear-scan-PQ hot path: `pqDist[j] < pqDist[best]` was 2 retain +
    // 2 release + 2 calls per element; it is now plain loads.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_borrow_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_borrow_{}", id));
    let ll_path = bin_path.with_extension("ll");

    fs::write(&src_path, r#"import { print } from "std/io"
import { toString } from "std/string"
import { arrayAllocateFilled, set } from "std/array"
var a = arrayAllocateFilled(8, 0)
set(a, 3, 9)
val scan = (j: Int32, best: Int32): Int32 =>
  return if j >= 8 then best
  else if a[j] < a[best] then scan(j + 1, j)
  else scan(j + 1, best)
print(toString(scan(1, 0)))
"#).unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr));

    let ll = fs::read_to_string(&ll_path).expect("LLVM IR not emitted");
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(&ll_path);

    // Isolate the scan function body and assert it borrows (no RC on the array) AND reads the
    // element INLINE — the fast path is a direct load (`flat_get_ok` block + `flat_elem_p` GEP),
    // not a `call lin_flat_array_get_i32`. The runtime accessor only appears on the cold OOB path
    // (`flat_get_oob`), so a `call` to it inside the function is allowed but must NOT be on the
    // straight-line read path.
    let start = ll.find("define internal i32 @scan(").expect("missing scan fn");
    let body = &ll[start..];
    let end = body.find("\n}").map(|e| e + 2).unwrap_or(body.len());
    let body = &body[..end];
    assert!(body.contains("flat_get_ok") && body.contains("flat_elem_p"),
        "scan must read the flat array INLINE (fast-path load), got:\n{}", body);
    // The only `lin_flat_array_get_i32` reference may be the cold OOB fault path; the fast path
    // must be inline loads, so every such call sits in a `flat_get_oob` block.
    assert!(!body.contains("lin_rc_retain") && !body.contains("lin_array_release"),
        "scan must NOT retain/release the borrowed var array, got:\n{}", body);
}

#[test]
fn test_inline_flat_read_index_semantics() {
    // The inlined flat read must preserve exact semantics: in-bounds reads and the boundary
    // indices `0` / `len-1`. `[]` is positive-only — negative indices trap (tested separately).
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { arrayAllocateFilled, set } from "std/array"
val a: Int32[] = arrayAllocateFilled(4, 0)
set(a, 0, 10)
set(a, 1, 20)
set(a, 3, 40)
print("${toString(a[0])} ${toString(a[3])} ${toString(a[1])}")
"#);
    // a[0]=10, a[3]=40, a[1]=20
    assert_eq!(out, vec!["10 40 20"]);
}

#[test]
fn test_inline_flat_read_oob_still_faults() {
    // The inlined fast path's bounds check must still fault on out-of-bounds (spec §6.1), with the
    // same message the runtime accessor produced (the cold path defers to it). A non-zero exit +
    // the "out of bounds" diagnostic on stderr proves the inline bounds check fires.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_oob_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_oob_{}", id));
    fs::write(&src_path, r#"import { print } from "std/io"
import { toString } from "std/string"
import { arrayAllocateFilled } from "std/array"
val a: Int32[] = arrayAllocateFilled(3, 7)
print(toString(a[5]))
"#).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr));
    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    let _ = fs::remove_file(&bin_path);
    assert!(!run_out.status.success(), "out-of-bounds read must fault (non-zero exit)");
    let stderr = String::from_utf8_lossy(&run_out.stderr);
    assert!(stderr.contains("out of bounds"),
        "expected an out-of-bounds runtime fault, got stderr:\n{}", stderr);
}

#[test]
fn test_flat_array_negative_index_traps() {
    // `[]` is positive-only: a negative index on a flat-scalar array must TRAP (exit != 0 +
    // "out of bounds" on stderr), not silently wrap to the last element. Use .at() for
    // negative/safe access instead.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_negidx_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_negidx_{}", id));
    fs::write(&src_path, r#"import { print } from "std/io"
import { toString } from "std/string"
import { arrayAllocateFilled } from "std/array"
val a: Int32[] = arrayAllocateFilled(3, 7)
var idx = -1
print(toString(a[idx]))
"#).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr));
    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    let _ = fs::remove_file(&bin_path);
    assert!(!run_out.status.success(), "negative [] index must trap (non-zero exit)");
    let stderr = String::from_utf8_lossy(&run_out.stderr);
    assert!(stderr.contains("out of bounds"),
        "expected a runtime OOB fault for negative [] index, got stderr:\n{}", stderr);
}

#[test]
fn test_borrowed_index_read_write_loops_are_correct() {
    // Behavioural guard for the borrowed Index / IndexSet container base: a global-`var` array
    // read in a loop, and direct `arr[i] = v` writes through a global-var array, must produce
    // correct results (the borrow must not drop/alias the container). Mirrors the dijkstra
    // pq-array access pattern that motivated the optimization.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { arrayAllocateFilled } from "std/array"
import { for } from "std/iter"

var a = arrayAllocateFilled(5, 0)
// direct index-set writes through the global-var array
var i = 0
[10, 20, 30, 40, 50].for(v =>
  a[i] = v
  i = i + 1
)
// repeated borrowed reads in a recursive scan
val sumFrom = (j: Int32, acc: Int32): Int32 =>
  return if j >= 5 then acc else sumFrom(j + 1, acc + a[j])
print(toString(a[0]))
print(toString(a[4]))
print(toString(sumFrom(0, 0)))
"#);
    assert_eq!(out, vec!["10", "50", "150"]);
}

#[test]
fn test_combinator_over_non_array_json_is_safe_noop() {
    // Regression: a `for`/`filter`/`map`/`reduce` over a statically-`AnyVal` value whose RUNTIME value
    // is NOT an array (here an Object) must NOT misread the non-array payload as a `LinArray`.
    //
    // The combinator loop used `lin_length_dyn` for its bound (which reports an Object's KEY COUNT)
    // and then blindly unboxed the AnyVal pointer and read it through `lin_array_get_tagged` — so for
    // a 2-key object it ran 2 iterations, dereferencing the `LinObject` as a `LinArray` (UB:
    // "misaligned pointer dereference: address must be a multiple of 0x4 but is 0x41" — a string byte
    // read as an i32 flat-array buffer). This was the docs-builder crash: an `ls()` error object
    // (`{ "type": "error", ... }`) flowed into `allFiles.filter(...)` because the builder's guard
    // checked for "failure" not "error". The fix bounds the combinator loop with `lin_iterable_length`
    // (array length, else 0), so iterating a non-array AnyVal is a clean no-op and the result is empty.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { filter, map, reduce, for } from "std/iter"
import { contains } from "std/string"
val mkObj = (): AnyVal => { "type": "error", "message": "boom" }
val v = mkObj()
val kept = v.filter(x => contains(x, "a"))
print(toString(length(kept)))
val mapped = v.map(x => x)
print(toString(length(mapped)))
val total = v.reduce(0, (acc, x) => acc + 1)
print(toString(total))
var n = 0
v.for(x => n = n + 1)
print(toString(n))
"#);
    assert_eq!(out, vec!["0", "0", "0", "0"]);
}

#[test]
fn test_index_sig_single_entry_still_valid() {
    // A genuine single-entry index-signature `{ StopID: Value }` must NOT trigger the hint.
    let (ok, output) = check_source(
        r#"type StopID = String
type M = { StopID: UInt32 }
val m: M = {}
"#,
    );
    assert!(
        ok,
        "expected a single-entry index-sig to parse cleanly, but got:\n{}",
        output
    );
}

#[test]
fn test_index_sig_nested_value_still_valid() {
    // A nested index-sig value `{ A: { B: C } }` must NOT trigger the hint — the inner brace is
    // the value type, not a second bare-keyed field.
    let (ok, output) = check_source(
        r#"type A = String
type B = String
type M = { A: { B: UInt32 } }
val m: M = {}
"#,
    );
    assert!(
        ok,
        "expected a nested index-sig type to parse cleanly, but got:\n{}",
        output
    );
}

#[test]
fn test_stream_affine_concat_then_reuse_of_either_arg_rejected() {
    // `concat` takes TWO streams; BOTH are moved into the ConcatSource. Reusing EITHER arg
    // afterwards is a use-after-move — the per-argument consume rule must mark both, not just arg0.
    let reuse_second = r#"import { stdinStream } from "std/io"
import { concat } from "std/iter"
import { collect } from "std/stream"
val a: Stream = stdinStream()
val b: Stream = stdinStream()
val c: Stream = a.concat(b)
val reuse: AnyVal = b.collect()
"#;
    let (ok, out) = check_source(reuse_second);
    assert!(!ok, "concat then reuse of the SECOND arg must be rejected:\n{}", out);
    assert!(
        out.contains("used after it was consumed"),
        "rejection should be the affine use-after-move error:\n{}",
        out
    );

    let reuse_first = r#"import { stdinStream } from "std/io"
import { concat } from "std/iter"
import { collect } from "std/stream"
val a: Stream = stdinStream()
val b: Stream = stdinStream()
val c: Stream = a.concat(b)
val reuse: AnyVal = a.collect()
"#;
    let (ok, out) = check_source(reuse_first);
    assert!(!ok, "concat then reuse of the FIRST arg must be rejected:\n{}", out);
    assert!(
        out.contains("used after it was consumed"),
        "rejection should be the affine use-after-move error:\n{}",
        out
    );
}

#[test]
fn test_stream_affine_single_use_chain_and_arrays_unaffected() {
    // POSITIVE: a single-use pipeline chain passes (each stage consumes the PREVIOUS stage's fresh
    // value, which is not a reuse of an already-moved binding).
    let chain = r#"import { stdinStream } from "std/io"
import { lines, drain } from "std/stream"
import { map } from "std/iter"
val s: Stream = stdinStream()
val r: Null | Error = s.lines().map(x => x).drain()
"#;
    let (ok, out) = check_source(chain);
    assert!(ok, "single-use stream chain must pass:\n{}", out);

    // POSITIVE: arrays/iterators are COMPLETELY unaffected — an array may be reused freely across
    // any combinator, including concat, with no affine restriction.
    let arrays = r#"import { print } from "std/io"
import { map, filter, reduce, concat } from "std/iter"
import { length } from "std/array"
val a: Int32[] = [1, 2, 3]
val b: Int32[] = a.map(x => x + 1)
val c: Int32[] = a.filter(x => x > 1)
val d: Int32 = a.reduce(0, (acc, x) => acc + x)
val e: Int32[] = a.concat([4, 5])
val f: Int32[] = a.map(x => x * 2)
print(length(a))
"#;
    let (ok, out) = check_source(arrays);
    assert!(ok, "array combinator chains must be unaffected (free reuse):\n{}", out);
}

// ============================================================================
// D3b: anon-structural non-param slot project-copy.
// A WIDER unsealed boxed object flowing into a NARROWER unsealed object slot (array element,
// map value) must PROJECT-COPY — building a fresh LinObject with only the slot's fields,
// severing sharing and dropping extra fields. Exact-shape pass-through (F_src == F_slot) must
// NOT copy (no projection when fields are identical).
// ============================================================================

// D3b: boxed wide source pushed into a narrower-typed array slot → extras dropped, mutation severed.
#[test]
fn test_d3b_array_elem_boxed_projects() {
    let out = run(r#"import { print } from "std/io"
import { push } from "std/array"
val main = () =>
  val jx: AnyVal = 0
  val wide = { "type": "orig", "extra": 42, "blob": jx }
  var arr: { "type": String }[] = []
  push(arr, wide)
  wide["type"] = "changed"
  print("elem=${arr[0]["type"]} extras_dropped=${arr[0]["extra"] ?? "null"}")
main()
"#);
    // D3b: projection severs sharing (elem stays "orig") and drops "extra" field.
    assert_eq!(out, vec!["elem=orig extras_dropped=null"]);
}

// A tuple literal pushed onto a tuple-array accumulator is directed against the determined tuple
// element type instead of being inferred as a unioned array.
#[test]
fn test_push_tuple_literal_onto_tuple_array() {
    let output = run(r#"import { print } from "std/io"
import { push } from "std/array"
val acc: [String, Int64][] = []
acc.push(["x", 5])
acc.push(["y", 5000000000])
print(acc)
print(acc[1][1] + 1)
"#);
    assert_eq!(output, vec![r#"[["x", 5], ["y", 5000000000]]"#, "5000000001"]);
}

// ── Regression guards for the three bugs std/csv used to work around (now FIXED) ──────────────────
// These three patterns were the documented justification for std/csv keeping `AnyVal` types,
// hand-rolled recursion, and single-shape returns. The underlying compiler bugs have since been
// fixed; these tests lock the fixed behaviour so the csv workaround removals can't silently regress.

/// Bug A: indexing a typed nested array (`String[][]`) and passing the element into a function's
/// typed `String[]` parameter used to crash in native codegen. Must now run correctly.
#[test]
fn test_typed_reindex_into_typed_param_regression() {
    let output = run(r#"import { print } from "std/io"
import { push, length } from "std/array"
import { toString } from "std/string"
val take = (row: String[]): String => row[0]
val consume = (out: String[], parsed: String[][], i: Int32, n: Int32): Null =>
  return if i >= n then null
  else
    push(out, take(parsed[i]))
    consume(out, parsed, i + 1, n)
val parsed: String[][] = [["a", "b"], ["c", "d"], ["e", "f"]]
val out: String[] = []
consume(out, parsed, 0, 3)
print(toString(out))
"#);
    assert_eq!(output, vec![r#"["a", "c", "e"]"#]);
}

#[test]
fn test_non_null_int_array_index_still_works() {
    // Plain Int32 literal and a non-null Int32 binding must continue to work unaffected.
    let output = run(
        r#"import { print } from "std/io"
val xs: Int32[] = [10, 20, 30]
val i: Int32 = 1
print(xs[0])
print(xs[i])
"#,
    );
    assert_eq!(output, vec!["10", "20"]);
}

#[test]
fn test_run_array_of_suites_runs_every_suite_and_fails_on_any_failure() {
    let (ok, stderr) = run_test_human(
        r#"import { expect, toBe, test, suite, run } from "std/test"

val a = suite("a", [test("good", () => [expect(1).toBe(1)])])
val b = suite("b", [test("bad", () => [expect(1).toBe(2)])])

run([a, b])
"#,
    );
    assert!(!ok, "a failing test in the second suite must fail the file; got:\n{}", stderr);
    assert!(stderr.contains("ok  good"), "first suite must run; got:\n{}", stderr);
    assert!(stderr.contains("FAIL  bad"), "second suite must run; got:\n{}", stderr);
}

#[test]
fn test_run_array_of_passing_suites_counts_every_test() {
    let (ok, stderr) = run_test_human(
        r#"import { expect, toBe, test, suite, run } from "std/test"

val a = suite("a", [test("one", () => [expect(1).toBe(1)])])
val b = suite("b", [test("two", () => [expect(2).toBe(2)]), test("three", () => [expect(3).toBe(3)])])

run([a, b])
"#,
    );
    assert!(ok, "all-passing suites must pass; got:\n{}", stderr);
}

#[test]
fn test_unsigned_array_index_zero_extends() {
    // Unsigned indexes >= the same-width signed max were SIGN-extended (`b: UInt8 = 200` indexed
    // -56 → out of bounds). Covers get/set on flat-scalar, string and record arrays (incl. the
    // fused `arr[i]["field"]` read) with UInt8/UInt16 indexes, and a UInt32 index >= 2^31 that
    // must report its real (unsigned) value in the out-of-bounds error.
    let output = run(r#"import { print } from "std/io"
import { range, map } from "std/iter"
val ints: Int32[] = range(0, 70000).map(i => i)
val strs: String[] = range(0, 300).map(i => "s${i}")
val recs: { "v": Int32 }[] = range(0, 300).map(i => { "v": i })
val b: UInt8 = 200
val h: UInt16 = 40000
print(ints[b])
print(ints[h])
print(strs[b])
print(recs[b]["v"])
ints[b] = -1
ints[h] = -2
strs[b] = "x"
print(ints[b])
print(ints[h])
print(strs[b])
"#);
    assert_eq!(output, vec!["200", "40000", "s200", "200", "-1", "-2", "x"]);
    let err = run_expect_err(r#"import { print } from "std/io"
val w: UInt32 = 3000000000
val small: Int32[] = [1, 2, 3]
print(small[w])
"#);
    assert!(err.contains("array index 3000000000 out of bounds"), "{err}");
}

// -----------------------------------------------------------------------------
// Issue #32: an integer index on an `AnyVal` dispatches on the RUNTIME tag (spec §7.1), instead of
// assuming an array; and an object pattern on an integer-keyed map is a type error.
// -----------------------------------------------------------------------------

#[test]
fn test_anyval_int_index_dispatches_on_runtime_tag() {
    let source = "\
import { print } from \"std/io\"
val at1 = (j: AnyVal): AnyVal => j[1]
val m: { Int32: String } = { 1: \"one\" }
val sm: { String: String } = { \"1\": \"smap\" }
print(\"${ at1({ \"1\": \"x\" }) }\")
print(\"${ at1({ \"a\": \"x\" }) }\")
print(\"${ at1([5, 6]) }\")
print(\"${ at1(m) }\")
print(\"${ at1(sm) }\")
print(\"${ at1(null) }\")
print(\"${ at1(\"abc\") }\")
print(\"${ at1(7) }\")
";
    assert_eq!(run(source), vec!["x", "null", "6", "one", "smap", "null", "null", "null"]);
}

#[test]
fn test_anyval_int_index_out_of_bounds_array_errors() {
    let source = "\
import { print } from \"std/io\"
val at1 = (j: AnyVal): AnyVal => j[1]
print(\"${ at1([5]) }\")
";
    let err = run_expect_err(source);
    assert!(err.contains("out of bounds"), "got: {err}");
}

#[test]
fn test_anyval_float_and_bool_index_is_null() {
    let source = "\
import { print } from \"std/io\"
val byFloat = (j: AnyVal): AnyVal => j[1.5]
val byBool = (j: AnyVal): AnyVal => j[true]
print(\"${ byFloat([1, 2]) }\")
print(\"${ byBool([1, 2]) }\")
";
    assert_eq!(run(source), vec!["null", "null"]);
}

#[test]
fn test_anyval_negative_int_index_on_array_errors() {
    let source = "\
import { print } from \"std/io\"
val f = (j: AnyVal): AnyVal => j[-1]
print(\"${ f([1, 2]) }\")
";
    let err = run_expect_err(source);
    assert!(err.contains("out of bounds"), "got: {err}");
}

#[test]
fn test_anyval_array_not_assignable_to_concrete_array() {
    let err = run_expect_err(r#"import { print } from "std/io"
val a: AnyVal[] = ["s"]
val z: Int64[] = a
print(z[0] + 1)
"#);
    assert!(err.contains("fromJson"), "expected the fromJson hint, got: {err}");
}

#[test]
fn nested_self_call_not_tail_index_args_and_operators() {
    let out = run(r#"import { print } from "std/io"
val k = (n: Int32): Int32 => if n == 0 then 0 else [k(n - 1)][0] + 1
print(k(3))
val ix = (n: Int32): Int32 => if n == 0 then 0 else [1, 2, 3, 4][ix(n - 1)]
print(ix(3))
val u = (n: Int32): Int32 => if n == 0 then 0 else -u(n - 1) - 1
print(u(3))
val id = (x: Int32): Int32 => x
val a = (n: Int32): Int32 => if n == 0 then 0 else id(a(n - 1)) + 1
print(a(3))
val b = (n: Int32): Int32 => if n == 0 then 0 else id(b(n - 1))
print(b(3))
val c = (n: Int32): Int32 => if n == 0 then 7 else id(c(n - 1) + 1)
print(c(3))
val d = (n: Int32): Boolean => if n == 0 then true else (d(n - 1) is Boolean) && n > 0
print(d(3))
val nn = (n: Int32): Int32 | Null => if n == 0 then null else (nn(n - 1) ?? 10) + n
print(nn(3))
val d2 = (x: Int32): Int32 => x + 1
val dc = (n: Int32): Int32 => if n == 0 then 0 else d2(dc(n - 1)).d2()
print(dc(3))
"#);
    assert_eq!(out, vec!["3", "3", "-1", "3", "0", "10", "true", "16", "6"]);
}

#[test]
fn test_array_rest_binding_interpolation_flat_scalars() {
    // Issue #98: an array-destructure `...rest` of a flat-scalar array must itself be a flat
    // array (it was built tagged while typed Int32[]), else string interpolation read it with
    // the wrong element stride and printed garbage.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
val [h, ...tail] = [1, 2, 3, 4]
print(tail)
print("${tail}")
print(toString(tail))
print("x${toString(tail)}y")
val [hf, ...tf] = [1.5, 2.5, 3.5]
print("${tf}")
val f = (): Null =>
  val [a, ...b] = [1, 2, 3, 4]
  print("${b}")
  print(toString(b))
f()
"#);
    assert_eq!(
        output,
        vec![
            "[2, 3, 4]", "[2, 3, 4]", "[2, 3, 4]", "x[2, 3, 4]y",
            "[2.5, 3.5]", "[2, 3, 4]", "[2, 3, 4]",
        ]
    );
}

#[test]
fn test_match_arm_rest_binding_flat_scalars() {
    // Issue #98 follow-up: a match-arm `...rest` must match its static type (Int32[]) so
    // interpolation reads it correctly, and re-destructuring it must not mis-read the layout.
    // `Id` is an alias element type; the AnyVal arm exercises a tagged rest.
    let output = run_rc_strict(r#"import { print } from "std/io"
type Id = Int32
val ids: Id[] = [7, 8, 9]
val [i0, ...irest] = ids
print("${irest}")
val m = (a: Int32[]): String =>
  return match a
    has [h, ...t] => "${t}"
    else => "none"
print(m([1, 2, 3]))
val m2 = (a: Int32[]): String =>
  return match a
    has [h, ...t] =>
      val [x, ...y] = t
      "${y}"
    else => "none"
print(m2([1, 2, 3, 4]))
val mj = (a: AnyVal): String =>
  return match a
    has [h, ...t] => "${t}"
    else => "none"
print(mj([1.5, 2.5, 3.5]))
"#);
    assert_eq!(output, vec!["[8, 9]", "[2, 3]", "[3, 4]", "[2.5, 3.5]"]);
}

#[test]
fn test_array_pattern_literals_and_nested_subpatterns() {
    // Issue #107: literal elements and nested sub-patterns in array patterns are tested, not
    // ignored; type-name elements are per-element `is T` tests; literals bind nothing.
    let output = run_rc_strict(r#"import { print } from "std/io"
val a = (x: AnyVal): String =>
  return match x
    is [1, 2] => "12"
    else => "x"
print(a([1, 2]))
print(a([1, 5]))
print(a([1, 2, 3]))
val s = (x: AnyVal): String =>
  return match x
    is ["a", true, null] => "S"
    is [-1, -2.5] => "N"
    is [0, y] => "Z ${y}"
    else => "x"
print(s(["a", true, null]))
print(s(["a", false, null]))
print(s(["b", true, null]))
print(s([-1, -2.5]))
print(s([-1, 2.5]))
print(s([0, 9]))
print(s([1, 9]))
val h = (x: AnyVal): String =>
  return match x
    has { "a": { "b": 1 } } => "B1"
    has { "a": [1, 2] } => "A12"
    has { "a": [1, q] } => "A1 ${q}"
    else => "x"
print(h({ "a": { "b": 1 } }))
print(h({ "a": { "b": 2 } }))
print(h({ "a": [1, 2] }))
print(h({ "a": [3, 4] }))
print(h({ "a": [1, 7] }))
val t = (x: AnyVal): String =>
  return match x
    is [Int32, String] => "IS"
    is [String, [1, z]] => "SN ${z}"
    else => "x"
print(t([1, "a"]))
print(t(["a", 1]))
print(t(["a", [1, 5]]))
print(t(["a", [2, 5]]))
val ty = (x: Int32[]): String =>
  return match x
    is [1, 2] => "12"
    is [3, ...r] => "3 ${r}"
    else => "x"
print(ty([1, 2]))
print(ty([1, 5]))
print(ty([3, 4, 5]))
"#);
    assert_eq!(
        output,
        vec![
            "12", "x", "x",
            "S", "x", "x", "N", "x", "Z 9", "x",
            "B1", "x", "A12", "x", "A1 7",
            "IS", "x", "SN 5", "x",
            "12", "x", "3 [4, 5]",
        ]
    );
}

#[test]
fn test_array_pattern_literal_arms_not_exhaustive() {
    let err = run_expect_err("import { print } from \"std/io\"\nval f = (x: Int32[] | Null): String =>\n  return match x\n    is [1, 2] => \"a\"\n    is Null => \"n\"\nprint(f([1, 2]))\n");
    assert!(err.contains("exhaustive"), "{err}");
}

#[test]
fn test_array_pattern_dangling_minus_is_error() {
    let err = run_expect_err("import { print } from \"std/io\"\nval n = 1\nval f = (x: AnyVal): String =>\n  match x\n    is [-n, y] => \"a\"\n    else => \"b\"\nprint(f([1, 2]))\n");
    assert!(err.contains("must be followed by a number literal"), "{err}");
}

#[test]
fn test_array_pattern_dead_literal_warns() {
    let err = run_expect_err("import { print } from \"std/io\"\nval f = (x: Int32[]): String =>\n  return match x\n    is [\"a\", y] => \"a\"\n    else => \"b\"\nprint(f([1, 2]))\nval z: Int32 = \"force error\"\n");
    assert!(err.contains("can never match"), "{err}");
}

// ── #146: AnyVal containers ──

#[test]
fn test_anyval_flat_array_nonmatching_set_faults_clearly() {
    // A typed `Int32[]` viewed through `AnyVal` is a flat Int32 array. Storing a non-number (or a
    // fraction) used to silently store 0 / truncate; the representation of a possibly-shared array
    // cannot change, so it is a clear runtime fault. (A bare literal bound to AnyVal is tagged: #154.)
    for (stmt, what) in [
        (r#"j[0] = "s""#, "a String into a flat Int32 array"),
        (r#"j[1] = { "a": 1 }"#, "a Object into a flat Int32 array"),
        ("j[0] = null", "a Null into a flat Int32 array"),
        ("j[0] = 2.5", "Int32 cannot hold 2.5"),
    ] {
        let err = run_expect_err(&format!("import {{ print }} from \"std/io\"\nval xs: Int32[] = [1, 2]\nvar j: AnyVal = xs\n{}\nprint(j)\n", stmt));
        assert!(err.contains(what), "stmt {}: got {}", stmt, err);
    }
    let output = run_rc_strict(r#"import { print } from "std/io"
var t: AnyVal = [1, "x"]
t[0] = "s"
t[1] = { "a": 1 }
print(t)
var j: AnyVal = [1, 2]
j[0] = 7
print(j)
"#);
    assert_eq!(output, vec![r#"["s", {"a": 1}]"#, "[7, 2]"]);
}

#[test]
fn test_anyval_array_read_back_as_typed_flat_array() {
    // #154 review: an AnyVal holding a TAGGED array (a literal bound to AnyVal, or parsed JSON) read
    // back as `Int32[]` / `Float64[]` must convert to a flat array, not read 16-byte tagged slots at
    // the flat stride. Covers val bindings, args, returns, var assignment, a same-kind alias (shared
    // buffer), and parsed JSON.
    let json_path = scratch("anyval_readback.json");
    let src = r#"import { print } from "std/io"
import { writeFile, readJson } from "std/fs"
val k: AnyVal = [1, 2, 3]
val xs: Int32[] = k
print(xs[1] + 1)
val g = (): AnyVal => [1, 2]
val ys: Int32[] = g()
print(ys[0] + ys[1])
val f = (a: Int32[]): Int32 => a[0]
print(f(k))
val back = (v: AnyVal): Int32[] => v
print(back(k)[2])
var vv: Int32[] = [9]
vv = k
print(vv[0])
val jf: AnyVal = [1.5, 2.5]
val fs: Float64[] = jf
print(fs[1])
val e: AnyVal = [1, 2]
val ew: Int64[] = e
print(ew[0] + 10000000000)
val flat: Int32[] = [5, 6]
val fa: AnyVal = flat
val fb: Int32[] = fa
fb[0] = 50
print(flat)
writeFile("JSONPATH", "[10, 20, 30]")
val parsed: AnyVal = readJson("JSONPATH")
val pj: Int32[] = parsed
print(pj[1] + pj[2])
"#.replace("JSONPATH", &json_path.display().to_string());
    let output = run_rc_strict(&src);
    assert_eq!(output, vec!["3", "3", "1", "3", "1", "2.5", "10000000001", "[50, 6]", "50"]);
}

#[test]
fn test_typed_array_stays_flat_and_alias_store_still_faults() {
    // #154: typed `Int32[]` stays flat; viewing it through AnyVal and storing a non-number faults.
    let err = run_expect_err(r#"import { print } from "std/io"
val xs: Int32[] = [1, 2]
val v: AnyVal = xs
v[0] = "bad"
print(xs)
"#);
    assert!(err.contains("cannot store a String into a flat Int32 array"), "got: {}", err);
}

#[test]
fn test_anyval_alias_of_typed_flat_array_stays_intact() {
    // #146 review: a flat `Int32[]` aliased through an `AnyVal` must never change representation.
    // Numeric stores go through the shared buffer; the typed alias keeps reading it inline.
    let output = run_rc_strict(r#"import { print } from "std/io"
val xs: Int32[] = [1, 2, 3]
val j: AnyVal = xs
j[0] = 9
xs[2] = 7
print(xs)
print(j)
"#);
    assert_eq!(output, vec!["[9, 2, 7]", "[9, 2, 7]"]);
}

#[test]
fn test_anyval_alias_of_typed_flat_array_nonmatching_store_faults() {
    // Storing a String through the alias would need a representation change of a SHARED array: it is
    // a clear runtime fault instead of corrupting `xs`.
    let err = run_expect_err(r#"import { print } from "std/io"
val xs: Int32[] = [1, 2, 3]
val j: AnyVal = xs
j[1] = "s"
print(xs)
"#);
    assert!(err.contains("cannot store a String into a flat Int32 array"), "got: {}", err);
}

#[test]
fn test_reduce_boolean_array_accumulator_is_not_over_released() {
    // Review of #199: a `Boolean[]` reduce result is a BORROWED unbox (not the +1 `lin_array_as_flat`
    // result), so it must be retained, not registered owned as-is (use-after-free under ASan).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { reduce, for, range } from "std/iter"
import { push, length } from "std/array"

val emptyB = (): Boolean[] => []
var n = 0
range(0, 50).for(i =>
  val b = [1, 2, 3].reduce(emptyB(), (acc: Boolean[], k) =>
    acc.push(k > 1)
    return acc
  )
  n = n + b.length()
)
print(n)
"#);
    assert_eq!(output, vec!["150"]);
}

#[test]
fn test_suffixed_literal_keeps_range_error_in_wide_literal_arithmetic() {
    let err = run_expect_err(r#"import { print } from "std/io"
val sf: Int64 = 5000000000 + 1u8
print(sf)
"#);
    assert!(err.contains("out of range for type UInt8"), "got: {}", err);
}

/// `lin_sort_perm` is declared `=> Int32[]` and the runtime always builds that array flat, so the
/// gather loop in `sortBy` reads the permutation with typed flat loads. A tagged read there boxes and
/// frees every element (`lin_array_get_tagged` + `lin_tagged_release`).
#[test]
fn test_sort_by_reads_runtime_permutation_flat() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_sortperm_flat_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_sortperm_flat_{}", id));
    let ll_path = bin_path.with_extension("ll");
    fs::write(&src_path, r#"import { print } from "std/io"
import { toString } from "std/string"
import { sortBy } from "std/array"
val keys: Int32[] = [5, 3, 9, 3, 1]
print(toString(keys.sortBy(x => x)))
print(toString([2.5, -1.0, 2.5, 0.0].sortBy(x => x)))
print(toString(["pear", "fig", "apple"].sortBy(s => s)))
"#).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}", String::from_utf8_lossy(&compile.stderr));
    let ll = fs::read_to_string(&ll_path).expect("LLVM IR not emitted");
    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(&ll_path);
    assert_eq!(
        String::from_utf8_lossy(&run_out.stdout).trim(),
        "[1, 3, 3, 5, 9]\n[-1.0, 0.0, 2.5, 2.5]\n[\"apple\", \"fig\", \"pear\"]"
    );
    let mut checked = 0;
    for line in ll.lines() {
        let line = line.trim();
        // With unwind pads the call is an `invoke`.
        let made = line.split_once(" = call ptr @lin_sort_perm(").or_else(|| line.split_once(" = invoke ptr @lin_sort_perm("));
        if let Some((dst, _)) = made {
            checked += 1;
            let tagged_read = format!("@lin_array_get_tagged(ptr {dst},");
            assert!(
                !ll.contains(&tagged_read),
                "the permutation {dst} returned by lin_sort_perm was read through the tagged getter"
            );
        }
    }
    assert!(checked >= 3, "expected the sortBy specialisations to call lin_sort_perm, found {checked}");
}

/// `sortBy` hands its key array to `lin_sort_perm` as a boxed union; the exact ownership verifier and
/// ASan's leak detector must see that box released (the symbol is an audited borrower in `rc_insert`).
#[test]
fn test_sort_by_key_array_box_is_released() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { sortBy } from "std/array"
type P = { "id": Int32, "name": String }
val ps: P[] = [{ "id": 1, "name": "b" }, { "id": 2, "name": "a" }, { "id": 3, "name": "b" }]
print(toString(ps.sortBy(p => p["name"]).map(p => p["id"])))
print(toString([3, 1, 2].sortBy(x => x)))
print(toString(["pear", "fig"].sortBy(s => s)))
"##;
    let src = src.replace("import { sortBy }", "import { map } from \"std/iter\"\nimport { sortBy }");
    if let Some(output) = run_asan_case(&src, true, true) {
        assert_eq!(output, vec!["[2, 1, 3]", "[1, 2, 3]", "[\"fig\", \"pear\"]"]);
    }
}

#[test]
fn test_range_for_mixed_width_bounds_join_one_scalar_repr() {
    // #299: a fused `range(a, b).for(..)` whose start is `UInt32` and end `Int32` used to feed the
    // loop-counter phi a raw `UInt32` next to the `Int32` increment, so the carry class mixed two
    // scalar reprs. The bounds are now explicitly converted to the counter's `Int32`.
    let output = run(r#"import { range, for } from "std/iter"
import { print } from "std/io"
val base: UInt32[] = [2u32, 3u32]
val n: Int32 = 6
var total = 0
range(base[0], n).for(k => total = total + k)
print(total)
"#);
    assert_eq!(output, vec!["14"]);
}

#[test]
fn test_entry_imported_back_array_read_in_loop_is_linear_not_copied() {
    // #298 review: reading a big entry array element-by-element from the dependency in a 100k loop
    // must not copy the array per read (that is ~1e9 element copies and takes far longer).
    let main_src = "import { print } from \"std/io\"\n\
        import { sumAt } from \"./b\"\n\
        import { range, map } from \"std/iter\"\n\
        export val big: Int32[] = range(0, 10000).map(i => i)\n\
        print(sumAt())\n";
    let b_src = "import { range, for } from \"std/iter\"\n\
        import { big } from \"./main\"\n\
        export val sumAt = (): Int64 =>\n\
        \x20 var t: Int64 = 0\n\
        \x20 range(0, 100000).for(i =>\n\
        \x20   t = t + big[i % 10000]\n\
        \x20 )\n\
        \x20 return t\n";
    let start = std::time::Instant::now();
    let out = run_entry_cycle("lin", main_src, b_src);
    assert_eq!(out.trim(), "499950000", "{out}");
    assert!(start.elapsed().as_secs() < 20, "took {:?}", start.elapsed());
}

#[test]
fn test_array_element_write_reaches_a_boxed_element_326() {
    // #326: an array that stays boxed (mutually recursive records) still receives the write on the shared element map instead of a dropped copy.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { for, range } from "std/iter"

type A = { "v": Int32, "name": String, "b": Bb | Null }
type Bb = { "w": Int32, "a": A | Null }

var xs: A[] = []
range(0, 3).for(i => push(xs, { "v": i, "name": "a${i}", "b": null }))
xs[1]["v"] = 10
xs[1]["name"] = "renamed"
print("${xs[1]["v"]} ${xs[1]["name"]} ${xs[0]["name"]}")
"#);
    assert_eq!(
        output,
        vec![
            r#"10 renamed a0"#,
        ]
    );
}

#[test]
fn test_no_opt_build_some_over_empty_array_literal() {
    // #350: the `__cls_wrapb_` wrapper passed a boxed `ptr` for a `Never`-typed (i8 placeholder)
    // callback param, which the LLVM verifier rejects in unoptimised builds.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_noopt_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_noopt_{}", id));
    fs::write(
        &src_path,
        "import { print } from \"std/io\"\nimport { some, every } from \"std/iter\"\n\
         print(\"${some([], x => true)}\")\nprint(\"${every([], x => false)}\")\n",
    )
    .unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "LIN_NO_OPT build failed:\n{}", String::from_utf8_lossy(&compile.stderr));
    let out = Command::new(&bin_path).output().expect("failed to run binary");
    let _ = fs::remove_file(&bin_path);
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().collect::<Vec<_>>(), vec!["false", "true"]);
}

// A union key with an orderable member (`Int64 | Error` from std/time `parse`) is accepted.
#[test]
fn test_sortby_accepts_value_or_error_key() {
    let out = run(r#"import { print } from "std/io"
import { sortBy } from "std/array"
import { parse } from "std/time"
print(["2020", "2019", "2021"].sortBy(s => parse(s, "%Y")))
"#);
    assert_eq!(out, vec![r#"["2019", "2020", "2021"]"#]);
}

// Orderable keys (boolean, tuple) on monomorphised typed records sort for real.
#[test]
fn test_sortby_boolean_and_tuple_keys() {
    let out = run(r#"import { print } from "std/io"
import { sortBy } from "std/array"
import { map } from "std/iter"
type P = { "first": String, "last": String, "on": Boolean }
val ps: P[] = [
  { "first": "Zed", "last": "Smith", "on": true },
  { "first": "Ann", "last": "Smith", "on": false },
  { "first": "Bob", "last": "Jones", "on": true }
]
print(ps.sortBy(p => p["on"]).map(p => p["first"]))
print(ps.sortBy(p => [p["last"], p["first"]]).map(p => p["first"]))
"#);
    assert_eq!(out, vec![r#"["Ann", "Zed", "Bob"]"#, r#"["Bob", "Ann", "Zed"]"#]);
}

// `T[].fromJson(v)` / `fromJson(T[], v)`: an array type expression as the fromJson target.
#[test]
fn test_from_json_array_type_receiver() {
    let out = run(r#"
import { print } from "std/io"
import { split } from "std/string"
type StopId = "r" | "o" | "y"
type Pt = { "x": Int32 }
print(StopId[].fromJson("roy".split("")))
print(StopId[].fromJson(["r", "x"]) is Error)
print(fromJson(StopId[], ["o"]))
print((Int32 | Null)[].fromJson([1, null]))
print(Int32[][].fromJson([[1], [2, 3]]))
print(("a" | "b")[].fromJson(["b"]))
print(Pt[].fromJson([{ "x": 1 }]))
val xs = [10, 20]
print(xs[1])
val e: Int32[] = []
print(e)
"#);
    assert_eq!(
        out,
        vec!["[\"r\", \"o\", \"y\"]", "true", "[\"o\"]", "[1, null]", "[[1], [2, 3]]", "[\"b\"]", "[{\"x\": 1}]", "20", "[]"]
    );
}

#[test]
fn test_from_json_array_type_receiver_errors_and_fmt() {
    let err = run_expect_err("type S = \"a\"\nval t = S[]\n");
    assert!(err.contains("is an array type, not a value"), "{err}");
    let err = run_expect_err("val t = Nope[].fromJson([1])\n");
    assert!(err.contains("Nope"), "{err}");
    // The formatter round-trips the type-receiver form, incl. a parenthesised union element.
    let src = "val a = StopId[].fromJson(x)\nval b = (Int32 | Null)[].fromJson(x)\nval c = fromJson(S[][], x)\n";
    assert_eq!(fmt(src), src);
}

// An unknown name in an inline `fromJson` array type is reported at that name, not at the `|`.
#[test]
fn test_from_json_array_type_unknown_member_span() {
    let err = run_expect_err("val v: AnyVal = [1]\nval t = (Nope | Int32)[].fromJson(v)\n");
    assert!(err.contains("Unknown type 'Nope'"), "{err}");
    assert!(err.contains(":2:10"), "error should point at `Nope` (col 10): {err}");
}

/// #529 round 5: `v[i]` on an `AnyVal` takes an inline array fast path (`lin_array_get_tagged`) and
/// keeps `lin_union_get_int`'s semantics for every other case: a map/record key lookup, `Null` for a
/// scalar, and a fault for a negative or out-of-range array index. An `AnyVal` key into a typed array
/// is checked too.
#[test]
fn test_anyval_integer_index_fast_path_keeps_the_dynamic_semantics() {
    let pre = "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\nimport { for } from \"std/iter\"\nval run = (x: AnyVal, i: Int32) => print(toString(x[i]))\n";
    let ok = format!("{pre}run([10, 20, 30], 1)\nrun({{ \"1\": \"m\" }}, 1)\nrun(5, 0)\nrun(null, 0)\nval each = (adj: AnyVal) => adj[0].for(e => print(toString(e[\"to\"])))\neach([[{{ \"to\": 1 }}, {{ \"to\": 2 }}]])\n");
    assert_eq!(run(&ok), vec!["20", "m", "null", "null", "1", "2"]);
    let oob = run_expecting_fault(&format!("{pre}run([10, 20, 30], 7)\n"));
    assert!(oob.contains("out of bounds"), "{oob}");
    let neg = run_expecting_fault(&format!("{pre}run([10, 20, 30], -1)\n"));
    assert!(neg.contains("out of bounds"), "{neg}");
    let key = "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\nimport { set } from \"std/array\"\nval xs: Int32[] = [1, 2, 3]\nval run = (j: AnyVal) =>\n  val k = j[\"k\"]\n  set(xs, k, 9)\n  print(toString(xs))\n";
    assert_eq!(run(&format!("{key}run({{ \"k\": 1 }})\n")), vec!["[1, 9, 3]"]);
    let wrong = run_expecting_fault(&format!("{key}run({{ \"k\": \"s\" }})\n"));
    assert!(wrong.contains("AnyVal value used as Int32 is String"), "{wrong}");
    // A read with a wrong-kind key faults on the key, not on its payload read as a huge index.
    let get = "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\nval xs: Int32[] = [1, 2, 3]\nval run = (j: AnyVal) =>\n  val k = j[\"k\"]\n  print(toString(xs[k]))\n";
    assert_eq!(run(&format!("{get}run({{ \"k\": 2 }})\n")), vec!["3"]);
    let wrong_get = run_expecting_fault(&format!("{get}run({{ \"k\": \"s\" }})\n"));
    assert!(wrong_get.contains("AnyVal value used as Int32 is String"), "{wrong_get}");
}

/// #546 review: `redundant_read` must not CSE a flat `Int32 | Null` map read and a boxed read of the same key into a
/// `Copy` (the flat decision is made before the pass; a `Copy` joins two temps of one representation).
#[test]
fn test_redundant_read_keeps_a_flat_and_a_boxed_read_of_one_key_apart() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
val f = (m: { String: Int32 }): String =>
  val a = m["x"]
  val b = m["x"]
  val s = if a == null then "n" else "y"
  return "${s}${b.toString()}"
print(f({ "x": 5 }))
"#;
    assert_eq!(run(src), vec!["y5"]);
    assert_eq!(run_rc_exact(src), vec!["y5"]);
}

// #502: an array-pattern element binding the arm never reads (`_`, or an unused `x`) was fetched,
// released, and then read by a dead alias `Bind` (a read after release under the exact verifier).
// The element binding now names the fetch directly, like an object-field binding.
#[test]
fn test_unused_array_pattern_element_binding_is_released_after_its_fetch() {
    let output = run_rc_exact(r#"import { print } from "std/io"
import { toString } from "std/string"
val f = (c: AnyVal): String =>
  return match c
    is [_] => "one"
    is [x, _] => "two"
    is [_, y, z] => toString(y)
    else => "rest"
print(f([1]))
print(f([1, 2]))
print(f([1, 2, 3]))
print(f("s"))
"#);
    assert_eq!(output, vec!["one", "two", "2", "rest"]);
}

#[test]
fn test_empty_array_literal_adopts_flat_declared_type() {
    let output = run(r#"import { print } from "std/io"
import { push } from "std/array"
import { range, for, map } from "std/iter"

type R = { "xs": Int32[] }
val lam = (): Int32[] => []
val lamF = (): Float64[] => []
val lam64 = (): Int64[] => []
val lam8 = (): UInt8[] => []
val named = (): Int32[] =>
  return []
val viaIf = (b: Boolean): Int32[] => if b then [] else [1]
val viaMatch = (n: Int32): Int32[] =>
  return match n
    is 0 => []
    else => [n]
val fill = (a: Int32[]): Int32 =>
  range(0, 20).for(i => a.push(i))
  return a[19]
val r: R = { "xs": [] }
val fillF = (a: Float64[]): Float64 =>
  range(0, 20).for(i => a.push(i * 1.0))
  return a[19]
val call = (f: () => Int32[]): Int32[] => f()
val call2 = (f: (Boolean) => Int32[]): Int32[] => f(true)
val callF = (f: () => Float64[]): Float64[] => f()
val callF2 = (f: (Boolean) => Float64[]): Float64[] => f(true)
val mk = (): Int32[] => []
val mkF = (): Float64[] => []
val blockTail = (): Int32[] =>
  val x = 1
  return mk()
val blockTailF = (): Float64[] =>
  val x = 1
  return mkF()

print(fill(lam()))
val f = lamF()
range(0, 20).for(i => f.push(i * 1.0))
print(f[19])
val l = lam64()
range(0, 20).for(i => l.push(i))
print(l[19])
val b = lam8()
range(0, 20).for(i => b.push(7))
print(b[19])
print(fill(named()))
print(fill(viaIf(true)))
print(fill(viaMatch(0)))
print(fill([]))
print(fill(r["xs"]))
print(call(() => []).fill())
print(call2(flag => if flag then [] else [1]).fill())
val arrs: Int32[][] = range(0, 2).map(i => [])
print(fill(arrs[0]))
print(callF(() => []).fillF())
print(callF2(flag => if flag then [] else [1.0]).fillF())
val arrsF: Float64[][] = range(0, 2).map(i => [])
print(fillF(arrsF[0]))
print(fill(blockTail()))
print(fillF(blockTailF()))
"#);
    assert_eq!(
        output,
        vec![
            "19", "19.0", "19", "7", "19", "19", "19", "19", "19", "19", "19", "19", "19.0", "19.0", "19.0",
            "19", "19.0"
        ]
    );
}

#[test]
fn test_array_index_must_be_integer_891() {
    for src in [
        "val a = [[1, 2], [3, 4]]\nval i = [0, 1]\nval z = a[i]\n",
        "import { every } from \"std/iter\"\nval cells = [[1, 2], [3, 4]]\nval pairs = [[0, 1], [1, 0]]\nval r = pairs.every((y, x) => cells[y][x] == 1)\n",
        "val a = [1, 2, 3]\nval f: Float64 = 1.0\nval z = a[f]\n",
        "val a: Int32[] | Null = [1, 2, 3]\nval z = a[\"x\"]\n",
        "var a = [1, 2, 3]\nval i = [0, 1]\na[i] = 5\n",
    ] {
        let err = run_expect_err(src);
        assert!(err.contains("array index must be an integer"), "got: {err} for {src}");
    }
}

#[test]
fn test_array_index_accepts_integer_like_keys_891() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type Day = 0 | 1 | 2
val a = [10, 20, 30]
val i32: Int32 = 1
val i64: Int64 = 2
val u8: UInt8 = 0
val d: Day = 1
val m: { String: Int32 } = { "k": 5 }
val k = "k"
val any: AnyVal = { "n": 2 }
print(toString(a[i32] + a[i64] + a[u8] + a[d] + (m[k] ?? 0) + a[any["n"]]))
"#);
    assert_eq!(out, vec!["115"]);
}

#[test]
fn test_range_step_zero_faults_in_reduce() {
    let err = run_expecting_fault(&range_step_zero_src("print(range(0, 3, zero()).reduce(0, (a, i) => a + i))"));
    assert!(err.contains("range: step must not be 0"), "stderr: {err}");
}

#[test]
fn test_range_step_zero_faults_in_materialised_array() {
    let err = run_expecting_fault(&range_step_zero_src("val r = range(0, 3, zero())\nprint(length(r))"));
    assert!(err.contains("range: step must not be 0"), "stderr: {err}");
}

#[test]
fn test_range_step_zero_faults_in_fused_for() {
    let err = run_expecting_fault(&range_step_zero_src("range(0, 3, zero()).for(i => print(i))"));
    assert!(err.contains("range: step must not be 0"), "stderr: {err}");
}

#[test]
fn test_range_step_zero_faults_in_fused_for_even_when_empty() {
    let err = run_expecting_fault(&range_step_zero_src("range(5, 0, zero()).for(i => print(i))"));
    assert!(err.contains("range: step must not be 0"), "stderr: {err}");
}

#[test]
fn test_range_literal_step_zero_faults() {
    let err = run_expecting_fault(&range_step_zero_src("range(0, 3, 0).for(i => print(i))"));
    assert!(err.contains("range: step must not be 0"), "stderr: {err}");
    let err = run_expecting_fault(&range_step_zero_src("print(range(0, 3, 0).map(i => i))"));
    assert!(err.contains("range: step must not be 0"), "stderr: {err}");
}

#[test]
fn test_range_nonzero_steps_still_work() {
    let src = range_step_zero_src(
        r#"val neg = zero() - 1
val pos = zero() + 2
range(5, 0, neg).for(i => print(i))
print(range(0, 7, pos).map(i => i))
print(range(3, 0, -1).reduce(0, (a, i) => a + i))
range(0, 5, 2).for(i => print(i))"#,
    );
    assert_eq!(
        run(&src),
        vec!["5", "4", "3", "2", "1", "[0, 2, 4, 6]", "6", "0", "2", "4"]
    );
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_arrays_1() {
    run_cases(&[
        // `==` over a `[A, B]` tuple fell through to a pointer compare: two equal tuples were unequal unless they were
        // the same object.
        ("test_tuples_compare_by_value", r####"import { print } from "std/io"
import { toString } from "std/string"

val pair = (a: Float64): [Float64, Float64] => [a + 0.1, 0.0]
val ints = (a: Int32): [Int32, Int32] => [a + 1, 0]
val mixed = (s: String): [String, Int32] => [s, 1]
val y: [Float64, Float64] = [0.1, 0.0]
print("${toString(pair(0.0) == y)} ${toString(pair(0.0) == [0.1, 0.0])} ${toString(pair(0.0) == [0.2, 0.0])}")
print("${toString(ints(0) == [1, 0])} ${toString(ints(0) != [1, 0])} ${toString(ints(1) == [1, 0])}")
print("${toString(mixed("a") == ["a", 1])} ${toString(mixed("a") == ["b", 1])}")
"####, &["true true false", "true false false", "true false"]),
        ("test_for_and_range", r####"import { print } from "std/io"
import { toString } from "std/string"
import { range } from "std/iter"
import { for } from "std/iter"

range(1, 4).for(i => print(toString(i)))
"####, &["1", "2", "3"]),
        // Regression: a sub-Int32 flat array element read inside an `if` branch must be WIDENED to the
        // PHI's declared int width. `bytes[1]` (a `UInt8[]` element) loads at its native width (i8);
        // the branch feeds an `if … then … else …` whose result is bound to `Int32`, so the merge PHI
        // is typed i32. The PHI codegen does NOT coerce its incomings, so without a widening Coerce on
        // the branch value LLVM saw `phi i32 [ %i8val, … ]` and a downstream `shl i32 %phi, 8` over an
        // i8 operand — rejected by the verifier ("Both operands to a binary operator are not of the
        // same type! %ir_shl = shl i8 %flat_get, i32 8"). Fix: `coerce_to_slot_type` now treats an
        // int↔int width change (`int_width_repr_differs`) as a representation difference and emits the
        // widening Coerce on the branch value, so both PHI incomings are i32. Unsigned source zext's
        // (UInt8 0xFF → 255), signed source sext's (Int8 -1 → -1). Cover UInt8 (zext) and Int16 (zext
        // of a value that does NOT fit in i8, proving the source width — not i8 — drives the extension).
        ("test_subint32_flat_element_widened_into_branch_phi", r####"import { print } from "std/io"
import { toString } from "std/string"
val bytes: UInt8[] = [72, 105]
val b1: Int32 = if true then bytes[1] else 0
val r = b1 << 8
print(toString(r))               // 105 << 8 == 26880

val ws: Int16[] = [300, 1000]
val w1: Int32 = if true then ws[1] else 0
val rw = w1 << 4
print(toString(rw))              // 1000 << 4 == 16000

// Signed sub-Int32 element: the source's signedness drives sign-extension, NOT zext.
val sb: Int8[] = [-1, -2]
val sv: Int32 = if true then sb[0] else 0
print(toString(sv))              // -1, sign-extended (not 255)
"####, &["26880", "16000", "-1"]),
        // Regression: an EMPTY array literal `[]` passed as an argument to a flat-scalar `T[]`
        // parameter was mis-compiled. Pure bottom-up inference of `[]` yields `Array(Never)` (no
        // elements to infer a width from), so the call site allocated a TAGGED (boxed) buffer while
        // the callee's `Int32[]`/`Float64[]` param did flat stride-N push/get → reading back garbage
        // (`s0=2 s1=0`). The fix routes array-literal args through expected-type-directed checking
        // against a concrete (TypeVar-free) array param, so the literal adopts the flat element repr.
        // A NON-empty literal arg (`[9]`) and a locally-annotated empty `val s: Int32[] = []` already
        // worked, so this guards the empty-in-argument-position case specifically. Cover Int32 and
        // Float64, push two elements into the passed-in empty array, and read them back.
        ("test_empty_array_literal_arg_flat_scalar_param", r####"import { push, length } from "std/array"
import { print } from "std/io"
import { toString } from "std/string"

val di = (s: Int32[]): Null =>
  push(s, 3)
  push(s, 4)
  print("i s0=${toString(s[0])} s1=${toString(s[1])} len=${toString(length(s))}")
di([])

val df = (s: Float64[]): Null =>
  push(s, 3.5)
  push(s, 4.5)
  print("f s0=${toString(s[0])} s1=${toString(s[1])} len=${toString(length(s))}")
df([])
"####, &["i s0=3 s1=4 len=2", "f s0=3.5 s1=4.5 len=2"]),
        ("test_array_pattern_matching_is", r####"import { print } from "std/io"

val describe = (items: AnyVal): String =>
  return match items
    is [] => "empty"
    is [one] => "one: ${one}"
    is [a, b] => "two: ${a}, ${b}"
    else => "many"

print(describe([]))
print(describe([42]))
print(describe([1, 2]))
print(describe([1, 2, 3]))
"####, &["empty", "one: 42", "two: 1, 2", "many"]),
        // ADR-012 (deferred Phase 2): `push` stays `(AnyVal, AnyVal)`, so its element type is still NOT
        // checked — `push(intArr, "str")` type-checks today. Making `push` generic (`<T>(arr: T[],
        // item: T)`) to close that hole is blocked on a separate monomorphized-body/`lin_push`-intrinsic
        // representation bug (see the comment on `push` in stdlib/array.lin). This test PINS the current
        // (intentionally lax) behavior so the deferral is explicit and a future fix flips it deliberately.
        ("test_push_element_type_is_not_yet_checked", r####"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
val xs: Int32[] = []
push(xs, 1)
print(toString(length(xs)))
"####, &["1"]),
        // The declared tuple return type is pushed into `if`/`match` branches, so array literals there
        // form the tuple instead of inferring a homogeneous `Float64[]`.
        ("test_tuple_return_type_pushed_into_if_and_match_branches", r####"import { print } from "std/io"
val pick = (b: Boolean): [Float64, Float64] =>
  return if b then [1.0, 2.0] else [3.0, 4.0]
print(pick(true)[0])
val m = (k: Int32): [Float64, Float64] =>
  return match k
    is 1 => [1.0, 0.5]
    else => [0.0, 0.0]
print(m(1)[1])
"####, &["1.0", "0.5"]),
        ("test_push_and_concat", r####"import { print } from "std/io"
import { toString } from "std/string"
import { length, push } from "std/array"
import { concat } from "std/iter"
import { for } from "std/iter"

val arr = [1, 2]
push(arr, 3)
print(toString(length(arr)))

val combined = concat([1], [2, 3])
combined.for(x => print(toString(x)))
"####, &["3", "1", "2", "3"]),
        ("test_stdlib_array_find_some_every", r####"import { print } from "std/io"
import { toString } from "std/string"

import { find, some, every } from "std/iter"
val nums = [1, 2, 3, 4, 5]
print(toString(nums.find(x => x > 3)))
print(toString(nums.find(x => x > 10)))
print(toString(nums.some(x => x == 3)))
print(toString(nums.some(x => x == 99)))
print(toString(nums.every(x => x > 0)))
print(toString(nums.every(x => x > 2)))
"####, &["4", "null", "true", "false", "true", "false"]),
        // UInt8[] is an unboxed flat byte array: literals, length, index, push and print all
        // round-trip values without wrapping (255 stays 255, not -1).
        ("test_uint8_flat_array_roundtrip", r####"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"

val buf: UInt8[] = [1, 2, 255]
print(toString(length(buf)))
print(toString(buf[2]))
push(buf, 42)
print(toString(buf[3]))
print(toString(buf))
"####, &["3", "255", "42", "[1, 2, 255, 42]"]),
        // UInt16[] is a 2-byte-per-element flat array; large values round-trip.
        ("test_uint16_flat_array", r####"import { print } from "std/io"
import { toString } from "std/string"

val w: UInt16[] = [1000, 65535]
print(toString(w[0]))
print(toString(w[1]))
"####, &["1000", "65535"]),
        // PERFORMANCE.md § Combinator inlining and fusion: a `[]`+push builder typed `Int32[]` allocates a TAGGED array; `reduce` over it must
        // read at the runtime representation (tagged), not flat — a flat read would misread garbage.
        // `combinator_read_elem_ty` only flat-reads provably-flat producers; a `[]`+push source falls
        // back to the tagged read.
        ("test_reduce_over_push_built_flat_typed_array_reads_correctly", r####"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { reduce } from "std/iter"
val build = (): Int32[] =>
  val result: Int32[] = []
  push(result, 5)
  push(result, 6)
  push(result, 7)
  return result
print(toString(reduce(build(), 0, (a, x) => a + x)))
"####, &["18"]),
        // PERFORMANCE.md § Combinator inlining and fusion: filter's keep/skip block split exercises the `emit_index_loop` phi back-edge patch
        // (the back-edge predecessor is the skip block, not the nominal body block). A range→filter→
        // reduce flat pipeline must produce the right sum and valid IR.
        ("test_filter_then_reduce_flat_pipeline_correct", r####"import { print } from "std/io"
import { toString } from "std/string"
import { range, filter, reduce } from "std/iter"
val total = range(0, 10).filter(x => x % 2 == 0).reduce(0, (acc, x) => acc + x)
print(toString(total))
"####, &["20"]),
        // #196: an empty `[]` element beside a concrete array element must not stop `T` being inferred.
        ("test_flatten_with_empty_array_element", r####"import { print } from "std/io"
import { flatten } from "std/iter"
print([[1], [2, 3]].flatten())
print([[1], []].flatten())
print([[], [1]].flatten())
print([[1], [], [2]].flatten())
"####, &["[1, 2, 3]", "[1]", "[1]", "[1, 2]"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_arrays_2() {
    run_cases(&[
        // `==` over `Float32[]` / `Float64[]` called `lin_flat_array_eq_f32` / `_f64`, which the runtime did not define,
        // so the program failed to link.
        ("test_flat_float_arrays_compare_by_value", r####"import { print } from "std/io"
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
"####, &["true false true true", "true false true", "false"]),
        ("test_array_pattern_matching_has", r####"import { print } from "std/io"
import { length } from "std/array"

val describe = (items: AnyVal): String =>
  return match items
    has [first, ...rest] => "first: ${first}, rest length: ${length(rest)}"
    else => "empty"

print(describe([10, 20, 30]))
print(describe([42]))
"####, &["first: 10, rest length: 2", "first: 42, rest length: 0"]),
        // Fixed-length array types (`[T1, T2, ...]`, spec §5.3). An array literal checked
        // against a fixed-length type is stored as a TAGGED array (heterogeneous positional
        // element types); indexing reads the tagged slot and unboxes to the positional type.
        // Regression: before, the literal inferred to the unbounded `T[]` and failed the type
        // check; after a partial fix it type-checked but indexing read flat bytes and returned
        // garbage. This covers heterogeneous + homogeneous + float positions + AnyVal[] widening.
        ("test_fixed_length_array_types", r####"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

val pair: [String, Int32] = ["age", 42]
val triple: [String, Int32, Int32] = ["coords", 10, 20]
print(pair[0])
print(toString(pair[1]))
print(toString(triple[2]))

val pt: [Float64, Float64] = [1.5, 2.0]
print(toString(pt[0] + pt[1]))

// A fixed-length array is assignable to the matching unbounded type.
val widened: AnyVal[] = pair
print(toString(length(widened)))
print(widened[0])
"####, &["age", "42", "20", "3.5", "2", "age"]),
        ("test_stdlib_array_flatmap_indexof_reverse", r####"import { print } from "std/io"
import { toString } from "std/string"
import { indexOf, reverse } from "std/array"
import { flatMap } from "std/iter"
import { for } from "std/iter"

val nums = [1, 2, 3]
val pairs = nums.flatMap(x => [x, x * 10])
pairs.for(x => print(toString(x)))
print(toString(nums.indexOf(2)))
print(toString(nums.indexOf(99)))
val rev = nums.reverse()
rev.for(x => print(toString(x)))
"####, &["1", "10", "2", "20", "3", "30", "1", "-1", "3", "2", "1"]),
        // WAVE D: a `flatMap(...).filter(...)` chain (a flatMap stage with a downstream FILTER terminal)
        // must fuse via the CPS loop-nest engine — `lower_filter` previously lacked the `chain_has_flatmap`
        // routing that for/map/reduce have, so the linear applier hit `unreachable!`. Locks in the fix.
        ("test_stdlib_flatmap_filter_chain", r####"import { print } from "std/io"
import { toString } from "std/string"
import { flatMap, filter, map } from "std/iter"

print([1, 2, 3].flatMap(x => [x, x * 10]).filter(y => y > 5).toString())
print([1, 2, 3].flatMap(x => [x, x * 10]).filter(y => y > 5).map(z => z + 1).toString())
print([1, 2, 3].flatMap(x => []).filter(y => y > 5).toString())
"####, &["[10, 20, 30]", "[11, 21, 31]", "[]"]),
        // Guard: signed Int32[] still renders signed (negative) — the UInt32/UInt64 unsigned
        // fix must not regress the signed flat families. (Int64 negative-literal display via
        // `0 - 1` has a separate, pre-existing literal-width bug unrelated to this change, so
        // it is not asserted here.)
        ("test_int32_flat_array_signed_display_unchanged", r####"import { print } from "std/io"
import { toString } from "std/string"

val s: Int32[] = [0 - 1, 2]
print(toString(s))
print(toString(s[0]))
"####, &["[-1, 2]", "-1"]),
        // `iterOf` with a typed array compiles and iterates correctly (stdlib/iter.lin signature fix).
        ("test_iter_of_typed_array_compiles_and_runs", r####"import { print } from "std/io"
import { toString } from "std/string"
import { iterOf, for } from "std/iter"
import { push } from "std/array"

val arr = [10, 20, 30]
val it = iterOf(arr)
val result: Int32[] = []
it.for(x => push(result, x))
print(toString(result))
"####, &["[10, 20, 30]"]),
        ("test_utility_pick_omit_keyof_indexed", r####"import { print } from "std/io"

type User = { "id": Int32, "name": String, "email": String | Null }

type Names = Pick<User, "id" | "name">
type NoEmail = Omit<User, "email">
type Keys = keyof User
type NameType = User["name"]

val n: Names = { "id": 7, "name": "cay" }
val ne: NoEmail = { "id": 8, "name": "dee" }
val k: Keys = "email"
val nm: NameType = "elle"

print(n["name"])
print(ne["name"])
print(k)
print(nm)
"####, &["cay", "dee", "email", "elle"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_arrays_3() {
    run_cases(&[
        // The flat-scalar PUSH is INLINED in codegen (fast bump-append when len < cap; cold grow
        // path defers to the runtime `lin_flat_array_push_<sfx>` realloc). Exercise the grow boundary
        // hard: a flat array starts at cap 4 (a 1-element literal), then push ~40-50 elements in place
        // via a recursive accumulator-threading builder so EVERY element hits the inline path and the
        // array reallocates several times. Cover BOTH Int32 and Float64 element reprs, plus a
        // map/filter/reduce chain (whose intermediates are flat arrays grown the same way). Read the
        // contents back (length + sum) so a mis-stored element or a stale post-realloc data pointer
        // corrupts the assertion. ASan-clean (verified separately): flat scalars carry no refcount.
        ("test_flat_array_push_grows_inline", r####"import { print } from "std/io"
import { toString } from "std/string"
import { length, push } from "std/array"
import { range, reduce, map, filter } from "std/iter"

val buildInts = (i: Int32, n: Int32, acc: Int32[]): Int32[] =>
  return if i >= n then acc
  else
    push(acc, i)
    buildInts(i + 1, n, acc)
val ints: Int32[] = buildInts(1, 50, [0])
print(toString(length(ints)))                       // 50 (grew from cap 4)
val intsB: Int32[] = buildInts(1, 50, [0])
print(toString(reduce(intsB, 0, (a, x) => a + x)))  // 0+1+...+49 = 1225

val buildFloats = (i: Int32, n: Int32, acc: Float64[]): Float64[] =>
  return if i >= n then acc
  else
    push(acc, i + 0.5)
    buildFloats(i + 1, n, acc)
val floats: Float64[] = buildFloats(1, 40, [0.5])
print(toString(length(floats)))                     // 40
val floatsB: Float64[] = buildFloats(1, 40, [0.5])
print(toString(reduce(floatsB, 0.0, (a, x) => a + x)))  // 800.0

// map/filter/reduce chain over flat int arrays (each combinator pushes into a fresh flat array)
print(toString(range(0, 1000).map(x => x * 2).filter(x => x % 3 == 0).reduce(0, (a, x) => a + x)))
"####, &["50", "1225", "40", "800.0", "333666"]),
        // ADR-012: the untyped-accumulator idiom WITH an annotation works end to end — build an array via
        // `push` in a loop and read it back, including a String[] accumulator (heap-element push).
        ("test_annotated_push_accumulator_end_to_end", r####"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { for, range } from "std/iter"

val nums = (): Int32[] =>
  val acc: Int32[] = []
  range(0, 4).for(i => push(acc, i * 2))
  return acc
val words = (): String[] =>
  val acc: String[] = []
  ["a", "b", "c"].for(w => push(acc, w))
  return acc
val ns = nums()
val ws = words()
print(toString(length(ns)))
print(toString(ns[3]))
print(toString(length(ws)))
print(ws[2])
"####, &["4", "6", "3", "c"]),
        ("test_tuple_dot_application", r####"import { print } from "std/io"
import { toString } from "std/string"

val sub = (a: Int32, b: Int32): Int32 => a - b
val result = (10, 3).sub
print(toString(result))
"####, &["7"]),
        // Bidirectional checking of array literals against a declared tuple (FixedArray) return type.
        // Before this fix, `(): [Int32, String] => [1, "x"]` was rejected with "Function body has type
        // Int32 | String[], declared return type is [Int32, String]" because `expected_pushes_into_branches`
        // did not include `FixedArray`, so the body was inferred bottom-up as a homogeneous union array.
        ("test_tuple_return_type_checking", r####"import { print } from "std/io"
import { toString } from "std/string"

type Pair = [Int32, String]

// Bare tuple literal in return position — the core regression case.
val f = (): Pair => [1, "hello"]
val p = f()
print(toString(p[0]))
print(p[1])

// Inline type annotation (no named alias).
val g = (): [Int32, String] => [42, "world"]
val q = g()
print(toString(q[0]))
print(q[1])

// Block body with intermediate val — still works.
val h = (): Pair =>
  val x = 7
  return [x, "block"]
val r = h()
print(toString(r[0]))
print(r[1])
"####, &["1", "hello", "42", "world", "7", "block"]),
        // WAVE D: a flatMap whose INNER array is heap-element (String[]) — `s => [s, s, s]` — fused into a
        // downstream map/filter/reduce chain. The inner element is read as a BORROWED interior pointer, so
        // the consume-site reclaim is a no-op and a scalar-output terminal never moves it; RC-correct, no
        // per-inner-element leak. Also exercises the entry-block-alloca hoist (the inner literal is built in
        // the fused source loop's body). Verifies value equivalence with the eager lowering.
        ("test_stdlib_flatmap_string_inner_chain", r####"import { print } from "std/io"
import { toString } from "std/string"
import { flatMap, filter, map, reduce } from "std/iter"
import { length } from "std/array"

print(["x", "y"].flatMap(s => [s, s]).toString())
print(toString(["aaa", "bb", "c"].flatMap(s => [s, s]).map(z => length(z)).filter(n => n > 1).reduce(0, (a, n) => a + n)))
print(["a", "bb"].flatMap(s => [s, s]).map(z => "${z}!").toString())
"####, &["[\"x\", \"x\", \"y\", \"y\"]", "10", "[\"a!\", \"a!\", \"bb!\", \"bb!\"]"]),
        // WAVE D — LONE flatMap: `xs.flatMap(f)` with no downstream combinator stage now fuses to a CPS
        // loop nest (the inner loop pushes straight into the result) instead of running the eager stdlib
        // body. Covers scalar inner, String (heap) inner, the index callback, the provably-empty `x => []`
        // inner, and a flatMap whose receiver is itself a map/filter chain. Byte-equivalent to the eager
        // lowering it replaces.
        ("test_stdlib_lone_flatmap_fuses", r####"import { print } from "std/io"
import { toString } from "std/string"
import { flatMap, map, filter } from "std/iter"

print([1, 2, 3].flatMap(x => [x, x * 10]).toString())
print(["x", "y"].flatMap(s => [s, s]).toString())
print(["a", "b"].flatMap((x, i) => [x, "${i}"]).toString())
print([1, 2, 3].flatMap(x => []).toString())
print([1, 2, 3].map(x => x + 1).flatMap(x => [x, x]).toString())
print([1, 2, 3, 4].filter(x => x > 1).flatMap(x => [x, x * 10]).toString())
"####, &["[1, 10, 2, 20, 3, 30]", "[\"x\", \"x\", \"y\", \"y\"]", "[\"a\", \"0\", \"b\", \"1\"]", "[]", "[2, 2, 3, 3, 4, 4]", "[2, 20, 3, 30, 4, 40]"]),
        // NON-REGRESSION: the SAME net-new combinators over an ARRAY (not a stream) must stay eager and
        // unchanged — drop/take/flatMap/takeWhile/dropWhile/find/some/every/concat on a plain array.
        ("test_iter_array_combinators_unchanged", r####"import { print } from "std/io"
import { drop, take, flatMap, takeWhile, dropWhile, find, some, every, concat, reduce } from "std/iter"
import { length } from "std/array"

val xs = [1, 2, 3, 4, 5]
print("drop=${length(xs.drop(2))}")        // [3,4,5] -> 3
print("take=${length(xs.take(2))}")        // [1,2] -> 2
print("flatMap=${length(xs.flatMap(x => [x, x]))}")  // 10
print("takeWhile=${length(xs.takeWhile(x => x < 3))}") // [1,2] -> 2
print("dropWhile=${length(xs.dropWhile(x => x < 3))}") // [3,4,5] -> 3
print("find=${xs.find(x => x == 4)}")      // 4
print("some=${xs.some(x => x == 5)}")      // true
print("every=${xs.every(x => x > 0)}")     // true
print("concat=${length(xs.concat([6, 7]))}") // 7
print("reduce=${xs.reduce(0, (a, x) => a + x)}") // 15
"####, &["drop=3", "take=2", "flatMap=10", "takeWhile=2", "dropWhile=3", "find=4", "some=true", "every=true", "concat=7", "reduce=15"]),
        // REGRESSION (PERFORMANCE.md § Representation is determined by the type representation drift): an inferred EMPTY array literal `[]` infers
        // bottom-up to `Array(Never)` and lowers to a BOXED buffer; a concrete packed/flat-scalar `T[]`
        // param's callee does packed stride-N push/get → a producer/consumer representation DRIFT (latent
        // packed-array UAF). `infer_call` already routed an array-literal ARGUMENT through expected-type
        // checking against a concrete array param; `infer_dot_call` did NOT (neither for the arg nor the
        // RECEIVER), so `[].fill()` / `src.scan(.., [])` over a packed `Pt[]` stayed boxed → garbage
        // stride. Both the dot-call ARG and the dot-call RECEIVER now adopt the param's resolved element
        // representation. Exercises both: a `[]` argument AND a `[]` receiver into a packed `Pt[]` param.
        ("test_empty_array_literal_adopts_dotcall_param_repr", r####"
import { print } from "std/io"
import { push, length } from "std/array"
import { toString } from "std/string"
type Pt = { "x": Int32, "y": Int32 }
val fillArg = (acc: Pt[]): Pt[] =>
  push(acc, { "x": 1, "y": 2 })
  return acc
val fillRecv = (acc: Pt[]): Pt[] =>
  push(acc, { "x": 3, "y": 4 })
  return acc
val main = (): Null =>
  // `[]` as a dot-call ARGUMENT (`x.fillArg(...)` desugars `fillArg(x, [])`? no — receiver is the
  // array): drive the ARG path via a prefix-style dot with the empty literal as the receiver, and
  // the RECEIVER path via `[].fillRecv()`.
  val a = [].fillArg()
  val b = [].fillRecv()
  print("${toString(length(a))} ${toString(a[0]["x"])} ${toString(b[0]["y"])}")
val _ = main()
"####, &["1 1 4"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_arrays_4() {
    run_cases(&[
        ("test_string_interpolation_concat", r####"import { print } from "std/io"

val a = "Hello"
val b = "World"
val greeting = "${a} ${b}"
print(greeting)
"####, &["Hello World"]),
        // ADR-012 amendment: the empty literal only ADOPTS the type the call settled on — with a concrete
        // sibling (`u: UInt8`) present the result is the same as with no annotation on the callback.
        ("test_empty_array_arg_with_concrete_sibling", r####"import { print } from "std/io"
import { push, length } from "std/array"
val f = <T>(arr: T[], item: T, g: (T) => Boolean): T[] =>
  if g(item) then arr.push(item)
  return arr
val u: UInt8 = 200
val r = f([], u, (x: Int64) => x > 1)
print(r)
print(length(r))
val s = f([], u, (x: UInt8) => x > 1)
print(s)
"####, &["[200]", "1", "[200]"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_arrays_5() {
    run_cases(&[
        // Regression: a flat UInt32[] whole-array toString must render elements UNSIGNED
        // (4294967295), not as a signed -1. Single-element index must also be unsigned.
        ("test_uint32_flat_array_unsigned_display", r####"import { print } from "std/io"
import { toString } from "std/string"

val a: UInt32[] = [4294967295, 1]
print(toString(a))       // whole-array JSON
print(toString(a[0]))    // single element (scalar box path)
"####, &["[4294967295, 1]", "4294967295"]),
        // A flat UInt64[] renders its high-bit element unsigned, not negative.
        ("test_uint64_flat_array_unsigned_display", r####"import { print } from "std/io"
import { toString } from "std/string"

val b: UInt64[] = [18446744073709551615, 0]
print(toString(b))
print(toString(b[0]))
"####, &["[18446744073709551615, 0]", "18446744073709551615"]),
        // Issue #106 review: an if/match with an array-VALUE branch checked against a wider numeric
        // array keeps the infer-then-convert path (no union of array widths, no reinterpretation).
        ("test_array_branch_value_widens_to_expected_array", r####"import { print } from "std/io"
val xs: Int64[] = [1, 2, 3]
val ys: Int64[] = [3]
val c = true
val f = (): Int64[] => if c then xs else ys
val v: Int64[] = if c then xs else ys
val w: Int64[] = if c then [1, 2] else [3]
val m = (): Int64[] =>
  return match c
    is true => xs
    else => ys
print(f()[2] * 4000000000)
print(v[2] * 4000000000)
print(w[1] * 4000000000)
print(m()[2] * 4000000000)
"####, &["12000000000", "12000000000", "8000000000", "12000000000"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_arrays_6() {
    run_cases(&[
        // slice dispatches on the array's runtime element type: a UInt8[] yields a UInt8[]
        // (indexes without sign wrap), an Int32[] an Int32[], a tagged array a tagged array.
        ("test_slice_preserves_element_type", r####"import { print } from "std/io"
import { toString } from "std/string"
import { slice, length } from "std/array"

val bytes: UInt8[] = [10, 200, 30, 40, 50]
val sub: UInt8[] = slice(bytes, 1, 4)
print(toString(length(sub)))   // 3
print(toString(sub[0]))        // 200 (no sign wrap → still flat u8)

val ints: Int32[] = [100, 200, 300, 400]
print(toString(slice(ints, 2, 4)[0]))   // 300

val words = ["a", "b", "c", "d"]
print(slice(words, 0, 2)[1])   // b
"####, &["3", "200", "300", "b"]),
        // `sort` over a `[]`+push (tagged-read) array sorts correctly. The inline scalar-sort fast path
        // reads each source element via the representation-agnostic tagged path (`lin_array_get_tagged`),
        // which returns a fresh +1 box that the copy-in loop unboxes to the flat buffer; that box must be
        // reclaimed per element (it was leaked one box/element/sort — the ~16 B/elem `sort` result leak).
        // This asserts correctness of that path; the leak itself is gated by the ASan harness.
        ("test_sort_over_push_built_array_correct", r####"import { print } from "std/io"
import { toString } from "std/string"
import { sort, push, length } from "std/array"
val xs: Int32[] = []
push(xs, 5)
push(xs, 2)
push(xs, 8)
push(xs, 1)
push(xs, 9)
push(xs, 3)
val sorted = sort(xs, (a, b) => a - b)
print(toString(sorted))
print(toString(length(sorted)))
"####, &["[1, 2, 3, 5, 8, 9]", "6"]),
        ("test_tuple_arity_arms_exhaustive_run", r####"import { print } from "std/io"
import { toString } from "std/string"
val f = (x: [Int32] | [Int32, Int32]): Int32 =>
  return match x
    is [a] => a
    is [a, b] => a + b
val p: [Int32, Int32] = [1, 2]
val q: [Int32] = [5]
print(f(p).toString())
print(f(q).toString())
"####, &["3", "5"]),
        // ADR-010: a `String` read at the literal union it was narrowed to is boxed with its own reference
        // to the string. Stored into arrays (borrowed param, split elements, flatMap) it must not alias the
        // caller's string: this double-freed ("refcount underflow") before the read took a reference.
        ("test_is_literal_narrowed_string_stored_in_arrays", r####"
import { print } from "std/io"
import { split } from "std/string"
import { map, flatMap } from "std/iter"
import { compact } from "std/array"
type StopId = "r" | "o" | "y" | "g" | "b" | "v"
val one = (c: String): StopId[] =>
  return match c
    is StopId => [c]
    else => []
val viaFlat = (s: String): StopId[] => s.split("").flatMap(one)
val viaLambda = (s: String): StopId[] =>
  return s.split("").flatMap(c =>
    match c
      is StopId => [c]
      else => []
  )
val viaCompact = (s: String): StopId[] =>
  return s.split("").map(c =>
    match c
      is StopId => c
      else => null
  ).compact()
val target: StopId[] = "roygbx".split("").map(c =>
  match c
    is StopId => c
    else => null
).compact()
print(viaFlat("rox"))
print(viaLambda("goxv"))
print(viaCompact("byx"))
print(target)
"####, &["[\"r\", \"o\"]", "[\"g\", \"o\", \"v\"]", "[\"b\", \"y\"]", "[\"r\", \"o\", \"y\", \"g\", \"b\"]"]),
    ]);
}

/// #910: an array read is positive-only (spec §7.1). A negative index is the out-of-bounds error for
/// every array representation; it used to wrap to `len + idx` outside Int32/Int64/Float64 arrays.
/// `std/array.at` is the negative-aware accessor and keeps working.
#[test]
fn test_array_read_negative_index_is_out_of_bounds() {
    let prelude = r#"import { print } from "std/io"
import { toString } from "std/string"
import { at } from "std/array"
type R = { "a": Int32, "b": Int32 }
type N = { "a": String }
type S = { "kind": "a", "v": Int32 } | { "kind": "b", "w": String }
val neg = (n: Int32): Int32 => 0 - n
"#;
    let cases = [
        ("flat Int32", "val a = [1, 2, 3]\nprint(toString(a[neg(1)]))", "array index -1 out of bounds (len 3)"),
        ("flat Float64", "val a = [1.5, 2.5]\nprint(toString(a[neg(2)]))", "array index -2 out of bounds (len 2)"),
        ("flat literal index", "val a = [1, 2, 3]\nprint(toString(a[-1]))", "array index -1 out of bounds (len 3)"),
        ("flat UInt8", "val a: UInt8[] = [1u8, 2u8]\nprint(toString(a[neg(1)]))", "array index -1 out of bounds (len 2)"),
        ("flat UInt32", "val a: UInt32[] = [1u32, 2u32]\nprint(toString(a[neg(1)]))", "array index -1 out of bounds (len 2)"),
        ("Boolean[]", "val a = [true, false, true]\nprint(toString(a[neg(1)]))", "array index -1 out of bounds (len 3)"),
        ("String[]", "val a = [\"x\", \"y\", \"z\"]\nprint(a[neg(1)])", "array index -1 out of bounds (len 3)"),
        ("record[] scalar field", "val a: R[] = [{ \"a\": 1, \"b\": 2 }, { \"a\": 3, \"b\": 4 }]\nprint(toString(a[neg(1)][\"a\"]))", "array index -1 out of bounds (len 2)"),
        ("record[] whole element", "val a: R[] = [{ \"a\": 1, \"b\": 2 }, { \"a\": 3, \"b\": 4 }]\nval r = a[neg(1)]\nprint(toString(r))", "array index -1 out of bounds (len 2)"),
        ("record[] string field", "val a: N[] = [{ \"a\": \"p\" }, { \"a\": \"q\" }]\nprint(a[neg(1)][\"a\"])", "array index -1 out of bounds (len 2)"),
        ("sum[]", "val a: S[] = [{ \"kind\": \"a\", \"v\": 1 }, { \"kind\": \"b\", \"w\": \"x\" }]\nprint(toString(a[neg(1)]))", "array index -1 out of bounds (len 2)"),
        ("union[]", "val a: (Int32 | String)[] = [1, \"y\", 3]\nprint(toString(a[neg(3)]))", "array index -3 out of bounds (len 3)"),
        ("nested", "val a = [[1, 2], [3, 4]]\nprint(toString(a[neg(1)]))", "array index -1 out of bounds (len 2)"),
        ("function[]", "val a: (() => Int32)[] = [() => 1, () => 2]\nprint(toString(a[neg(1)]()))", "array index -1 out of bounds (len 2)"),
        ("AnyVal", "val a: AnyVal = [1, \"y\"]\nprint(toString(a[neg(1)]))", "array index -1 out of bounds (len 2)"),
    ];
    for (name, body, want) in cases {
        let err = run_expecting_fault(&format!("{prelude}{body}\n"));
        assert!(err.contains(want), "{name}: expected `{want}`, got: {err}");
    }
    let out = run(&format!(
        "{prelude}val a = [\"x\", \"y\", \"z\"]\nprint(a.at(neg(1)))\nval r: R[] = [{{ \"a\": 1, \"b\": 2 }}, {{ \"a\": 3, \"b\": 4 }}]\nprint(toString(r.at(neg(1))))\n"
    ));
    assert_eq!(out, vec!["z", "{\"a\": 3, \"b\": 4}"]);
}

/// A read with a negative `Int32` index reports the signed index in the fault, for flat scalar arrays
/// and for packed sum arrays, with an index just past the end for contrast.
#[test]
fn test_array_read_negative_index_reports_signed_index() {
    let prelude = r#"import { print } from "std/io"
import { toString } from "std/string"
type S = { "kind": "a", "v": Int32 } | { "kind": "b", "w": String }
val neg = (n: Int32): Int32 => 0 - n
"#;
    let cases = [
        ("flat Int32", "val a = [1, 2, 3]\nprint(toString(a[neg(1)]))", "array index -1 out of bounds (len 3)"),
        ("flat Int32 large negative", "val a = [1, 2, 3]\nprint(toString(a[neg(2147483647)]))", "array index -2147483647 out of bounds (len 3)"),
        ("flat Float64", "val a = [1.5, 2.5]\nprint(toString(a[neg(2)]))", "array index -2 out of bounds (len 2)"),
        ("flat Int32 past end", "val a = [1, 2, 3]\nprint(toString(a[neg(0 - 3)]))", "array index 3 out of bounds (len 3)"),
        ("sum[]", "val a: S[] = [{ \"kind\": \"a\", \"v\": 1 }, { \"kind\": \"b\", \"w\": \"x\" }]\nprint(toString(a[neg(2)]))", "array index -2 out of bounds (len 2)"),
    ];
    for (name, body, want) in cases {
        let err = run_expecting_fault(&format!("{prelude}{body}\n"));
        assert!(err.contains(want), "{name}: expected `{want}`, got: {err}");
    }
}

/// A loop that reads a module-level `val` array and also grows it must see the new length and data
/// pointer on every pass: the header loads of a flat array are hoisted only out of loops that cannot
/// resize it.
#[test]
fn test_global_flat_array_grown_in_loop_is_read_fresh() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { while } from "std/iter"
val xs: Int32[] = [1, 2, 3, 4]
var i = 0
var total = 0
while(() =>
  if i < 64 then
    push(xs, i)
    total = total + xs[length(xs) - 1] + xs[0]
    i = i + 1
    true
  else
    false
)
print(toString(total))
print(toString(length(xs)))
"#);
    assert_eq!(out, vec!["2080", "68"]);
}

fn emit_unoptimised_ir(source: &str, tag: &str, envs: &[(&str, &str)]) -> String {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_{tag}_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_{tag}_{id}"));
    let ll_path = ws.join(format!("target/lin_test_{tag}_{id}.ll"));
    fs::write(&src, source).unwrap();
    let mut cmd = lin_cmd();
    cmd.args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("failed to invoke lin");
    let ll = fs::read_to_string(&ll_path).unwrap_or_default();
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&bin);
    let _ = fs::remove_file(&ll_path);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    ll
}

/// The in-bounds test of an `Int32` index is one unsigned compare of the zero-extended index against the
/// length clamped to 2^31, so a negative index (zero-extended to at least 2^31) cannot land inside an
/// array longer than 2^31 elements. A real array that long is too big for CI, so the clamp is asserted
/// in the emitted IR, for reads and writes.
#[test]
fn test_int32_index_bounds_are_clamped_for_huge_arrays() {
    let ll = emit_unoptimised_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
val neg = (n: Int32): Int32 => 0 - n
val a = [1, 2, 3]
var b = [1, 2, 3]
val i = neg(1)
b[i] = 4
print(toString(a[i]))
"#,
        "idx_clamp",
        &[],
    );
    assert!(ll.contains("%idx_bound = select"), "read bound is not clamped:\n{ll}");
    assert!(ll.contains("2147483648"), "the clamp is not 2^31");
    assert!(ll.contains("= zext i32"), "the index is not zero-extended");
}

#[test]
fn test_unique_over_record_arrays_uses_structural_equality() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { length, unique, push } from "std/array"
import { for, map, range } from "std/iter"

type Inner = { "k": Int32, "tag": String }
type Row = { "id": Int32, "name": String, "inner": Inner, "w": Float64 }
type Opt = { "id": Int32, "note": String | Null }
type Tags = { "id": Int32, "tags": String[] }

val mk = (id: Int32, name: String, k: Int32, w: Float64): Row => { "id": id, "name": name, "inner": { "k": k, "tag": "t${k}" }, "w": w }
val zero: Float64 = 0.0
val nan: Float64 = zero / zero
val rows: Row[] = [mk(1, "a", 1, 1.5), mk(2, "b", 1, 1.5), mk(1, "a", 1, 1.5), mk(1, "a", 2, 1.5), mk(2, "b", 1, 1.5), mk(1, "a", 1, 2.5)]
print(unique(rows).map(r => "${r["id"]}${r["name"]}${r["inner"]["k"]}${r["w"]}").toString())

val nans: Row[] = [mk(1, "a", 1, nan), mk(1, "a", 1, nan), mk(2, "b", 1, 1.0), mk(2, "b", 1, 1.0)]
print(length(unique(nans)))
val sameNan = mk(9, "z", 1, nan)
print(length(unique([sameNan, sameNan])))

val negz: Float64 = -1.0 * zero
print(length(unique([mk(1, "a", 1, zero), mk(1, "a", 1, negz)])))

val opts: Opt[] = [{ "id": 1, "note": null }, { "id": 1, "note": "x" }, { "id": 1, "note": null }, { "id": 1, "note": "x" }]
print(length(unique(opts)))

val tags: Tags[] = [{ "id": 1, "tags": ["a", "b"] }, { "id": 1, "tags": ["a", "b"] }, { "id": 1, "tags": ["a"] }]
print(length(unique(tags)))

val empty: Row[] = []
print(length(unique(empty)))

val big: Row[] = range(0, 2000).map((i: Int32): Row => mk(i % 700, "n${i % 700}", i % 7, 0.5))
val u = unique(big)
print("${length(u)} ${u[0]["id"]} ${u[699]["id"]}")
val src = [mk(5, "s", 1, 1.0), mk(5, "s", 1, 1.0)]
val dd = unique(src)
dd[0]["name"] = "changed"
print("${src[0]["name"]} ${dd[0]["name"]}")"#;
    let expected: Vec<&str> = vec![
        r#"["1a11.5", "2b11.5", "1a21.5", "1a12.5"]"#,
        "3",
        "2",
        "1",
        "2",
        "2",
        "0",
        "700 0 699",
        "changed changed",
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

/// Every flat scalar element type with the literal suffix that spells a value of it.
const FLAT_SCALAR_TYPES: [(&str, &str, bool); 10] = [
    ("Int8", "i8", false),
    ("UInt8", "u8", false),
    ("Int16", "i16", false),
    ("UInt16", "u16", false),
    ("Int32", "i32", false),
    ("UInt32", "u32", false),
    ("Int64", "i64", false),
    ("UInt64", "u64", false),
    ("Float32", "f32", true),
    ("Float64", "f64", true),
];

fn flat_lit(n: u32, suffix: &str, float: bool) -> String {
    if float { format!("{n}.0{suffix}") } else { format!("{n}{suffix}") }
}

/// Every element load and store of a flat scalar array carries a TBAA element tag, and the header
/// (`len`, `data`) loads carry a different one, so a store through the data pointer cannot make LLVM
/// reload the header.
#[test]
fn test_flat_scalar_element_accesses_are_tbaa_tagged() {
    for (ty, sfx, float) in FLAT_SCALAR_TYPES {
        let (one, two) = (flat_lit(1, sfx, float), flat_lit(2, sfx, float));
        let src = format!(
            "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\n\
             val f = (a: {ty}[], i: Int32): {ty} =>\n\
             \x20 a[i] = a[i] + a[1]\n\
             \x20 return a[i]\n\
             print(toString(f([{one}, {two}], 0)))\n"
        );
        let ll = emit_unoptimised_ir(&src, "tbaa_elem", &[]);
        let gets: Vec<&str> = ll.lines().filter(|l| l.contains("= load") && l.contains("%flat_elem_p")).collect();
        assert!(!gets.is_empty(), "{ty}: no flat element load in the IR:\n{ll}");
        for l in &gets {
            assert!(l.contains("!tbaa"), "{ty}: untagged element load: {l}");
        }
        let stores: Vec<&str> = ll.lines().filter(|l| l.trim_start().starts_with("store") && l.contains("%fset_elem_p")).collect();
        assert!(!stores.is_empty(), "{ty}: no flat element store in the IR:\n{ll}");
        for l in &stores {
            assert!(l.contains("!tbaa"), "{ty}: untagged element store: {l}");
        }
        let elem_tags: std::collections::HashSet<&str> = gets.iter().chain(stores.iter())
            .filter_map(|l| l.rsplit("!tbaa ").next()).collect();
        let hdr: Vec<&str> = ll.lines().filter(|l| l.contains("= load") && (l.contains("%flat_len_p") || l.contains("%flat_data_pp")))
            .filter_map(|l| l.rsplit("!tbaa ").next()).collect();
        assert!(!hdr.is_empty(), "{ty}: no header load in the IR");
        assert_eq!(elem_tags.len(), 1, "{ty}: element accesses disagree on the tag: {elem_tags:?}");
        assert!(hdr.iter().all(|t| !elem_tags.contains(t)), "{ty}: header and element share a TBAA tag");
    }
}

/// Signed and unsigned element types of one width share storage, so they share a TBAA class; types of
/// different width or int-vs-float kind do not.
#[test]
fn test_flat_scalar_tbaa_classes_follow_storage() {
    let tag_of = |ty: &str, sfx: &str, float: bool| {
        let (one, two) = (flat_lit(1, sfx, float), flat_lit(2, sfx, float));
        let src = format!(
            "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\n\
             val f = (a: {ty}[], i: Int32): {ty} =>\n\
             \x20 a[i] = a[1]\n\
             \x20 return a[i]\n\
             print(toString(f([{one}, {two}], 0)))\n"
        );
        let ll = emit_unoptimised_ir(&src, "tbaa_class", &[]);
        let line = ll.lines().find(|l| l.contains("= load") && l.contains("%flat_elem_p")).expect("element load");
        let id = line.rsplit("!tbaa !").next().unwrap().trim().to_string();
        let def = ll.lines().find(|l| l.starts_with(&format!("!{id} = "))).expect("tag node").to_string();
        let ty_id: String = def.split("= !{!").nth(1).unwrap().chars().take_while(|c| c.is_ascii_digit()).collect();
        ll.lines().find(|l| l.starts_with(&format!("!{ty_id} = "))).expect("type node").to_string()
    };
    assert_eq!(tag_of("Int32", "i32", false), tag_of("UInt32", "u32", false));
    assert_eq!(tag_of("Int8", "i8", false), tag_of("UInt8", "u8", false));
    assert_ne!(tag_of("Int32", "i32", false), tag_of("Float32", "f32", true));
    assert_ne!(tag_of("Int64", "i64", false), tag_of("Float64", "f64", true));
    assert_ne!(tag_of("Int16", "i16", false), tag_of("Int32", "i32", false));
}

/// Growing an array inside a loop that reads and writes its elements, and passing one array as both
/// arguments of a function that reads one and writes the other, must behave as the sequential program
/// says for every flat scalar type.
#[test]
fn test_flat_scalar_grow_and_alias_in_loop_for_every_type() {
    for (ty, sfx, float) in FLAT_SCALAR_TYPES {
        let l = |n| flat_lit(n, sfx, float);
        let src = format!(
            r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ push, length }} from "std/array"
import {{ range, for }} from "std/iter"
val grow = (): Boolean =>
  val xs: {ty}[] = [{l1}, {l2}]
  range(0, 40).for(i =>
    push(xs, {l1})
    xs[0] = xs[0] + xs[length(xs) - 1]
    xs[1] = xs[1] + xs[0] - xs[0]
  )
  return xs[0] == {l41} && xs[1] == {l2} && length(xs) == 42
val fold = (p: {ty}[], q: {ty}[]): Null =>
  range(0, length(p)).for(i => p[i] = p[i] + q[length(q) - 1 - i])
val alias = (): Boolean =>
  val a: {ty}[] = [{l1}, {l2}, {l3}, {l4}]
  fold(a, a)
  return a[0] == {l5} && a[1] == {l5} && a[2] == {l8} && a[3] == {l9}
val distinct = (): Boolean =>
  val a: {ty}[] = [{l1}, {l2}, {l3}, {l4}]
  val b: {ty}[] = [{l1}, {l2}, {l3}, {l4}]
  fold(a, b)
  return a[0] == {l5} && a[1] == {l5} && a[2] == {l5} && a[3] == {l5}
print(toString(grow()))
print(toString(alias()))
print(toString(distinct()))
"#,
            l1 = l(1), l2 = l(2), l3 = l(3), l4 = l(4), l5 = l(5), l8 = l(8), l9 = l(9), l41 = l(41),
        );
        assert_eq!(run(&src), vec!["true", "true", "true"], "{ty}");
    }
}

/// A fault part-way through a loop that updates several flat arrays happens at the same index with the
/// same message, and every earlier write is visible, for every flat scalar type.
#[test]
fn test_flat_scalar_fault_mid_loop_keeps_earlier_writes() {
    for (ty, sfx, float) in FLAT_SCALAR_TYPES {
        let l = |n| flat_lit(n, sfx, float);
        let src = format!(
            r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ range, for }} from "std/iter"
val a: {ty}[] = [{l1}, {l1}, {l1}, {l1}, {l1}, {l1}]
val b: {ty}[] = [{l2}, {l2}, {l2}]
range(0, 6).for(i =>
  a[i] = a[i] + b[i]
  print("${{i}} ${{toString(a[i] == {l3})}}")
)
"#,
            l1 = l(1), l2 = l(2), l3 = l(3),
        );
        let stdout = run_failing_binary_stdout(&src);
        assert_eq!(stdout.lines().collect::<Vec<_>>(), vec!["0 true", "1 true", "2 true"], "{ty}");
        assert_fault_at(&run_failing_binary(&src), 7, 18, "array index 3 out of bounds (len 3)");
    }
}

fn assert_all_backends(src: &str, expected: &[&str]) {
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// An `[]` branch joined with a non-array branch must keep its array: the merge is a union (or AnyVal),
// not the other branch's type.
#[test]
fn test_empty_array_branch_joined_with_scalar_or_record_as_anyval() {
    let src = r##"import { print } from "std/io"
val f = (c: Boolean): AnyVal => if c then 1 else []
val g = (c: Boolean): AnyVal => if c then [] else { "n": 1 }
print("${f(true)} ${f(false)}")
print("${g(true)} ${g(false)}")
"##;
    assert_all_backends(src, &["1 []", "[] {\"n\": 1}"]);
}

#[test]
fn test_empty_array_in_every_anyval_position() {
    let src = r##"import { print } from "std/io"
val m = (k: Int32): AnyVal =>
  match k
    is 1 => []
    is 2 => 7
    is 3 => "s"
    else => { "a": [] }
val nested = (a: Boolean, b: Boolean): AnyVal =>
  if a then (if b then [] else 1) else (if b then "x" else [])
val coal = (x: AnyVal): AnyVal => x ?? []
val ints = (c: Boolean): AnyVal => if c then [1, 2] else []
val strs = (c: Boolean): AnyVal => if c then ["a", "b"] else []
val u = (c: Boolean): Int32[] | Null => if c then [] else null
val u2 = (c: Boolean): Int32[] | String => if c then [] else "q"
val ident = (x: AnyVal): AnyVal => x
val v1: AnyVal = if true then [] else 3
var v2: AnyVal = if false then [] else 3
v2 = if true then [] else { "k": 1 }
print("${m(1)} ${m(2)} ${m(3)} ${m(4)}")
print("${nested(true, true)} ${nested(true, false)} ${nested(false, true)} ${nested(false, false)}")
print("${coal(null)} ${coal(5)}")
print("${ints(true)} ${ints(false)} ${strs(true)} ${strs(false)}")
print("${u(true)} ${u(false)} ${u2(true)} ${u2(false)}")
print("${v1} ${v2}")
print("${ident(if true then [] else 1)} ${ident(if false then [] else 1)}")
val o: AnyVal = { "f": if true then [] else 1, "g": [if false then [] else 2] }
print("${o}")
val arr: AnyVal[] = [if true then [] else 1, if false then [] else "z"]
print("${arr}")
"##;
    assert_all_backends(
        src,
        &[
            "[] 7 s {\"a\": []}",
            "[] 1 x []",
            "[] 5",
            "[1, 2] [] [\"a\", \"b\"] []",
            "[] null [] q",
            "[] []",
            "[] 1",
            "{\"f\": [], \"g\": [2]}",
            "[[], \"z\"]",
        ],
    );
}

#[test]
fn test_empty_array_joined_value_is_mutable_afterwards() {
    let src = r##"import { print } from "std/io"
import { push } from "std/array"
val pick = (c: Boolean, xs: String[]): String[] => if c then [] else xs
val a = pick(true, ["q"])
push(a, "x")
print("${a}")
val b = if false then [] else [1, 2, 3]
push(b, 4)
print("${b}")
val c: AnyVal[] = if true then [] else [1]
push(c, "s")
push(c, 2)
c[0] = { "k": [] }
print("${c}")
var d: AnyVal = if true then [] else 0
d = if false then [] else "str"
print("${d}")
val e = (k: Int32): Float64[] | Null =>
  match k
    is 1 => []
    is 2 => null
    else => [1.5]
print("${e(1)} ${e(2)} ${e(3)}")
val g = (): AnyVal =>
  val t = if true then [] else "z"
  return t
print("${g()}")
"##;
    assert_all_backends(
        src,
        &["[\"x\"]", "[1, 2, 3, 4]", "[{\"k\": []}, 2]", "str", "[] null [1.5]", "[]"],
    );
}

#[test]
fn test_empty_array_joined_with_scalar_array_is_flat_after_if() {
    let out = run(r##"import { print } from "std/io"
import { push, set, length } from "std/array"
import { map } from "std/iter"
val c = true
val y = if c then [] else [1, 2]
y.push(8)
print("${y}")
val e = (q: Boolean) => if q then [] else [1, 2]
val z = e(true)
z.push(9)
z.set(0, 7)
print("${z} ${z[0]} ${z.length} ${z.map(x => x + 1)}")
val f = (q: Boolean) => if q then [] else [1.5, 2.5]
val w = f(true)
w.push(2.5)
print("${w}")
val b = (q: Boolean) => if q then [] else [true]
val bb = b(true)
bb.push(false)
print("${bb}")
val s = (q: Boolean) => if q then [] else ["a"]
val ss = s(true)
ss.push("b")
print("${ss}")
"##);
    assert_eq!(out, vec!["[8]", "[7] 7 1 [8]", "[2.5]", "[false]", "[\"b\"]"]);
}

#[test]
fn test_empty_array_joined_with_scalar_array_is_flat_after_match_and_coalesce() {
    let out = run(r##"import { print } from "std/io"
import { push } from "std/array"
val m = (q: Boolean, xs: UInt8[]) =>
  match q
    is true => []
    else => xs
val a = m(true, [1, 2])
a.push(200)
print("${a}")
val n = (q: Boolean, xs: Int64[]) => (if q then null else xs) ?? []
val b = n(true, [1])
b.push(5)
print("${b}")
val k = (q: Boolean, u: Boolean, xs: Float64[]) => if q then [] else if u then xs else []
val d = k(false, false, [1.5])
d.push(0.25)
print("${d}")
val nested = (q: Boolean, u: Boolean, xs: Int16[]) => if q then (if u then [] else xs) else []
val g = nested(true, true, [3])
g.push(4)
print("${g}")
val h = (q: Boolean, xs: Int32[]) =>
  if q then
    val t = 1
    []
  else xs
val i = h(true, [1])
i.push(6)
print("${i}")
"##);
    assert_eq!(out, vec!["[200]", "[5]", "[0.25]", "[4]", "[6]"]);
}

#[test]
fn test_empty_array_joined_with_scalar_array_across_thread_and_field() {
    let out = run(r##"import { print } from "std/io"
import { push } from "std/array"
import { async, await } from "std/async"
val mk = (q: Boolean, xs: Int32[]) => if q then [] else xs
val p = async(() => mk(true, [1, 2]))
val r = await(p)
if r is Error then
  print("err")
else
  r.push(8)
  print("${r}")
val o = (q: Boolean) => {"a": if q then [] else [1, 2]}
val x = o(true)["a"]
x.push(9)
print("${x}")
"##);
    assert_eq!(out, vec!["[8]", "[9]"]);
}

#[test]
fn test_empty_array_inside_joined_object_is_flat() {
    let out = run(r##"import { print } from "std/io"
import { push } from "std/array"
val f = (c: Boolean) =>
  val o = if c then { "a": [] } else { "a": [1, 2] }
  o["a"].push(8)
  print("${o["a"]}")
f(true)
val g = (c: Boolean) =>
  val o = if c then { "a": { "b": [] }, "l": [{ "x": 1 }] } else { "a": { "b": [1.5] }, "l": [] }
  o["a"]["b"].push(2.5)
  print("${o["a"]["b"]}")
g(true)
val h = (c: Boolean, xs: Int32[]) => [...(if c then [] else xs), 1]
print("${h(true, [5])}")
"##);
    assert_eq!(out, vec!["[8]", "[2.5]", "[1]"]);
}

#[test]
fn test_empty_array_from_unannotated_call_joined_with_typed_array_is_rejected() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { push } from "std/array"
val mk = () => []
val f = (c: Boolean) =>
  val y = if c then mk() else [1, 2]
  y.push(8)
  print("${y}")
f(true)
"#);
    assert!(
        err.contains("cannot infer the element type of this empty array"),
        "expected the empty-array annotation error, got: {err}"
    );
}

#[test]
fn test_empty_array_from_annotated_call_joined_with_typed_array_is_flat() {
    let out = run(r##"import { print } from "std/io"
import { push, length } from "std/array"
val mk = (): Int32[] => []
val f = (c: Boolean) =>
  val y = if c then mk() else [1, 2]
  y.push(8)
  print("${y}")
f(true)
val cb = (xs: Int32[]) => xs.length
print("${cb([])}")
"##);
    assert_eq!(out, vec!["[8]", "0"]);
}

// A tail-recursive scan over a flat scalar array is partially unrolled (`lin_ir::unroll_hint::scan_tail_loops`)
// and its data-pointer load is hoisted out of the loop. The scan answers must not depend on the length
// relative to the unroll factor.
const SCAN_PROLOGUE: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { arrayAllocateFilled, set, length, push } from "std/array"
import { for, range } from "std/iter"

val scanMin = (a: Int32[], j: Int32, best: Int32, n: Int32): Int32 =>
  if j >= n then
    best
  else if a[j] < a[best] then
    scanMin(a, j + 1, j, n)
  else
    scanMin(a, j + 1, best, n)

val build = (n: Int32, seed: Int32): Int32[] =>
  val a = arrayAllocateFilled(n, 0)
  range(0, n).for(i => set(a, i, (i * 7 + seed * 5 + 3) % 11))
  return a
"#;

#[test]
fn test_scan_loop_unrolled_matches_reference_around_the_unroll_factor() {
    let src = format!(
        r#"{SCAN_PROLOGUE}
range(1, 18).for(n =>
  range(0, 4).for(seed =>
    val a = build(n, seed)
    print("${{n}} ${{seed}} ${{toString(scanMin(a, 1, 0, n))}}")
  )
)
"#
    );
    let mut want = Vec::new();
    for n in 1..18i32 {
        for seed in 0..4i32 {
            let a: Vec<i32> = (0..n).map(|i| (i * 7 + seed * 5 + 3) % 11).collect();
            let mut best = 0usize;
            for j in 1..n as usize {
                if a[j] < a[best] {
                    best = j;
                }
            }
            want.push(format!("{n} {seed} {best}"));
        }
    }
    assert_eq!(run(&src), want);
}

#[test]
fn test_scan_loop_empty_and_single_element_arrays() {
    let src = format!(
        r#"{SCAN_PROLOGUE}
val empty: Int32[] = build(0, 1)
val one: Int32[] = build(1, 1)
print(toString(scanMin(empty, 0, 0, 0)))
print(toString(scanMin(one, 1, 0, 1)))
print(toString(scanMin(one, 0, 0, 1)))
"#
    );
    assert_eq!(run(&src), vec!["0", "0", "0"]);
}

#[test]
fn test_scan_loop_out_of_bounds_in_unrolled_body_reports_the_index() {
    for (len, n) in [(6, 9), (8, 9), (9, 12), (4, 5), (1, 2)] {
        let src = format!(
            r#"{SCAN_PROLOGUE}
val a = build({len}, 0)
print(toString(scanMin(a, 1, 0, {n})))
"#
        );
        let err = run_failing_binary(&src);
        assert!(err.contains(&format!("array index {len} out of bounds (len {len})")), "len {len} n {n}: {err}");
        assert_eq!(run_failing_binary_stdout(&src), "", "len {len} n {n}");
    }
}

#[test]
fn test_scan_loop_out_of_bounds_accumulator_start_reports_the_index() {
    let src = format!(
        r#"{SCAN_PROLOGUE}
val a = build(6, 0)
print(toString(scanMin(a, 1, 8, 6)))
"#
    );
    let err = run_failing_binary(&src);
    assert!(err.contains("array index 8 out of bounds (len 6)"), "{err}");

    let neg = format!(
        r#"{SCAN_PROLOGUE}
val a = build(6, 0)
print(toString(scanMin(a, 1, 0 - 3, 6)))
"#
    );
    let err = run_failing_binary(&neg);
    assert!(err.contains("array index -3 out of bounds (len 6)"), "{err}");
}

// A loop that pushes to the array it reads must see the reallocated data pointer, and one that
// reassigns the binding must read the new array.
#[test]
fn test_array_reads_in_loops_that_push_or_reassign_the_array() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { for, range } from "std/iter"

var a: Int32[] = [1]
var sum = 0
range(0, 200).for(i =>
  push(a, i)
  sum = sum + a[i]
)
print(toString(sum))
print(toString(length(a)))

var b: Int32[] = [5, 6, 7]
val other: Int32[] = [50, 60, 70]
var acc = 0
range(0, 3).for(i =>
  acc = acc + b[i]
  if i == 0 then b = other
)
print(toString(acc))

var c: Int32[] = [1, 2, 3, 4]
range(0, 4).for(i =>
  c[i] = c[i] * 10
  acc = acc + c[3 - i]
)
print(toString(acc))
"#;
    let mut sum = 0;
    let mut a = vec![1];
    for i in 0..200 {
        a.push(i);
        sum += a[i as usize];
    }
    assert_eq!(run(src), vec![sum.to_string(), "201".to_string(), "135".to_string(), "172".to_string()]);
}

#[test]
fn test_array_reads_through_an_alias_and_a_closure_that_grows_the_array() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { for, range } from "std/iter"

val a: Int32[] = [0]
val alias = a
val grow = (v: Int32): Null => push(alias, v)
var total = 0
range(0, 100).for(i =>
  grow(i + 1)
  total = total + a[i + 1]
)
print(toString(total))
print(toString(length(a)))
"#;
    assert_eq!(run(src), vec!["5050", "101"]);
}

// #1021: an array passed where a looser element type is expected shares its storage, so a write
// through the looser type would put a value of the wrong type into the caller's array. A function
// that only reads the array keeps accepting it.
const VIEW_HEADER: &str = "import { print } from \"std/io\"\nimport { length, push, set } from \"std/array\"\nimport { for, map } from \"std/iter\"\n";

fn view_source(body: &str) -> String {
    format!("{VIEW_HEADER}{body}")
}

fn assert_view_refused(body: &str, needles: &[&str]) {
    let src = view_source(body);
    let (ok, msg) = check_source(&src);
    assert!(!ok, "expected a compile error for:\n{src}");
    for n in needles {
        assert!(msg.contains(n), "message lacks {n:?}:\n{msg}\nsource:\n{src}");
    }
}

#[test]
fn test_view_push_through_looser_parameter_is_refused() {
    assert_view_refused(
        "val add = (xs: (Int32 | String)[]): Null => push(xs, 42)\nval names: String[] = [\"Ann\"]\nadd(names)\nprint(length(names[1]))\n",
        &["`names` is a String[]", "'add'", "`xs`", "'push'", "writes through it", "declare `names` as `(Int32 | String)[]`", "[...names]"],
    );
}

#[test]
fn test_view_index_assignment_through_looser_parameter_is_refused() {
    assert_view_refused(
        "val put = (xs: (Int32 | String)[]): Null => xs[0] = 42\nval names: String[] = [\"Ann\"]\nput(names)\n",
        &["`names` is a String[]", "'put' writes `xs[..]` as Int32 | String"],
    );
}

#[test]
fn test_view_set_and_shuffle_in_place_are_refused() {
    assert_view_refused(
        "val put = (xs: (Int32 | String)[]): Null => set(xs, 0, 1)\nval names: String[] = [\"a\"]\nput(names)\n",
        &["'set'"],
    );
    let src = "import { shuffleInPlace, seed } from \"std/random\"\nval run = (xs: (Int32 | String)[]): Null =>\n  shuffleInPlace(seed(1), xs)\n  return null\nval names: String[] = [\"a\", \"b\"]\nrun(names)\n";
    let (ok, msg) = check_source(src);
    assert!(!ok && msg.contains("'shuffleInPlace'"), "{msg}");
}

#[test]
fn test_view_write_reached_through_helper_closure_and_alias_is_refused() {
    let names = "val names: String[] = [\"a\"]\n";
    assert_view_refused(
        &format!("val inner = (ys: (Int32 | String)[]): Null => push(ys, 1)\nval outer = (xs: (Int32 | String)[]): Null => inner(xs)\n{names}outer(names)\n"),
        &["'outer'", "'push'"],
    );
    assert_view_refused(
        &format!("val f = (xs: (Int32 | String)[]): Null =>\n  val ys = xs\n  push(ys, 1)\n{names}f(names)\n"),
        &["'push'"],
    );
    assert_view_refused(
        &format!("val f = (xs: (Int32 | String)[]): Null =>\n  val add = (): Null => push(xs, 1)\n  add()\n{names}f(names)\n"),
        &["'push'"],
    );
    assert_view_refused(
        &format!("val f = (xs: (Int32 | String)[]): Null =>\n  xs.for(x => push(xs, 1))\n{names}f(names)\n"),
        &["'push'"],
    );
    assert_view_refused(
        &format!("val f = (xs: (Int32 | String)[]): Null => xs.push(1)\n{names}names.f()\n"),
        &["'push'"],
    );
}

#[test]
fn test_view_returned_or_kept_by_callee_is_refused() {
    assert_view_refused(
        "val same = (xs: (Int32 | String)[]): (Int32 | String)[] => xs\nval names: String[] = [\"a\"]\nval ys = same(names)\npush(ys, 1)\n",
        &["'same' keeps or returns"],
    );
    assert_view_refused(
        "val keep = (xs: (Int32 | String)[]): { \"xs\": (Int32 | String)[] } => { \"xs\": xs }\nval names: String[] = [\"a\"]\nkeep(names)\n",
        &["'keep'"],
    );
}

#[test]
fn test_view_passed_to_function_that_cannot_be_seen_is_refused() {
    assert_view_refused(
        "val run = (xs: (Int32 | String)[], h: ((Int32 | String)[]) => Null): Null => h(xs)\nval names: String[] = [\"a\"]\nrun(names, ys => print(\"x\"))\n",
        &["`names` is a String[]"],
    );
    assert_view_refused(
        "val fs = { \"add\": (xs: (Int32 | String)[]): Null => push(xs, 1) }\nval names: String[] = [\"a\"]\nfs[\"add\"](names)\n",
        &["`names` is a String[]", "can see into", "exact type `String[]`"],
    );
    assert_view_refused(
        "val add = (xs: (Int32 | String)[]): Null => push(xs, 1)\nval g = [add]\nval names: String[] = [\"a\"]\ng[0](names)\n",
        &["`names` is a String[]"],
    );
}

#[test]
fn test_view_stored_in_a_looser_binding_is_refused() {
    let hint = "shares its storage";
    assert_view_refused("val names: String[] = [\"a\"]\nval ys: (Int32 | String)[] = names\npush(ys, 1)\n", &[hint]);
    assert_view_refused("val names: String[] = [\"a\"]\nvar ys: (Int32 | String)[] = []\nys = names\npush(ys, 1)\n", &[hint]);
    assert_view_refused("val names: String[] = [\"a\"]\nval get = (): (Int32 | String)[] => names\npush(get(), 1)\n", &[hint]);
    assert_view_refused("val names: String[] = [\"a\"]\nval rows: (Int32 | String)[][] = [names]\npush(rows[0], 1)\n", &["Expected type"]);
    assert_view_refused(
        "type Row = { \"xs\": (Int32 | String)[] }\nval names: String[] = [\"a\"]\nval r: Row = { \"xs\": names }\npush(r[\"xs\"], 1)\n",
        &[hint],
    );
    assert_view_refused(
        "type Row = { \"xs\": (Int32 | String)[] }\ntype Narrow = { \"xs\": String[] }\nval n: Narrow = { \"xs\": [\"a\"] }\nval r: Row = n\n",
        &["Expected type Row"],
    );
    assert_view_refused("val names: String[] = [\"a\"]\nval ys: (Int32 | String)[] | Null = names\n", &["Expected type"]);
}

#[test]
fn test_view_of_null_and_literal_unions_and_tuples_is_refused() {
    assert_view_refused(
        "val ns: Int32[] = [1]\nval add = (xs: (Int32 | Null)[]): Null => push(xs, null)\nadd(ns)\n",
        &["`ns` is a Int32[]", "'add'"],
    );
    assert_view_refused(
        "val ns: (1 | 2)[] = [1]\nval add = (xs: (1 | 2 | 3)[]): Null => push(xs, 3)\nadd(ns)\n",
        &["`ns` is a (1 | 2)[]", "(1 | 2 | 3)[]"],
    );
    assert_view_refused(
        "val t: [String, Int32] = [\"a\", 1]\nval put = (xs: (Int32 | String)[]): Null => xs[0] = 5\nput(t)\n",
        &["`t` is a [String, Int32]"],
    );
    assert_view_refused(
        "val ns: Int32[][] = [[1]]\nval f = (xs: (Int32 | String)[][]): Null => push(xs[0], \"s\")\nf(ns)\n",
        &["Argument 1"],
    );
}

#[test]
fn test_view_generic_that_writes_is_refused_and_one_that_reads_is_not() {
    assert_view_refused(
        "val add = <T>(xs: (T | Null)[]): Null => push(xs, null)\nval names: String[] = [\"a\"]\nadd(names)\n",
        &["'add'"],
    );
    let ok = view_source("val count = <T>(xs: (T | Null)[]): Int32 => length(xs)\nval names: String[] = [\"a\"]\nprint(count(names))\n");
    assert_eq!(run(&ok), vec!["1"]);
}

#[test]
fn test_view_in_async_thunk_is_refused() {
    let src = "import { async, await } from \"std/async\"\nimport { push } from \"std/array\"\nval add = (xs: (Int32 | String)[]): Null => push(xs, 1)\nval start = (names: String[]) => async(() => add(names))\nawait(start([\"a\"]))\n";
    let (ok, msg) = check_source(src);
    assert!(!ok && msg.contains("'add'"), "{msg}");
}

#[test]
fn test_view_in_another_module_is_refused_and_stays_refused_with_a_warm_cache() {
    let proj = TempProject::new("view_mod", &[(
        "lib.lin",
        "import { push, length } from \"std/array\"\nexport val addInt = (xs: (Int32 | String)[]): Null => push(xs, 42)\nexport val count = (xs: (Int32 | String)[]): Int32 => length(xs)\nexport val viaHelper = (xs: (Int32 | String)[]): Null => addInt(xs)\n",
    )]);
    let lib = proj.path("lib");
    for call in ["addInt(names)", "viaHelper(names)"] {
        let src = format!("import {{ addInt, viaHelper }} from \"{lib}\"\nval names: String[] = [\"a\"]\n{call}\n");
        for _ in 0..2 {
            let (ok, msg) = check_source(&src);
            assert!(!ok && msg.contains("`names` is a String[]") && msg.contains("'push'"), "{msg}");
        }
    }
    let reader = format!("import {{ print }} from \"std/io\"\nimport {{ count }} from \"{lib}\"\nval names: String[] = [\"a\"]\nprint(count(names))\n");
    assert_eq!(run(&reader), vec!["1"]);
    assert_eq!(run(&reader), vec!["1"]);
}

#[test]
fn test_view_of_an_array_by_a_function_that_only_reads_it_still_compiles() {
    let src = view_source(
        r#"val count = (xs: (Int32 | String)[]): Int32 => length(xs)
val label = (xs: (Int32 | String)[]): String =>
  var out = ""
  xs.for(x => out = "${out}${x},")
  return out
val twice = (xs: (Int32 | String)[]): Int32 => count(xs) + count(xs)
val firstOr = (xs: (Int32 | Null)[]): Int32 => xs[0] ?? 0
val copies = (xs: (Int32 | String)[]): (Int32 | String)[] => xs.map(x => x)
val local = (xs: (Int32 | String)[]): Int32 =>
  val inner = (ys: (Int32 | String)[]): Int32 => length(ys)
  return inner(xs)
val names: String[] = ["a", "b"]
val nums: Int32[] = [7]
print(count(names))
print(label(names))
print(twice(names))
print(firstOr(nums))
print(length(copies(names)))
print(local(names))
names.push("c")
print(count(names))
"#,
    );
    assert_eq!(run(&src), vec!["2", "a,b,", "4", "7", "2", "2", "3"]);
}

#[test]
fn test_view_a_fresh_literal_and_an_explicit_copy_are_accepted() {
    let src = view_source(
        r#"val add = (xs: (Int32 | String)[]): Null => push(xs, 42)
val names: String[] = ["a"]
add(["fresh"])
val copy: (Int32 | String)[] = [...names]
add(copy)
print(names)
print(copy)
"#,
    );
    assert_eq!(run(&src), vec![r#"["a"]"#, r#"["a", 42]"#]);
}

#[test]
fn test_view_a_user_function_named_like_a_library_writer_is_not_the_library_one() {
    let src = view_source(
        "val push = (xs: (Int32 | String)[], x: Int32): Int32 => length(xs) + x\nval names: String[] = [\"a\"]\nprint(push(names, 1))\n",
    );
    assert_eq!(run(&src), vec!["2"]);
}

#[test]
fn test_view_passed_to_a_library_function_that_keeps_it_is_refused() {
    assert_view_refused(
        "import { shared } from \"std/async\"\nval keep = (xs: (Int32 | String)[]) => shared(xs)\nval names: String[] = [\"a\"]\nkeep(names)\n",
        &["`names` is a String[]"],
    );
}

fn nullable_read_prog(elem: &str, a: &str, b: &str, use_expr: &str) -> String {
    format!(
        "import {{ print }} from \"std/io\"\n\
         val f = (xs: ({elem} | Null)[], j: Int32): String =>\n  \
           if xs[j] != null then return \"${{{use_expr}}}\"\n  \
           return \"N\"\n\
         print(f([null, {a}], 1))\nprint(f([{b}, null], 0))\nprint(f([{b}, null], 1))\n"
    )
}

#[test]
fn test_narrowed_read_of_nullable_numeric_array_element_reads_the_value() {
    let cases: &[(&str, &str, &str, &str, [&str; 3])] = &[
        ("Int32", "7", "5", "xs[j] + 1", ["8", "6", "N"]),
        ("Int64", "7", "5", "xs[j] + 1", ["8", "6", "N"]),
        ("Int8", "7", "5", "xs[j] + 1", ["8", "6", "N"]),
        ("Int16", "7", "5", "xs[j] + 1", ["8", "6", "N"]),
        ("UInt8", "7", "5", "xs[j] + 1", ["8", "6", "N"]),
        ("UInt16", "7", "5", "xs[j] + 1", ["8", "6", "N"]),
        ("UInt32", "7", "5", "xs[j] + 1", ["8", "6", "N"]),
        ("UInt64", "7", "5", "xs[j] + 1", ["8", "6", "N"]),
        ("Float64", "2.5", "1.5", "xs[j] * 2.0", ["5.0", "3.0", "N"]),
        ("Float32", "2.5", "1.5", "xs[j] * 2.0", ["5.0", "3.0", "N"]),
        ("Boolean", "true", "false", "xs[j]", ["true", "false", "N"]),
        ("1 | 2 | 3", "2", "3", "xs[j] + 1", ["3", "4", "N"]),
        ("\"a\" | \"b\"", "\"b\"", "\"a\"", "xs[j]", ["b", "a", "N"]),
        ("Int32 | String", "7", "\"s\"", "xs[j]", ["7", "s", "N"]),
    ];
    for (elem, a, b, use_expr, want) in cases {
        let out = run(&nullable_read_prog(elem, a, b, use_expr));
        assert_eq!(out, *want, "element type {elem}");
    }
}

#[test]
fn test_narrowed_read_of_nullable_array_element_by_each_narrowing_form() {
    let out = run(r#"import { print } from "std/io"
val eqElse = (xs: (Int32 | Null)[], j: Int32): Int32 =>
  if xs[j] == null then return -1 else return xs[j] * 2
val early = (xs: (Float64 | Null)[], j: Int32): Float64 =>
  if xs[j] == null then return -1.0
  return xs[j] * 2.0
val both = (xs: (Int64 | Null)[], j: Int32): Boolean =>
  return xs[j] != null && xs[j] > 4
val either = (xs: (Int64 | Null)[], j: Int32): Boolean =>
  return xs[j] == null || xs[j] > 4
val asExpr = (xs: (Int32 | Null)[], j: Int32): Int32 =>
  return if xs[j] != null then xs[j] + 100 else 0
print("${eqElse([null, 7], 1)} ${eqElse([5], 0)} ${eqElse([null], 0)}")
print("${early([null, 2.5], 1)} ${early([null], 0)}")
print("${both([null, 7], 1)} ${both([3], 0)} ${both([null], 0)}")
print("${either([null, 7], 1)} ${either([3], 0)} ${either([null], 0)}")
print("${asExpr([null, 7], 1)} ${asExpr([null], 0)}")
"#);
    assert_eq!(out, ["14 10 -1", "5.0 -1.0", "true false false", "true false true", "107 0"]);
}

#[test]
fn test_narrowed_read_of_nullable_element_in_nested_container_reads_the_value() {
    let out = run(r#"import { print } from "std/io"
type R = { "xs": (Int32 | Null)[] }
val nested = (xs: (Float64 | Null)[][], i: Int32, j: Int32): Float64 =>
  if xs[i][j] != null then return xs[i][j] + 1.0
  return 0.0
val inRecord = (q: R, j: Int32): Int32 =>
  if q["xs"][j] != null then return q["xs"][j] + 1
  return 0
val inMap = (m: { String: Int64 | Null }, k: String, j: Int32): Int64 =>
  if m[k] != null then return m[k] + j
  return 0
val viaGeneric = <T>(xs: (T | Null)[], j: Int32, d: T): T =>
  if xs[j] != null then return xs[j]
  return d
val inlineRec = (p: { "xs": (Int32 | Null)[] }, j: Int32): Int32 =>
  if p["xs"][j] != null then return p["xs"][j] + 1
  return 0
print("${nested([[null, 2.5], [3.5]], 0, 1)} ${nested([[null, 2.5], [3.5]], 1, 0)}")
print("${inRecord({ "xs": [null, 7] }, 1)} ${inRecord({ "xs": [null, 7] }, 0)}")
print("${inMap({ "a": 7 }, "a", 1)} ${inMap({ "a": null }, "a", 0)}")
print("${viaGeneric([null, 7], 1, 0)} ${viaGeneric([null, 2.5], 1, 0.0)} ${viaGeneric([null, 4], 0, 9)}")
print("${inlineRec({ "xs": [null, 7] }, 1)}")
"#);
    assert_eq!(out, ["3.5 4.5", "8 0", "8 0", "7 2.5 9", "8"]);
}

#[test]
fn test_narrowed_read_of_nullable_element_in_callbacks_reads_the_value() {
    let out = run(r#"import { print } from "std/io"
import { for, map, reduce, range } from "std/iter"
val xs: (Int32 | Null)[] = [3, null, 5]
val fs: (Float64 | Null)[] = [3.5, null, 5.25]
xs.for(x => if x != null then print("${x + 1}"))
print("${range(0, 3).reduce(0, (a, i) => if xs[i] != null then a + xs[i] else a)}")
print("${range(0, 3).reduce(0.0, (a, i) => if fs[i] != null then a + fs[i] else a)}")
range(0, 3).for(i => if xs[i] != null then print("${xs[i] * 2}"))
"#);
    assert_eq!(out, ["4", "6", "8", "8.75", "6", "10"]);
}

#[test]
fn test_array_literal_spread_of_a_record_array_keeps_the_spread_elements() {
    let src = r##"import { print } from "std/io"
type Base = { "v": Int32 }
type Acc = { "id": Int32, "v": Int32 }
type Named = { "s": String, "v": Int32 }
type Nest = { "tag": String, "inner": Base }
val c0: Base[] = [{ "v": 10 }, { "v": 20 }]
val c1: Base[] = [{ "v": 30 }]
val none: Base[] = []
val accs: Acc[] = [{ "id": 7, "v": 1 }]
val named: Named[] = [{ "s": "x", "v": 4 }]
val ns: Nest[] = [{ "tag": "a", "inner": { "v": 3 } }]
print("${[...c0, { "v": 114 }]}")
print("${[{ "v": 114 }, ...c0]}")
print("${[{ "v": 1 }, ...c0, { "v": 2 }]}")
print("${[...c0, ...c1]}")
print("${[...c0, { "v": 5 }, ...c1, { "v": 6 }]}")
print("${[...none, { "v": 7 }]}")
print("${[...none, ...none]}")
print("${[...c0]}")
print("${[...ns, { "tag": "b", "inner": { "v": 4 } }]}")
val narrower: Base[] = [...accs, ...named, { "v": 8 }]
print("${narrower}")
narrower[0]["v"] = 55
print("${accs}")
val wider: Acc[] = [...accs, { "id": 9, "v": 9 }]
print("${wider}")
val shared: Base[] = [...c0, { "v": 114 }]
shared[0]["v"] = 99
print("${c0}")
val mp: { String: Base } = { "a": { "v": 1 } }
print("${{ ...mp, "b": { "v": 2 } }}")
print("${{ "b": { "v": 2 }, ...mp }}")
"##;
    let want = vec![
        r#"[{"v": 10}, {"v": 20}, {"v": 114}]"#,
        r#"[{"v": 114}, {"v": 10}, {"v": 20}]"#,
        r#"[{"v": 1}, {"v": 10}, {"v": 20}, {"v": 2}]"#,
        r#"[{"v": 10}, {"v": 20}, {"v": 30}]"#,
        r#"[{"v": 10}, {"v": 20}, {"v": 5}, {"v": 30}, {"v": 6}]"#,
        r#"[{"v": 7}]"#,
        "[]",
        r#"[{"v": 10}, {"v": 20}]"#,
        r#"[{"tag": "a", "inner": {"v": 3}}, {"tag": "b", "inner": {"v": 4}}]"#,
        r#"[{"v": 1}, {"v": 4}, {"v": 8}]"#,
        r#"[{"id": 7, "v": 1}]"#,
        r#"[{"id": 7, "v": 1}, {"id": 9, "v": 9}]"#,
        r#"[{"v": 99}, {"v": 20}]"#,
        r#"{"a": {"v": 1}, "b": {"v": 2}}"#,
        r#"{"b": {"v": 2}, "a": {"v": 1}}"#,
    ];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
}

// Position-of-extreme loops are searched vectorised behind a bounds check (`lin_ir::arg_extreme`).
// Every check below compares with an expected answer computed here and with the same program built
// with `LIN_NO_ARGMIN=1`.
const ARG_IMPORTS: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { arrayAllocateFilled, set, length, push } from "std/array"
import { for, range, reduce } from "std/iter"
"#;

const ARG_OPS: [(&str, &str, &str); 4] = [("<", ">", ">="), ("<=", ">=", ">"), (">", "<", "<="), (">=", "<=", "<")];

/// The ways of writing "take `j` if `a[j] OP a[best]`": either operand order, either branch order.
fn arg_picks(op: usize, j: &str) -> [String; 4] {
    let (op, mirrored, negated) = ARG_OPS[op];
    let negated_mirrored = match negated {
        ">=" => "<=",
        "<=" => ">=",
        ">" => "<",
        _ => ">",
    };
    [
        format!("if a[{j}] {op} a[best] then {j} else best"),
        format!("if a[best] {mirrored} a[{j}] then {j} else best"),
        format!("if a[{j}] {negated} a[best] then best else {j}"),
        format!("if a[best] {negated_mirrored} a[{j}] then best else {j}"),
    ]
}

fn arg_recursive(name: &str, ty: &str, pick: &str) -> String {
    format!(
        "val {name} = (a: {ty}[], j: Int32, best: Int32, n: Int32): Int32 =>\n  if j >= n then\n    best\n  else\n    {name}(a, j + 1, {pick}, n)\n\n"
    )
}

fn arg_reduce(name: &str, ty: &str, pick: &str) -> String {
    format!(
        "val {name} = (a: {ty}[], j: Int32, start: Int32, n: Int32): Int32 =>\n  range(j, n).reduce(start, (best, i) => {pick})\n\n"
    )
}

/// What the loop computes, or `None` where it would fault.
fn arg_expected(a: &[i128], j: i64, best: i64, n: i64, op: usize) -> Option<i64> {
    let mut best = best;
    for i in j..n {
        let x = *a.get(usize::try_from(i).ok()?)?;
        let y = *a.get(usize::try_from(best).ok()?)?;
        let take = match ARG_OPS[op].0 {
            "<" => x < y,
            "<=" => x <= y,
            ">" => x > y,
            _ => x >= y,
        };
        if take {
            best = i;
        }
    }
    Some(best)
}

struct ArgElem {
    ty: &'static str,
    suffix: &'static str,
    lo: i128,
    hi: i128,
}

const ARG_ELEMS: [ArgElem; 8] = [
    ArgElem { ty: "Int32", suffix: "i32", lo: -2147483647, hi: 2147483647 },
    ArgElem { ty: "Int64", suffix: "i64", lo: -9223372036854775807, hi: 9223372036854775807 },
    ArgElem { ty: "Int8", suffix: "i8", lo: -127, hi: 127 },
    ArgElem { ty: "UInt8", suffix: "u8", lo: 0, hi: 255 },
    ArgElem { ty: "Int16", suffix: "i16", lo: -32767, hi: 32767 },
    ArgElem { ty: "UInt16", suffix: "u16", lo: 0, hi: 65535 },
    ArgElem { ty: "UInt32", suffix: "u32", lo: 0, hi: 4294967295 },
    ArgElem { ty: "UInt64", suffix: "u64", lo: 0, hi: 9223372036854775807 },
];

/// Arrays for every length, as Lin builders and as the values they hold.
fn arg_arrays(e: &ArgElem, lengths: &[usize]) -> (String, Vec<Vec<i128>>) {
    let lit = |v: i128| format!("{v}{}", e.suffix);
    let (lo, hi) = (e.lo, e.hi);
    let mut src = String::new();
    let mut arrays = Vec::new();
    let mut add = |values: Vec<i128>| {
        let k = arrays.len();
        let n = values.len();
        // The commonest value fills the array; the others are set one by one.
        let fill = values.first().copied().unwrap_or(lo);
        src.push_str(&format!("val arr{k}: {}[] = arrayAllocateFilled({n}, {})\n", e.ty, lit(fill)));
        for (i, v) in values.iter().enumerate().filter(|(_, v)| **v != fill) {
            src.push_str(&format!("set(arr{k}, {i}, {})\n", lit(*v)));
        }
        arrays.push(values);
    };
    for &n in lengths {
        let small = |i: usize| 50 + (i % 3) as i128;
        add(vec![7; n]);
        if n == 0 {
            continue;
        }
        if n <= 100 {
            add((0..n).map(small).collect());
            add((0..n).map(|i| [hi, lo, 1, hi, lo][i % 5]).collect());
            add((0..n).map(|i| ((i * 37 + 11) % 101) as i128).collect());
        }
        let mut places = vec![0, n - 1, 15, 16, 31, 32, n.saturating_sub(16), n.saturating_sub(17)];
        places.retain(|p| *p < n);
        places.sort_unstable();
        places.dedup();
        if n > 100 {
            places.truncate(3);
            places.push(n - 1);
        }
        for p in places {
            let mut v = vec![50; n];
            v[p] = lo;
            v[(p + n / 2) % n] = hi;
            add(v);
        }
    }
    (src, arrays)
}

/// `(j, best, n)` for an array of length `len`, as Lin expressions and as values. A call that would
/// fault (`j < n` with `best` out of bounds) is skipped by both.
fn arg_calls(len: i64) -> Vec<(&'static str, (i64, i64, i64))> {
    vec![
        ("1, 0, len", (1, 0, len)),
        ("0, 0, len", (0, 0, len)),
        ("0, len - 1, len", (0, len - 1, len)),
        ("len / 2, 0, len", (len / 2, 0, len)),
        ("0, len - 1, len / 2", (0, len - 1, len / 2)),
        ("if len < 3 then len else 3, len - 1, len", (len.min(3), len - 1, len)),
        ("len, 0, len", (len, 0, len)),
        ("len, 99, 2", (len, 99, 2)),
        ("0, 99, 0", (0, 99, 0)),
        ("3, -5, 1", (3, -5, 1)),
    ]
}

/// Build and run with and without the search; both must print `want`.
fn arg_differential(src: &str, want: &[String]) {
    let on = run_env(src, &[]);
    let off = run_env(src, &[("LIN_NO_ARGMIN", "1")]);
    assert_eq!(on.len(), want.len());
    for (i, ((on, off), want)) in on.iter().zip(&off).zip(want).enumerate() {
        assert_eq!(on, want, "line {i} with the search");
        assert_eq!(off, want, "line {i} with LIN_NO_ARGMIN=1");
    }
}

fn arg_case(e: &ArgElem, lengths: &[usize], every_spelling: bool) {
    let (builders, arrays) = arg_arrays(e, lengths);
    let mut defs = String::new();
    let mut functions = Vec::new();
    for op in 0..4 {
        for (s, pick) in arg_picks(op, "j").iter().enumerate().take(if every_spelling { 4 } else { 1 }) {
            let name = format!("rec{op}_{s}");
            defs.push_str(&arg_recursive(&name, e.ty, pick));
            functions.push((name, op));
        }
        for (s, pick) in arg_picks(op, "i").iter().enumerate().take(if every_spelling { 4 } else { 1 }) {
            let name = format!("red{op}_{s}");
            defs.push_str(&arg_reduce(&name, e.ty, pick));
            functions.push((name, op));
        }
    }
    let calls: Vec<String> = functions.iter().map(|(f, _)| format!("${{toString({f}(a, j, best, n))}}")).collect();
    let mut body = format!(
        "val line = (k: Int32, a: {}[], j: Int32, best: Int32, n: Int32) =>\n  if j >= n || (best >= 0 && best < length(a)) then\n    print(\"${{toString(k)}}: {}\")\n\n",
        e.ty,
        calls.join(" "),
    );
    body.push_str(&format!("val check = (k: Int32, a: {}[]) =>\n  val len = length(a)\n", e.ty));
    for (args, _) in arg_calls(0) {
        body.push_str(&format!("  line(k, a, {args})\n"));
    }
    body.push('\n');
    let mut want = Vec::new();
    for (k, a) in arrays.iter().enumerate() {
        body.push_str(&format!("check({k}, arr{k})\n"));
        let len = a.len() as i64;
        for (_, (j, best, n)) in arg_calls(len) {
            if j < n && !(0..len).contains(&best) {
                continue;
            }
            let answers: Vec<String> = functions
                .iter()
                .map(|(_, op)| arg_expected(a, j, best, n, *op).expect("an in-bounds call").to_string())
                .collect();
            want.push(format!("{k}: {}", answers.join(" ")));
        }
    }
    arg_differential(&format!("{ARG_IMPORTS}{defs}{builders}{body}"), &want);
}

const ARG_LENGTHS: [usize; 16] = [0, 1, 2, 15, 16, 17, 31, 32, 33, 64, 65, 66, 100, 129, 145, 5000];

#[test]
fn test_arg_extreme_int32_every_spelling_matches_reference() {
    arg_case(&ARG_ELEMS[0], &ARG_LENGTHS, true);
}

#[test]
fn test_arg_extreme_int64_every_spelling_matches_reference() {
    arg_case(&ARG_ELEMS[1], &ARG_LENGTHS, true);
}

#[test]
fn test_arg_extreme_other_integer_widths_match_reference() {
    for e in &ARG_ELEMS[2..] {
        arg_case(e, &[0, 1, 15, 16, 17, 33, 100], false);
    }
}

/// Global array and limit, a length limit, a select, inclusive and `!=` counter tests, an offset
/// index, an `Int64` counter and a captured array.
#[test]
fn test_arg_extreme_other_loop_shapes_match_reference() {
    let src = format!(
        r#"{ARG_IMPORTS}
var data = arrayAllocateFilled(200, 0)
range(0, 200).for(i => set(data, i, (i * 73 + 19) % 101))
var count = 200

val global = (j: Int32, best: Int32): Int32 =>
  if j >= count then best
  else if data[j] < data[best] then global(j + 1, j)
  else global(j + 1, best)

val byLength = (a: Int32[], j: Int32, best: Int32): Int32 =>
  if j >= length(a) then best
  else byLength(a, j + 1, if a[j] < a[best] then j else best)

val inclusive = (a: Int32[], j: Int32, best: Int32, last: Int32): Int32 =>
  if j <= last then inclusive(a, j + 1, if a[j] > a[best] then j else best, last)
  else best

val untilEqual = (a: Int32[], j: Int32, best: Int32, n: Int32): Int32 =>
  if j == n then best
  else untilEqual(a, 1 + j, if a[j] <= a[best] then j else best, n)

val offset = (a: Int32[], off: Int32, j: Int32, best: Int32, n: Int32): Int32 =>
  if j >= n then best
  else offset(a, off, j + 1, if a[off + j] < a[best] then off + j else best, n)

val wide = (a: Int32[], j: Int64, best: Int64, n: Int64): Int64 =>
  if j >= n then best
  else wide(a, j + 1i64, if a[j] >= a[best] then j else best, n)

val captured = (a: Int32[]): Int32 =>
  val pick = (from: Int32) => range(from, length(a)).reduce(0, (best, i) => if a[i] < a[best] then i else best)
  return pick(1)

val twice = (n: Int32): Int32 =>
  val low = range(1, n).reduce(0, (best, i) => if data[i] < data[best] then i else best)
  val high = range(1, n).reduce(0, (best, i) => if data[i] > data[best] then i else best)
  return low + high

print(toString(global(1, 0)))
print(toString(global(150, 3)))
print(toString(byLength(data, 1, 0)))
print(toString(inclusive(data, 1, 0, 199)))
print(toString(inclusive(data, 1, 0, 40)))
print(toString(untilEqual(data, 1, 0, 200)))
print(toString(offset(data, 50, 0, 0, 150)))
print(toString(offset(data, -10, 10, 0, 150)))
print(toString(wide(data, 1i64, 0i64, 200i64)))
print(toString(captured(data)))
print(toString(twice(200)))
"#
    );
    let data: Vec<i128> = (0..200).map(|i| (i * 73 + 19) % 101).collect();
    let go = |j, best, n, op| arg_expected(&data, j, best, n, op).unwrap();
    let want = [
        go(1, 0, 200, 0),
        go(150, 3, 200, 0),
        go(1, 0, 200, 0),
        go(1, 0, 200, 2),
        go(1, 0, 41, 2),
        go(1, 0, 200, 1),
        go(50, 0, 200, 0),
        go(0, 0, 140, 0),
        go(1, 0, 200, 3),
        go(1, 0, 200, 0),
        go(1, 0, 200, 0) + go(1, 0, 200, 2),
    ]
    .map(|v| v.to_string());
    arg_differential(&src, &want);
}

/// Exit status and stderr of a build that must fault, with the source at a fixed path so the two
/// builds' messages can be compared whole.
fn arg_fault(path: &std::path::Path, src: &str, envs: &[(&str, &str)]) -> (Option<i32>, String, String) {
    let bin = path.with_extension("bin");
    fs::write(path, src).unwrap();
    let mut cmd = lin_cmd();
    cmd.args(["build", path.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(workspace_root());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let compile = cmd.output().expect("failed to invoke lin binary");
    assert!(compile.status.success(), "{}", String::from_utf8_lossy(&compile.stderr));
    let out = Command::new(&bin).output().expect("failed to run compiled binary");
    let _ = fs::remove_file(path);
    let _ = fs::remove_file(&bin);
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn test_arg_extreme_out_of_bounds_faults_as_without_the_search() {
    let pick = |j: &str| format!("if a[{j}] < a[best] then {j} else best");
    let defs = format!("{}{}", arg_recursive("rec", "Int32", &pick("j")), arg_reduce("red", "Int32", &pick("i")));
    let calls = [
        // limit past the end
        (0, 0, 41),
        (1, 0, 5000),
        (20, 3, 41),
        // best out of range
        (1, 40, 40),
        (1, 4000, 40),
        (1, -1, 40),
        // negative index
        (-1, 0, 40),
        (-100, 0, -50),
        // an Int32 limit at its maximum
        (1, 0, 2147483647),
    ];
    let path = workspace_root().join(format!("target/lin_test_arg_{}.lin", TEST_COUNTER.fetch_add(1, Ordering::SeqCst)));
    for f in ["rec", "red"] {
        for (j, best, n) in calls {
            let src = format!(
                "{ARG_IMPORTS}{defs}val a: Int32[] = arrayAllocateFilled(40, 1)\nprint(\"go\")\nprint(toString({f}(a, {j}, {best}, {n})))\n"
            );
            let on = arg_fault(&path, &src, &[]);
            let off = arg_fault(&path, &src, &[("LIN_NO_ARGMIN", "1")]);
            assert_eq!(on, off, "{f}({j}, {best}, {n})");
            assert!(on.2.contains("out of bounds"), "{f}({j}, {best}, {n}) must fault: {on:?}");
        }
    }
}

/// An empty range reads nothing, so a `best` out of range is returned as it is.
#[test]
fn test_arg_extreme_empty_range_reads_nothing() {
    let pick = |j: &str| format!("if a[{j}] < a[best] then {j} else best");
    let src = format!(
        "{ARG_IMPORTS}{}{}val a: Int32[] = arrayAllocateFilled(0, 0)\nprint(toString(rec(a, 0, 7, 0)))\nprint(toString(red(a, 5, -3, 2)))\n",
        arg_recursive("rec", "Int32", &pick("j")),
        arg_reduce("red", "Int32", &pick("i")),
    );
    arg_differential(&src, &["7".to_string(), "-3".to_string()]);
}

#[test]
fn test_arg_extreme_search_is_emitted_for_both_source_forms() {
    let mut defs = String::new();
    let mut calls = String::new();
    for op in 0..4 {
        for (s, pick) in arg_picks(op, "j").iter().enumerate() {
            defs.push_str(&arg_recursive(&format!("rec{op}_{s}"), "Int32", pick));
            calls.push_str(&format!("print(toString(rec{op}_{s}(a, 1, 0, 3)))\n"));
        }
        for (s, pick) in arg_picks(op, "i").iter().enumerate() {
            defs.push_str(&arg_reduce(&format!("red{op}_{s}"), "Int64", pick));
            calls.push_str(&format!("print(toString(red{op}_{s}(b, 1, 0, 3)))\n"));
        }
    }
    let ir = build_ir(&format!("{ARG_IMPORTS}{defs}val a: Int32[] = [3, 1, 2]\nval b: Int64[] = [3i64, 1i64, 2i64]\n{calls}"));
    assert_eq!(ir.matches("call i64 @__lin_arg").count(), 32);
    for f in ["min_first_i32", "min_last_i32", "max_first_i32", "max_last_i32", "min_first_i64", "max_last_i64"] {
        assert!(ir.contains(&format!("define internal i64 @__lin_arg{f}(")), "{f}");
    }
}

#[test]
fn test_arg_extreme_near_misses_are_left_alone() {
    let near = |ty: &str, extra: &str, step: &str, read: &str| {
        format!(
            "{ARG_IMPORTS}{extra}\nval m = (a: {ty}[], j: Int32, best: Int32, n: Int32): Int32 =>\n  if j >= n then best\n  else m(a, j + {step}, if {read} then j else best, n)\n\nval a: {ty}[] = arrayAllocateFilled(8, {})\nprint(toString(m(a, 1, 0, 8)))\n",
            if ty == "Float64" { "1.5" } else { "1" },
        )
    };
    let less = "a[j] < a[best]";
    let cases = [
        ("float elements", near("Float64", "", "1", less)),
        ("a step of two", near("Int32", "", "2", less)),
        ("another element read", near("Int32", "", "1", "a[j] < a[best + 1]")),
        ("an equality test", near("Int32", "", "1", "a[j] == a[best]")),
        ("a compare with a constant", near("Int32", "", "1", "a[j] < 3")),
        (
            "a call in the body",
            format!(
                "{ARG_IMPORTS}val m = (a: Int32[], j: Int32, best: Int32): Int32 =>\n  if j >= length(a) then best\n  else\n    print(toString(j))\n    return m(a, j + 1, if a[j] < a[best] then j else best)\n\nprint(toString(m([1, 2], 1, 0)))\n"
            ),
        ),
        (
            "a push in the body",
            format!(
                "{ARG_IMPORTS}var seen: Int32[] = []\nval r = range(1, 3).reduce(0, (best, i) =>\n  push(seen, i)\n  return if seen[i - 1] < seen[best] then i else best\n)\nprint(toString(r))\n"
            ),
        ),
        (
            "a record array",
            format!(
                "{ARG_IMPORTS}type R = {{ \"d\": Int32 }}\nval a: R[] = [{{ \"d\": 2 }}, {{ \"d\": 1 }}]\nprint(toString(range(1, 2).reduce(0, (best, i) => if a[i][\"d\"] < a[best][\"d\"] then i else best)))\n"
            ),
        ),
    ];
    for (what, src) in cases {
        assert!(!build_ir(&src).contains("@__lin_arg"), "{what} must not be matched");
    }
}

#[test]
fn test_range_map_filter_some_every_find_do_not_materialise_the_range() {
    let src = r#"import { print } from "std/io"
import { toString, join } from "std/string"
import { range, map, filter, some, every, find } from "std/iter"
val run = (n: Int32): String =>
  val a = range(0, n).map(i => i * 2)
  val b = range(0, n).filter(i => i % 2 == 0)
  val c = range(0, n).some(i => i == 3)
  val d = range(0, n).every(i => i < 3)
  val e = range(0, n).find(i => i == 3)
  val f = range(0, n).map(i => "x${i}")
  val g = range(0, n).map(i => { "v": i })
  val h = range(0, n).map(i => "y${i}").join(",")
  val k = range(0, n).map(i => i + 1).filter(i => i > 1)
  return "${toString(a)} ${toString(b)} ${toString(c)} ${toString(d)} ${toString(e)} ${toString(f)} ${toString(g)} ${h} ${toString(k)}"
print(run(5))
print(run(0))
print(run(-4))
"#;
    let ir = ir_function(&build_ir(src), "run");
    assert!(!ir.is_empty());
    assert!(!ir.contains("std_iter_range"), "the range is materialised:\n{ir}");
    assert_eq!(
        run(src),
        vec![
            "[0, 2, 4, 6, 8] [0, 2, 4] true false 3 [\"x0\", \"x1\", \"x2\", \"x3\", \"x4\"] [{\"v\": 0}, {\"v\": 1}, {\"v\": 2}, {\"v\": 3}, {\"v\": 4}] y0,y1,y2,y3,y4 [2, 3, 4, 5]",
            "[] [] false true null [] []  []",
            "[] [] false true null [] []  []",
        ]
    );
}

#[test]
fn test_counted_range_keeps_bound_order_short_circuit_and_int32_limits() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, filter, some, every, find } from "std/iter"
import { push } from "std/array"
var order: String[] = []
val bound = (n: Int32): Int32 =>
  push(order, "bound ${n}")
  return n
var visited: Int32[] = []
val visit = (x: Int32): Boolean =>
  push(visited, x)
  return x == 2
print(toString(range(bound(0), bound(2000000000)).some(visit)))
print(toString(range(0, 2000000000).find(x => x == 7)))
print(toString(range(0, 2000000000).every(x => x < 3)))
print(toString(order))
print(toString(visited))
print(toString(range(2147483645, 2147483647).map((x, i) => "${x}:${i}")))
print(toString(range(-2147483647 - 1, -2147483646).filter(x => x < 0)))
print(toString(range(2147483647, -2147483647 - 1).map(x => x)))
val lo: Int64 = 4294967296
print(toString(range(lo, lo + 2).map(x => x)))
var n: Int32 = 3
val grow = (x: Int32): Int32 =>
  n = n + 10
  return x + n
print(toString(range(0, n).map(grow)))
"#;
    assert_eq!(
        run(src),
        vec![
            "true",
            "7",
            "false",
            "[\"bound 0\", \"bound 2000000000\"]",
            "[0, 1, 2]",
            "[\"2147483645:0\", \"2147483646:1\"]",
            "[-2147483648, -2147483647]",
            "[]",
            "[0, 1]",
            "[13, 24, 35]",
        ]
    );
}

#[test]
fn test_scalar_map_writes_its_preallocated_result_in_place() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map } from "std/iter"
import { push, set } from "std/array"
import { async, await } from "std/async"
val double = (xs: Int32[]): Int32[] => xs.map(x => x * 2)
var grows: Int32[] = [1, 2, 3]
val grow = (x: Int32): Int32 =>
  push(grows, x + 10)
  return x * 2
var edits: Int32[] = [1, 2, 3]
val edit = (x: Int32): Int32 =>
  set(edits, 2, x + 40)
  return x
val fault = (n: Int32): Int32[] =>
  val two = [1, 2]
  return range(0, n).map(i => two[i])
print(toString(double([4, 5, 6])))
print(toString(grows.map(grow)))
print(toString(grows))
print(toString(edits.map(edit)))
print(toString(range(3, 0).map(i => i)))
print(toString(await(async(() => fault(1000)))))
"#;
    let ir = ir_function(&build_ir(src), "double");
    assert!(ir.contains("fwrite_elem_p"), "no in-place store:\n{ir}");
    assert!(!ir.contains("lin_flat_array_push"), "the result is still pushed to:\n{ir}");
    let out = run(src);
    assert_eq!(out[..5], ["[8, 10, 12]", "[2, 4, 6]", "[1, 2, 3, 11, 12, 13]", "[1, 2, 42]", "[]"]);
    assert!(out[5].contains("array index 2 out of bounds (len 2)"), "{}", out[5]);
}

#[cfg(target_os = "linux")]
#[test]
fn test_stepped_range_for_and_list_match_a_wide_integer_reference() {
    let src = r#"import { print } from "std/io"
import { range, for, map, while } from "std/iter"
import { push } from "std/array"
import { toString } from "std/string"

val reference = (s: Int32, e: Int32, st: Int32): String[] =>
  val out: String[] = []
  val step: Int64 = st
  val end: Int64 = e
  var cur: Int64 = s
  var k = 0
  while(() =>
    val keep = if st > 0 then cur < end else cur > end
    if keep then push(out, "${cur}@${k}")
    cur = cur + step
    k = k + 1
    return keep
  )
  return out

val check = (s: Int32, e: Int32, st: Int32): Null =>
  val want = toString(reference(s, e, st))
  val visited: String[] = []
  range(s, e, st).for((x, k) => push(visited, "${x}@${k}"))
  val list = range(s, e, st)
  val listed = list.map((x, k) => "${x}@${k}")
  if toString(visited) != want then print("for ${s} ${e} ${st}: ${visited} want ${want}")
  if toString(listed) != want then print("list ${s} ${e} ${st}: ${listed} want ${want}")
  return null

val max = 2147483647
val min = -2147483647 - 1
check(0, 100000, 30000)
check(100000, 0, -30000)
check(0, 10, 3)
check(10, 0, -3)
check(5, -10, -3)
check(0, 0, 5)
check(3, 3, -1)
check(10, 0, 3)
check(0, 10, -3)
check(-2000000000, 2000000000, 1000000000)
check(2000000000, -2000000000, -1000000000)
check(min, max, max)
check(max, min, min)
check(max, min, -max)
check(min, max, min)
check(min, max, 1000000007)
check(0, max, max)
check(0, min, min)
check(-1, min, min)
check(max - 7, max, 5)
check(max - 7, max, 1)
check(max - 2, max, max)
check(min + 7, min, -5)
check(min + 7, min, -1)
check(min + 2, min, min)
val literal: Int32[] = []
range(0, 100000, 30000).for(i => push(literal, i))
range(10, 0, -4).for(i => push(literal, i))
range(2147483640, 2147483647, 5).for(i => push(literal, i))
val positions: Int32[] = []
range(5, 8).for((x, k) => push(positions, k))
val byName = (x: Int32, k: Int32): Null => push(positions, x * 10 + k)
range(5, 8).for(byName)
range(20, 0, -7).for(byName)
print(toString(literal))
print(toString(positions))
"#;
    assert_eq!(
        run_with_vmem_cap_kb(src, 4_000_000),
        vec![
            "[0, 30000, 60000, 90000, 10, 6, 2, 2147483640, 2147483645]",
            "[0, 1, 2, 50, 61, 72, 200, 131, 62]",
        ]
    );
}

// A tuple of one numeric type is a `T[]` wherever its static type says so (#1057): nested in a list,
// through a union, or behind a function type, where no conversion happens on the way.
const TUPLE_AS_LIST_CASES: &[(&str, &str, &[&str])] = &[
    (
        "union narrowed to the list member",
        r#"import { print } from "std/io"
type I64s = Int64[]
val k = (b: [Int64, Int64] | Int64[]) =>
  if b is I64s then print("${b[0]} ${b[1]}") else print("tuple")
k([1, 5])
"#,
        &["1 5"],
    ),
    (
        "nested in a list",
        r#"import { print } from "std/io"
import { length } from "std/array"
import { range, reduce } from "std/iter"
type M = [Float64, Float64]
val firsts = (xss: Float64[][]): Float64 =>
  range(0, length(xss)).reduce(0.0, (a, i) => a + xss[i][0])
val second = <T>(xss: T[][]): T => xss[1][1]
val r0: M = [1.5, 2.5]
val r1: M = [3.0, 4.0]
val rows = [r0, r1]
print("${firsts(rows)} ${second(rows)}")
"#,
        &["4.5 4.0"],
    ),
    (
        "behind a function type",
        r#"import { print } from "std/io"
val mk = (a: Float64, b: Float64): [Float64, Float64] => [a, b]
val apply = (f: (Float64, Float64) => Float64[]): Float64 => f(1.0, 2.0)[1]
print("${apply(mk)}")
"#,
        &["2.0"],
    ),
    (
        "a generic pair literal with an indexed position",
        r#"import { print } from "std/io"
import { entries } from "std/object"
val m: { Int32: Int32 } = { 3: 4 }
val pair0 = (xss: Int32[][]): Int32 => xss[0][0] * 10 + xss[0][1]
print("${pair0(m.entries())}")
"#,
        &["34"],
    ),
    (
        "writes through the list member reach the tuple",
        r#"import { print } from "std/io"
import { set } from "std/array"
type Words = Int64[]
val write = (b: [Int64, Int64] | Int64[]) =>
  if b is Words then
    b[0] = 9
    b.set(1, 8)
val t: [Int64, Int64] = [1, 2]
write(t)
print("${t} ${t[0]} ${t[1]}")
"#,
        &["[9, 8] 9 8"],
    ),
    (
        "tuple reads, writes and patterns",
        r#"import { print } from "std/io"
val u: [Float64, Float64] = [1.5, 2.5]
u[0] = 3.5
val [p, q] = u
print("${u} ${u[0]} ${u[1]} ${p} ${q} ${u == [3.5, 2.5]}")
match u
  is [3.5, y] => print("matched ${y}")
  else => print("no match")
val bytes: [UInt8, UInt8] = [200, 100]
val loose: [Int32 | String, UInt8] = [7, 1]
val view: [UInt8 | String, UInt8] = bytes
val any: [AnyVal, Int32] = [1, 2]
any[0] = "s"
print("${bytes[0] + bytes[1]} ${view[1]} ${loose[1]} ${any}")
"#,
        &["[3.5, 2.5] 3.5 2.5 3.5 2.5 true", "matched 2.5", "44 100 1 [\"s\", 2]"],
    ),
    (
        "tuples narrowed out of dynamic data",
        r#"import { print } from "std/io"
import { push } from "std/array"
type Pair = [Float64, Float64]
type Longs = [Int64, Int64]
val both = (pair: Pair): Float64 => pair[0] + pair[1]
val tagged: AnyVal[] = []
tagged.push(1.5)
tagged.push(2.5)
val t: AnyVal = tagged
val packed: AnyVal = [3.5, 4.5]
val narrow: Int32[] = [5, 6]
val n: AnyVal = narrow
if t is Pair then print("${both(t)}")
if packed is Pair then print("${both(packed)}")
if n is Longs then print("${n[0] + n[1]}")
"#,
        &["4.0", "8.0", "11"],
    ),
    (
        "decoded tuples",
        r#"import { print } from "std/io"
import { push } from "std/array"
type Pairs = [Float64, Float64][]
val second01 = (xss: Float64[][]): Float64 => xss[0][1]
val inner: AnyVal[] = []
inner.push(1.5)
inner.push(2.5)
val data: AnyVal = [inner]
val decoded = Pairs.fromJson(data)
match decoded
  is Error => print("error")
  else => print("${second01(decoded)} ${decoded[0][1]}")
"#,
        &["2.5 2.5"],
    ),
];

#[test]
fn test_tuple_of_one_numeric_type_reads_as_a_list() {
    run_cases(TUPLE_AS_LIST_CASES);
}

#[test]
fn test_tuple_store_that_does_not_fit_the_buffer_faults() {
    let err = run_expecting_fault(
        r#"import { print } from "std/io"
val a: [Int32, Int32] = [1, 2]
val b: [Int32 | String, Int32] = a
b[0] = "x"
"#,
    );
    assert!(err.contains("cannot store a String into a flat Int32 array"), "{err}");
}

/// Union values written into a packed tuple through a looser tuple type leave no box behind.
#[test]
fn test_tuple_union_store_into_packed_buffer_does_not_leak() {
    const SRC: &str = r#"
import { for, range } from "std/iter"
val pick = (i: Int32): Float64 | Null => if i >= 0 then 1.5 else null
val t: [Float64, Float64] = [0.5, 0.5]
val u: [Float64 | Null, Float64] = t
range(0, 600).for(i =>
  u[0] = pick(i)
  val fresh: [Float64, Float64] = [1.0, 2.0]
  val rows = [fresh]
)
"#;
    let few = leak_counts_with_leak_runtime_env(SRC, "tuple_store_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&SRC.replace("range(0, 600)", "range(0, 1200)"), "tuple_store_b", &[]);
    if let (Some((few_live, _)), Some((many_live, _))) = (few, many) {
        assert_eq!(few_live, many_live, "live allocations grow with the number of stores");
    }
}

#[test]
fn test_narrowed_module_value_read_inside_a_function() {
    let out = run(r#"
import { print } from "std/io"
type Floats = Float64[]
val weights: AnyVal = [1.5, 2.5]
val second = (xs: Float64[]): Float64 => xs[1]
val work = (): Float64 =>
  match weights
    is Floats => second(weights)
    else => -1.0
val name: AnyVal = "lin"
val greet = (s: String): String => "hi ${s}"
val hello = (): String => if name is String then greet(name) else "?"
print("${work()} ${hello()}")
"#);
    assert_eq!(out, vec!["2.5 hi lin"]);
}

#[test]
fn test_is_on_a_list_type_checks_the_elements() {
    let out = run(r#"
import { print } from "std/io"
type Int32s = Int32[]
type Int64s = Int64[]
type Bytes = UInt8[]
type Floats = Float64[]
type Strings = String[]
type Rows = Float64[][]
type Point = { "x": Int32 }
type Points = Point[]
type Pair = [Int32, String]
val kind = (x: AnyVal): String =>
  match x
    is Int32s => "i32"
    is Floats => "f64"
    is Strings => "str"
    is Rows => "rows"
    is Points => "points"
    is Pair => "pair"
    else => "other"
val w: Int32[] = [1, 2]
val widened: AnyVal = w
val tagged: AnyVal = [1, 2]
val large: AnyVal = [300]
print(kind([1, 2]))
print(kind([1.5]))
print(kind(["a"]))
print(kind([[1.5]]))
print(kind([{ "x": 1 }]))
print(kind([1, "a"]))
val halves: AnyVal[] = [1, 2.5]
print(kind(halves))
print(kind([["a"]]))
print(kind([]))
print("${widened is Int32s} ${widened is Int64s} ${widened is Floats} ${widened is Strings}")
print("${tagged is Int32s} ${tagged is Int64s} ${tagged is Floats} ${large is Bytes}")
val mixed = (v: [Int64, String] | Int64[]): String => if v is Int64s then "list" else "tuple"
val longs: Int64[] = [1, 2, 3]
print("${mixed([1, "a"])} ${mixed(longs)}")
val isA = <T>(x: AnyVal, sample: T): Boolean => x is T
print("${isA(["a"], w)} ${isA([3], w)}")
"#);
    assert_eq!(
        out,
        vec![
            "i32", "f64", "str", "rows", "points", "pair", "other", "other", "i32",
            "true false false false", "true false false false",
            "tuple list", "false true",
        ]
    );
}

const NARROWED_LIST_CASES: &[(&str, &str, &[&str])] = &[
    (
        "shapes",
        r#"
import { print } from "std/io"
type F = Float64[]
type Rows = Float64[][]
type Deep = Int32[][][]
type M = { String: Float64[] }
type U = Float64[] | Null
type L = { "v": Float64[] }[]
type T = [Float64[], String]
val at = (xs: Float64[]): Float64 => xs[1]
val m: AnyVal = { "a": [1.5, 2.5] }
if m is M then
  val row = m["a"]
  if row != null then print("map ${at(row)}")
val d: AnyVal = [[[1, 2]]]
if d is Deep then print("deep ${d[0][0][1] + 1}")
val u: AnyVal = [1.5, 3.5]
if u is U then print("union ${u}")
val l: AnyVal = [{ "v": [1.5, 4.5] }]
match l
  is L => print("records ${at(l[0]["v"])}")
  else => print("no")
val t: AnyVal = [[1.5, 5.5], "x"]
match t
  is T => print("tuple ${at(t[0])}")
  else => print("no")
val o: AnyVal = { "v": [1.5, 6.5] }
match o
  is { "v": F } when at(o["v"]) > 100.0 => print("big")
  is { "v": F } => print("object ${at(o["v"])}")
  else => print("no")
val isA = <T>(x: AnyVal, sample: T[][]): Float64 => if x is Rows then at(x[0]) else 0.0
val sample: Float64[][] = [[0.0]]
print("generic ${isA([[1.5, 7.5]], sample)}")
val get = (x: AnyVal): Rows => if x is Rows then x else []
print("return ${get([[1.5, 8.5]])[0][1]}")
"#,
        &[
            "map 2.5", "deep 3", "union [1.5, 3.5]", "records 4.5", "tuple 5.5", "object 6.5", "generic 7.5",
            "return 8.5",
        ],
    ),
    (
        "rows",
        r#"
import { print } from "std/io"
type Rows = Float64[][]
val second = (xs: Float64[]): Float64 => xs[1]
val rows: AnyVal = [[1.5, 2.5]]
match rows
  is Rows =>
    val row = rows[0]
    print("${row[1]} ${second(rows[0])}")
  else => print("no")
"#,
        &["2.5 2.5"],
    ),
    (
        "writes_are_shared",
        r#"
import { print } from "std/io"
import { push } from "std/array"
type Floats = Float64[]
type Rows = Float64[][]
type Holder = { "v": Float64[] }
val put = (xs: Float64[]): Null =>
  xs[0] = 9.0
  xs.push(7.0)
  null
val flat: AnyVal = [1.5]
if flat is Floats then put(flat)
val rows: AnyVal = [[1.5]]
if rows is Rows then put(rows[0])
val held: AnyVal = { "v": [1.5] }
if held is Holder then put(held["v"])
print("${flat} ${rows} ${held}")
"#,
        &[r#"[9.0, 7.0] [[9.0, 7.0]] {"v": [9.0, 7.0]}"#],
    ),
    (
        "while_iterating",
        r#"
import { print } from "std/io"
import { for } from "std/iter"
type Floats = Float64[]
val built: AnyVal[] = [1.5, 2.5, 3.5]
val list: AnyVal = built
var total = 0.0
list.for(x =>
  if list is Floats then total = total + list[2]
  total = total + x
)
print("${total}")
"#,
        &["18.0"],
    ),
    (
        "one_width",
        r#"
import { print } from "std/io"
type Ints = Int32[]
type Longs = Int64[]
type Strings = String[]
type Clash = [Int32[], Int64[]]
type Both = [Int32[], Int32[]]
val inner: AnyVal = [1, 2]
val twice: AnyVal = [inner, inner]
print("${twice is Clash} ${twice is Both} ${inner is Longs} ${inner is Ints}")
val empty: AnyVal = []
print("${empty is Ints} ${empty is Strings} ${empty is Longs} ${empty is Ints}")
val other: AnyVal = []
print("${other is Strings} ${other is Ints} ${other is Strings}")
val widths = (v: [Int32, Int64] | Int64[]): Int64 => if v is Longs then v[0] + v[1] else -1
val pair: [Int32, Int64] = [7, 5]
print("${widths(pair)} ${pair[0]} ${pair[1]}")
"#,
        &["false true false true", "true false false true", "true false true", "12 7 5"],
    ),
    (
        "failed_compound_pattern_changes_nothing",
        r#"
import { print } from "std/io"
type Ints = Int32[]
type Longs = Int64[]
val inner: AnyVal = [1, 2]
val built: AnyVal[] = [inner, "no"]
val outer: AnyVal = built
val verdict = match outer
  is [Ints, Ints] => "both"
  else => "not"
print("${verdict} ${inner is Longs}")
"#,
        &["not true"],
    ),
    (
        "threads_that_do_not_read_the_value",
        r#"
import { print } from "std/io"
import { async, await } from "std/async"
type Rows = Float64[][]
val bump = (xs: Float64[][]): Null =>
  xs[0][0] = 9.0
  null
val mine: AnyVal = [[1.5, 2.5]]
val task = (): Float64 =>
  val own: AnyVal = [[3.5]]
  return if own is Rows then own[0][0] else 0.0
print("${await(async(task))}")
if mine is Rows then bump(mine)
print("${mine}")
"#,
        &["3.5", "[[9.0, 2.5]]"],
    ),
];

#[test]
fn test_narrowing_packs_number_lists_in_place() {
    run_cases(NARROWED_LIST_CASES);
}

#[test]
fn test_narrowing_parsed_lists_across_shapes() {
    let src = r#"import { print } from "std/io"
import { readJson, writeFile } from "std/fs"
import { push, sortBy, length } from "std/array"
import { reduce, map, for } from "std/iter"
writeFile("DIR/thread_probe_r.json", "[1.5, 2.5]")
writeFile("DIR/thread_probe_g.json", "[[1, 2], [3, 4]]")
writeFile("DIR/thread_probe_o.json", "{\"v\": [1.5, 2.5], \"n\": {\"a\": [1, 2]}}")
writeFile("DIR/thread_probe_mix.json", "[1, 2.5]")
type F = Float64[]
type I = Int32[]
type L = Int64[]
type S = String[]
type G = Int32[][]
type GL = Int64[][]
type R = { "v": Float64[], "n": { String: Int32[] } }
val r = readJson("DIR/thread_probe_r.json")
match r
  is F =>
    print("row ${r[1]} ${r.reduce(0.0, (a, x) => a + x)}")
    r[0] = 9.0
    push(r, 7.0)
  else => print("no")
print("after ${r}")
val g = readJson("DIR/thread_probe_g.json")
match g
  is G =>
    print("grid ${g[0][1]} ${g[1].map(x => x * 2)}")
    g[0][0] = 50
    push(g[1], 60)
  else => print("no")
print("after ${g} L=${g is GL} G=${g is G}")
val o = readJson("DIR/thread_probe_o.json")
match o
  is R => print("rec ${o["v"][1]}")
  else => print("no")
val m = readJson("DIR/thread_probe_mix.json")
print("mix F=${m is F} I=${m is I} ${m}")
val t = (d: AnyVal): String => "I=${d is I} L=${d is L} F=${d is F} S=${d is S}"
val li: Int32[] = [1, 2]
print("${t(["a", "b"])} | ${t([1, 2.5])} | ${t(li)} | ${t([])}")
val both = readJson("DIR/thread_probe_g.json")
val asI = (d: AnyVal): Int32 => match d
  is G => d[0][1]
  else => -1
val asL = (d: AnyVal): Int64 => match d
  is GL => d[0][1]
  else => -1i64
print("two types ${asI(both)} ${asL(both)} ${asI(both)}")
val e: AnyVal = []
match e
  is I => push(e, 5)
  else => print("no")
print("empty ${e} ${t(e)}")
val part: AnyVal = [[1, 2], ["x"]]
print("fail ${part is G} ${part}")
val u = (b: [Int32, Int64] | Int64[]): String => match b
  is L => "list ${b[0]}"
  else => "tuple"
print("${u([1, 5])}")
"#
    .replace("DIR/thread_probe", &scratch("thread_probe").display().to_string());
    assert_eq!(run(&src), [
        "row 2.5 4.0",
        "after [9.0, 2.5, 7.0]",
        "grid 2 [6, 8]",
        "after [[50, 2], [3, 4, 60]] L=false G=true",
        "rec 2.5",
        "mix F=false I=false [1, 2.5]",
        "I=false L=false F=false S=true | I=false L=false F=true S=false | I=true L=false F=false S=false | I=true L=false F=false S=false",
        "two types 2 -1 2",
        "empty [5] I=true L=false F=false S=false",
        "fail false [[1, 2], [\"x\"]]",
        "list 1",
    ]);
}

const THREAD_SHARED_PRELUDE: &str = r#"import { print } from "std/io"
import { readJson, writeFile } from "std/fs"
import { push } from "std/array"
import { reduce, map, for, range } from "std/iter"
import { async, await, frozen } from "std/async"
type F = Float64[]
type G = Float64[][]
type I = Int32[]
type L = Int64[]
type Narrow = Int32[][]
type Held = { "v": Int32[] }
val sum = (r: AnyVal | Error): Float64 => match r
  is F => r.reduce(0.0, (a, x) => a + x)
  else => -1.0
"#;

#[test]
fn test_narrowing_a_list_shared_between_threads() {
    let json = scratch("thread_shared_lists.json");
    let read = format!("writeFile(\"{0}\", \"[1.5, 2.5]\")\nval row = readJson(\"{0}\")\n", json.display());
    let cases: &[(&str, String, &[&str])] = &[
        (
            "read through a val inside the thread",
            r#"val row: AnyVal = [1.5, 2.5]
val total = (): Float64 =>
  val r = row
  return sum(r)
print("${await(async(() => total()))}")
"#
            .into(),
            &["4.0"],
        ),
        (
            "passed to the thread's function",
            "val row: AnyVal = [1.5, 2.5]\nprint(\"${await(async(() => sum(row)))}\")\n".into(),
            &["4.0"],
        ),
        ("parsed", format!("{read}print(\"${{await(async(() => sum(row)))}}\")\n"), &["4.0"]),
        (
            "nested rows",
            r#"val g: AnyVal = [[1.5, 2.5], [3.0, 4.0]]
val total = (r: AnyVal): Float64 => match r
  is G => r.reduce(0.0, (a, xs) => a + xs.reduce(0.0, (b, x) => b + x)) + r[1][0]
  else => -1.0
print("${await(async(() => total(g)))}")
"#
            .into(),
            &["14.0"],
        ),
        (
            "captured by the thread",
            r#"val run = (): Float64 =>
  val row: AnyVal = [1.5, 2.5]
  val r = await(async(() => sum(row)))
  return if r is Error then -2.0 else r
print("${run()}")
"#
            .into(),
            &["4.0"],
        ),
        (
            "frozen",
            "val row: AnyVal = frozen([1.5, 2.5])\nprint(\"${await(async(() => sum(row)))} ${sum(row)}\")\n".into(),
            &["4.0 4.0"],
        ),
        (
            "indexed and passed to a typed parameter",
            r#"val weights: AnyVal = [1.5, 2.5]
val first = (xs: Float64[]): Float64 => xs[1]
val work = (): Float64 => match weights
  is F => first(weights) + weights[0]
  else => -1.0
print("${await(async(work))}")
"#
            .into(),
            &["4.0"],
        ),
        (
            "frozen after parsing",
            format!(
                r#"{read}val held: AnyVal = frozen({{ "v": row }})
type H = {{ "v": Float64[] }}
val second = (): Float64 => if held is H then held["v"][1] else -1.0
print("${{await(async(second))}} ${{second()}}")
"#
            ),
            &["2.5 2.5"],
        ),
        (
            "frozen in a function and captured",
            {
                let nested = json.with_file_name("thread_shared_rows.json");
                format!(
                    r#"writeFile("{0}", "[[0.5, 1.5]]")
val second = (xs: Float64[]): Float64 => xs[1]
val pick = (rows: Float64[][]): Float64 => second(rows[0])
val run = (): Null =>
  val held: AnyVal = frozen(readJson("{0}"))
  val look = (): Float64 => if held is G then pick(held) else -1.0
  print("${{await(async(look))}} ${{look()}}")
run()
"#,
                    nested.display()
                )
            },
            &["1.5 1.5"],
        ),
        (
            "nested rows read by many threads",
            r#"val cfg: AnyVal = [[1.5, 2.5], [3.0, 4.0]]
val look = (i: Int32): Float64 => match cfg
  is G => cfg[i % 2][1]
  else => -1.0
val jobs = range(0, 8).map(j => async(() => range(0, 2000).reduce(0.0, (a, i) => a + look(i))))
jobs.for(p => print("${await(p)}"))
print("${cfg}")
"#
            .into(),
            &["6500.0", "6500.0", "6500.0", "6500.0", "6500.0", "6500.0", "6500.0", "6500.0", "[[1.5, 2.5], [3.0, 4.0]]"],
        ),
        (
            "nested whole numbers indexed",
            r#"val g: AnyVal = [[1, 2], [3, 4]]
val rowf = (xs: Int32[]): Int32 => xs[1]
val look = (d: AnyVal): String => match d
  is Narrow => "${d[1][1]} ${d[0]} ${rowf(d[1])} ${d.reduce(0, (a, row) => a + row.reduce(0, (b, x) => b + x))}"
  else => "no"
print(await(async(() => look(g))))
print(look(g))
"#
            .into(),
            &["4 [1, 2] 4 10", "4 [1, 2] 4 10"],
        ),
        (
            "frozen whole numbers in a record",
            r#"val run = (): Null =>
  val held: AnyVal = frozen({ "v": [1, 2] })
  val second = (): Int32 => if held is Held then held["v"][1] else -1
  print("${await(async(second))} ${second()}")
run()
"#
            .into(),
            &["2 2"],
        ),
        (
            // Whole numbers are not packed ahead of the threads: two widths can both test true.
            "whole numbers",
            r#"val ints: AnyVal = [1, 2]
val both = (): String =>
  val a = if ints is I then ints.reduce(0, (t, x) => t + x) else -1
  val b = if ints is L then ints.reduce(0, (t, x) => t + 1) else -1
  return "${a} ${b}"
print(await(async(both)))
"#
            .into(),
            &["3 2"],
        ),
    ];
    for (name, case, expected) in cases {
        assert_eq!(run(&format!("{THREAD_SHARED_PRELUDE}{case}")), *expected, "{name}");
    }
}

#[test]
fn test_narrowing_a_thread_shared_list_again_does_not_allocate() {
    const SRC: &str = r#"
import { range, reduce } from "std/iter"
import { async, await } from "std/async"
type G = Float64[][]
val cfg: AnyVal = [[1.5, 2.5], [3.0, 4.0]]
val look = (i: Int32): Float64 => match cfg
  is G => cfg[i % 2][1]
  else => -1.0
await(async(() => range(0, 3000).reduce(0.0, (a, i) => a + look(i))))
"#;
    let few = leak_counts_with_leak_runtime_env(SRC, "shared_narrow_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&SRC.replace("range(0, 3000)", "range(0, 6000)"), "shared_narrow_b", &[]);
    if let (Some((few_live, _)), Some((many_live, _))) = (few, many) {
        assert_eq!(few_live, many_live, "live allocations grow with the number of narrowings");
    }
}

#[test]
fn test_narrowing_the_same_list_again_does_not_allocate() {
    const SRC: &str = r#"
import { for, range } from "std/iter"
type Rows = Float64[][]
type Holder = { "v": Float64[] }
type Pair = [Holder, Rows]
val rows: AnyVal = [[1.5]]
range(0, 600).for(i =>
  val held: AnyVal = [{ "v": [1.5] }, [[2.5]]]
  if held is Pair then null
  if rows is Rows then null
)
"#;
    let few = leak_counts_with_leak_runtime_env(SRC, "narrow_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&SRC.replace("range(0, 600)", "range(0, 1200)"), "narrow_b", &[]);
    if let (Some((few_live, _)), Some((many_live, _))) = (few, many) {
        assert_eq!(few_live, many_live, "live allocations grow with the number of narrowings");
    }
}

#[test]
fn test_combinators_read_a_tagged_list_under_a_flat_static_type() {
    let json_path = scratch("tagged_list_combinators.json");
    let src = r#"import { print } from "std/io"
import { writeFile, readJson } from "std/fs"
import { toString, join } from "std/string"
import { map, filter, some, every, find, for, while, reduce } from "std/iter"
import { push, indexOf, sum, set } from "std/array"
type Row = Float64[]
type Rec = { "v": Float64[] }
val halve = (x: Float64): Float64 => x / 2.0
val run = (xs: Float64[]): Null =>
  var t = 0.0
  xs.for(x => t = t + x)
  print(t)
  print(xs.map(x => x))
  print(xs.map(x => x * 2.0))
  print(xs.map((x, i) => "${x}@${i}").join(","))
  print(xs.map(halve))
  print(xs.filter(x => x > 1.0))
  print(xs.filter(x => x > 1.0).map(x => x + 1.0))
  print(xs.reduce(0.0, (a, x) => a + x))
  print(xs.some(x => x == 3.0))
  print(xs.every(x => x > 0.0))
  print(xs.find(x => x < 1.5))
  print(xs.indexOf(3.0))
  print(sum(xs))
  var n = 0
  xs.while(x =>
    n = n + 1
    return x < 2.0
  )
  print(n)
  return null
// A list pushed through an `AnyVal` view keeps its tagged storage under the list's element type.
val keptRow = (rows: AnyVal): Float64[] =>
  val kept: Float64[][] = []
  val view: AnyVal = kept
  push(view, rows[0])
  return kept[0]
val keptRows = (rows: AnyVal): Float64[][] =>
  val kept: Float64[][][] = []
  val view: AnyVal = kept
  push(view, rows)
  return kept[0]
val eachRow = (rows: Float64[][]): Null => rows.for(r => run(r))
writeFile("JSONPATH", "{\"row\": [[1, 2.5, 3]], \"packed\": [1.0, 2.5, 3.0], \"rows\": [[4, 0.5]], \"rec\": {\"v\": [3.5, 1.5]}}")
val doc: AnyVal = readJson("JSONPATH")
val raw: AnyVal = doc["row"]
run(keptRow(raw))
val rows: AnyVal = doc["rows"]
eachRow(keptRows(rows))
val rec: AnyVal = doc["rec"]
match rec
  is Rec => run(rec["v"])
  else => print("no rec")
val built: Float64[] = []
push(built, 1.0)
push(built, 3.0)
run(built)
// A callback too large to copy: the list is read unboxed, testing its storage on each element.
val large = (xs: Row): Null =>
  var t = 0.0
  var text = ""
  xs.for((x, i) =>
    val a = x * 2.0 + 1.0
    val b = if a > 4.0 then a - 4.0 else a + 4.0
    val c = b * b + a * x - (x + 1.0) * (x - 1.0)
    val d = if c > 10.0 then c / 2.0 else c * 2.0
    t = t + a + b + c + d
    text = "${text}${x}@${i};"
  )
  print(t)
  print(text)
  print(xs.map(x =>
    val a = x * 2.0 + 1.0
    val b = if a > 4.0 then a - 4.0 else a + 4.0
    val c = b * b + a * x - (x + 1.0) * (x - 1.0)
    return if c > 10.0 then c / 2.0 else c * 2.0 + a + b
  ))
  print(xs.filter(x =>
    val a = x * 2.0 + 1.0
    val b = if a > 4.0 then a - 4.0 else a + 4.0
    val c = b * b + a * x - (x + 1.0) * (x - 1.0)
    return c > 10.0 && a + b + c > 0.0 && x * x > 1.0
  ))
  print(xs.reduce(0.0, (acc, x) =>
    val a = x * 2.0 + 1.0
    val b = if a > 4.0 then a - 4.0 else a + 4.0
    val c = b * b + a * x - (x + 1.0) * (x - 1.0)
    return acc + if c > 10.0 then c / 2.0 else c * 2.0 + a + b
  ))
  print(xs.reduce("", (acc, x) =>
    val a = x * 2.0 + 1.0
    val b = if a > 4.0 then a - 4.0 else a + 4.0
    val c = b * b + a * x - (x + 1.0) * (x - 1.0)
    return "${acc}${x}:${if c > 10.0 then c / 2.0 else c * 2.0 + a + b};"
  ))
  return null
large(keptRow(raw))
large(built)
large([1.5, 2.0])
val mutate = (xs: Row): Null =>
  var c = 0
  xs.for(x =>
    if c < 3 then
      push(xs, x + 10.0)
      set(xs, c, x + 20.0)
    c = c + 1
    print(x)
  )
  print(xs)
  return null
val packed: AnyVal = doc["packed"]
match packed
  is Row => mutate(packed)
  else => print("no row")
mutate(built)
"#
    .replace("JSONPATH", &json_path.display().to_string());
    assert_eq!(run_rc_strict(&src), vec![
        "6.5", "[1.0, 2.5, 3.0]", "[2.0, 5.0, 6.0]", "1.0@0,2.5@1,3.0@2", "[0.5, 1.25, 1.5]",
        "[2.5, 3.0]", "[3.5, 4.0]", "6.5", "true", "true", "1.0", "2", "6.5", "2", "4.5",
        "[4.0, 0.5]", "[8.0, 1.0]", "4.0@0,0.5@1", "[2.0, 0.25]", "[4.0]", "[5.0]", "4.5", "false",
        "true", "0.5", "-1", "4.5", "1", "5.0", "[3.5, 1.5]", "[7.0, 3.0]", "3.5@0,1.5@1",
        "[1.75, 0.75]", "[3.5, 1.5]", "[4.5, 2.5]", "5.0", "false", "true", "null", "-1", "5.0",
        "1", "4.0", "[1.0, 3.0]", "[2.0, 6.0]", "1.0@0,3.0@1", "[0.5, 1.5]", "[3.0]", "[4.0]",
        "4.0", "true", "true", "1.0", "1", "4.0", "2", "159.625", "1.0@0;2.5@1;3.0@2;",
        "[26.0, 6.875, 11.0]", "[2.5, 3.0]", "43.875", "1.0:26.0;2.5:6.875;3.0:11.0;", "131.0",
        "1.0@0;3.0@1;", "[26.0, 11.0]", "[3.0]", "37.0", "1.0:26.0;3.0:11.0;", "145.125",
        "1.5@0;2.0@1;", "[34.375, 22.0]", "[1.5]", "56.375", "1.5:34.375;2.0:22.0;", "1.0", "2.5",
        "3.0", "[21.0, 22.5, 23.0, 11.0, 12.5, 13.0]", "1.0", "3.0", "[21.0, 23.0, 11.0, 13.0]",
    ]);
}

#[test]
fn test_combinators_over_a_number_list_parameter_read_it_without_boxing() {
    let src = r#"import { print } from "std/io"
import { for, map, filter, reduce } from "std/iter"
val visit = (xs: Int32[]): Int32 =>
  var total = 0
  xs.for(x => total = total + x)
  return total
val double = (xs: Float64[]): Float64[] => xs.map(x => x * 2.0)
val odd = (xs: Int64[]): Int64[] => xs.filter(x => x % 2i64 == 1i64)
val add = (xs: UInt8[]): Int32 => xs.reduce(0, (a, x) => a + x)
// A `val` inside a branch of a callback that is emitted twice.
val last = (xs: Int32[]): Int32 =>
  var best = 0
  xs.for(x =>
    if x > best then
      val k = x * 2
      best = k
  )
  return best
print(last([1, 5]))
print(visit([1, 2, 3]))
print(double([1.5]))
print(odd([1i64, 2i64, 3i64]))
print(add([200u8, 100u8]))
"#;
    let ir = build_ir(src);
    for name in ["visit", "double", "odd", "add"] {
        let body = ir_function(&ir, name);
        assert!(body.contains("is_packed") && body.contains("flat_get"), "{name} has no direct read:\n{body}");
    }
    assert_eq!(run(src), ["10", "6", "[3.0]", "[1, 3]", "300"]);
}

#[test]
fn test_list_literal_argument_is_built_at_the_element_width_of_a_union_parameter() {
    let src = r#"import { print } from "std/io"
import { length } from "std/array"

val opt = (v: {E}[] | Null): Null =>
  if v != null then print("${v} ${v[1]}")
val either = (v: Boolean | {E}[]): Null =>
  match v
    is Boolean => print("b")
    else => print("${v} ${v[1]}")
val nested = (v: {E}[][] | Null): Null =>
  if v != null then print("${v} ${v[1][1]}")
val later = (n: Int32, v: {E}[] | Null = [7, 8]): Null =>
  if v != null then print("${n} ${v} ${v[1]}")
val call = (cb: ({E}[] | Null) => Null): Null => cb([1, 2, 3])
val both = <X>(v: {E}[] | Null, x: X): Null =>
  if v != null then print("${v} ${v[1]} ${x}")

val run = (): Null =>
  opt([1, 2, 3])
  [1, 2, 3].opt()
  opt(if length([1]) > 0 then [1, 2, 3] else [4])
  either([1, 2, 3])
  nested([[1, 2, 3], [4, 5, 6]])
  later(1)
  later(2, [1, 2, 3])
  call(v =>
    if v != null then print("${v} ${v[1]}"))
  both([1, 2, 3], "x")
  val f = opt
  f([1, 2, 3])
run()
"#;
    for (elem, one, two, three, four, five, six, seven, eight) in [
        ("Int64", "1", "2", "3", "4", "5", "6", "7", "8"),
        ("Float64", "1.0", "2.0", "3.0", "4.0", "5.0", "6.0", "7.0", "8.0"),
        ("UInt8", "1", "2", "3", "4", "5", "6", "7", "8"),
    ] {
        let list = format!("[{one}, {two}, {three}]");
        let line = format!("{list} {two}");
        let mut want = vec![line.clone(); 4];
        want.push(format!("[{list}, [{four}, {five}, {six}]] {five}"));
        want.push(format!("1 [{seven}, {eight}] {eight}"));
        want.push(format!("2 {line}"));
        want.push(line.clone());
        want.push(format!("{line} x"));
        want.push(line);
        assert_eq!(run(&src.replace("{E}", elem)), want, "element type {elem}");
    }
}

#[test]
fn test_list_literal_argument_keeps_its_own_type_when_a_union_parameter_accepts_it() {
    let src = r#"import { print } from "std/io"
val f = (v: Float64[] | Int32[]): Null => print("${v}")
val g = (v: Int64[] | String): Null => print("${v}")
f([1, 2])
f([1.5])
g("s")
g([])
"#;
    assert_eq!(run(src), vec!["[1, 2]", "[1.5]", "s", "[]"]);
}

// Each level of nesting is checked once: twice per level would take minutes at this depth.
#[test]
fn test_nested_list_literal_arguments_are_checked_once_per_level() {
    let mut literal = "[1, 2]".to_string();
    for _ in 0..22 {
        literal = format!("[w({literal}), 2]");
    }
    let src = format!(
        "import {{ print }} from \"std/io\"\nval w = (v: Int64[] | Null): Int32 => if v != null then 1 else 0\nprint(\"${{w({literal})}}\")\n"
    );
    let started = std::time::Instant::now();
    assert_eq!(run(&src), vec!["1"]);
    assert!(started.elapsed().as_secs() < 30, "nested literal arguments took {:?}", started.elapsed());
}

// A reducer passed through a generic wrapper is called directly, and its result must reach the next step.
#[test]
fn test_reduce_in_a_generic_wrapper_accumulates_every_step() {
    let src = r#"import { print } from "std/io"
import { reduce } from "std/iter"
type R = { "n": Int32, "s": String }
val fold = <T>(ys: Int32[], init: T, f: (T, Int32) => T): T => ys.reduce(init, f)
print(fold([1, 2, 3], 100, (a: Int32, x: Int32): Int32 => a + x))
print(fold([1, 2, 3], "", (a: String, x: Int32): String => "${a}${x}"))
print(fold([1, 2, 3], { "n": 0, "s": "" }, (a: R, x: Int32): R => { "n": a["n"] + x, "s": "${a["s"]}${x}" }))
print(fold([1, 2, 3], ["z"], (a: String[], x: Int32): String[] => ["${x}${a[0]}"]))
"#;
    let want = vec!["106", "123", r#"{"n": 6, "s": "123"}"#, r#"["321z"]"#];
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
    assert_eq!(run(src), want);
}

#[test]
fn test_reduce_in_a_generic_wrapper_with_a_scalar_accumulator_does_not_return_the_initial_value() {
    let src = r#"import { print } from "std/io"
import { reduce } from "std/iter"
val fold = <T>(ys: Int32[], init: T, f: (T, Int32) => T): T => ys.reduce(init, f)
print(fold([1, 2, 3], 100, (a: Int32, x: Int32): Int32 => a + x))
print(fold([1, 2, 3], 1.5, (a: Float64, x: Int32): Float64 => a + x))
"#;
    assert_eq!(run(src), vec!["106", "7.5"]);
}

/// Each case iterates a row that is still tagged under its `Int64[]` type, and the callback narrows
/// the list holding it, which packs the row under the loop.
const NARROWED_DURING_ITERATION: &str = r#"import { print } from "std/io"
import { push } from "std/array"
import { map, filter, reduce, for, while, some, every, find } from "std/iter"
import { sort } from "std/array"
type Rows = Int64[][]
type Narrow = Int32[][]
val one: AnyVal = 1
val zero: Int64 = 0
val fresh = (): AnyVal => [[3, one, 2]]
// A list pushed through an `AnyVal` view keeps its tagged storage under the list's element type.
val rowOf = (v: AnyVal): Int64[] =>
  val kept: Int64[][] = []
  val view: AnyVal = kept
  push(view, v[0])
  return kept[0]
val rowsOf = (v: AnyVal): Int64[][] =>
  val kept: Int64[][][] = []
  val view: AnyVal = kept
  push(view, v)
  return kept[0]
"#;

#[test]
fn test_callback_narrowing_the_list_being_iterated() {
    let body = |setup: &str, expr: &str| {
        format!("val run = (v: AnyVal): Null =>\n  val xs = rowOf(v)\n{setup}  print({expr})\n  print(v is Narrow)\n  print(xs)\nrun(fresh())\n")
    };
    let pad = " + one_ - one_".repeat(30).replace("one_", "zero");
    let large = |x: &str| format!("(if v is Rows then {x} else zero){pad}");
    let total = |body: &str| format!("  var t = zero\n  {body}\n");
    let cases = [
        ("map", body("", "xs.map(x => if v is Rows then x + 10 else zero)"), "[13, 11, 12]"),
        ("map with a large callback", body("", &format!("xs.map(x => {})", large("x"))), "[3, 1, 2]"),
        ("filter", body("", "xs.filter(x => v is Rows && x > 1)"), "[3, 2]"),
        ("filter with a large callback", body("", &format!("xs.filter(x => {} > 1)", large("x"))), "[3, 2]"),
        ("reduce", body("", "xs.reduce(zero, (t, x) => if v is Rows then t + x else zero)"), "6"),
        ("reduce with a large callback", body("", &format!("xs.reduce(zero, (t, x) => t + {})", large("x"))), "6"),
        ("for", body(&total("xs.for(x =>\n    if v is Rows then t = t + x\n  )"), "t"), "6"),
        ("for with a large callback", body(&total(&format!("xs.for(x =>\n    t = t + {}\n  )", large("x"))), "t"), "6"),
        ("while", body(&total("val step = (x: Int64): Boolean =>\n    if v is Rows then t = t + x\n    return true\n  xs.while(step)"), "t"), "6"),
        ("some", body("", "xs.some(x => v is Rows && x == 2)"), "true"),
        ("every", body("", "xs.every(x => v is Rows && x > 0)"), "true"),
        ("find", body("", "xs.find(x => v is Rows && x < 2)"), "1"),
        ("sort", body("", "xs.sort((a, b) => if v is Rows && a < b then -1 else 1)"), "[1, 2, 3]"),
        ("a fused chain", body("", "xs.map(x => if v is Rows then x + 1 else zero).filter(x => x > 2)"), "[4, 3]"),
        (
            "nested rows",
            body(&total("rowsOf(v).for(row =>\n    row.for(x =>\n      if v is Rows then t = t + x\n    )\n  )"), "t"),
            "6",
        ),
    ];
    for (name, case, expected) in &cases {
        let out = run(&format!("{NARROWED_DURING_ITERATION}{case}"));
        assert_eq!(out, [*expected, "false", "[3, 1, 2]"], "{name}");
    }
    for (case, versioned) in [(&cases[0], true), (&cases[1], false)] {
        let ir = build_ir(&format!("{NARROWED_DURING_ITERATION}{}", case.1));
        assert_eq!(ir_function(&ir, "run").contains("is_packed"), versioned, "{}", case.0);
    }
    let untouched = run(&format!("{NARROWED_DURING_ITERATION}print(fresh() is Narrow)\n"));
    assert_eq!(untouched, ["true"], "a row nothing has narrowed still passes at another width");
}

// Every combinator behind a generic wrapper, imported and local: a wrapped `reduce` once returned its
// initial value with no error.
#[test]
fn test_combinators_in_generic_wrappers_give_the_same_answers_local_or_imported() {
    let wraps = r#"import { map, filter, reduce, for, while, some, every, find, flatMap } from "std/iter"
export val fold = <T>(ys: Int32[], init: T, f: (T, Int32) => T): T => ys.reduce(init, f)
export val folds = <T, U>(ys: T[], init: U, f: (U, T) => U): U => ys.reduce(init, f)
export val mapped = <U>(ys: Int32[], f: (Int32) => U): U[] => ys.map(f)
export val kept = <T>(ys: T[], f: (T) => Boolean): T[] => ys.filter(f)
export val each = <T>(ys: T[], f: (T) => Null): Null => ys.for(f)
export val until = <T>(ys: T[], f: (T) => Boolean): Null => ys.while(f)
export val any = <T>(ys: T[], f: (T) => Boolean): Boolean => ys.some(f)
export val all = <T>(ys: T[], f: (T) => Boolean): Boolean => ys.every(f)
export val first = <T>(ys: T[], f: (T) => Boolean): T | Null => ys.find(f)
export val spread = <T, U>(ys: T[], f: (T) => U[]): U[] => ys.flatMap(f)
"#;
    let body = r#"val add = (a: Int32, x: Int32): Int32 => a + x
val xs = [1, 2, 3]
print(fold(xs, 100, (a: Int32, x: Int32): Int32 => a + x))
print(fold(xs, 100, add))
print(fold(xs, 1.5, (a: Float64, x: Int32): Float64 => a + x))
print(fold(xs, false, (a: Boolean, x: Int32): Boolean => a || x == 2))
print(folds([1.5, 2.5], 10.0, (a: Float64, x: Float64): Float64 => a + x))
print(folds(["a", "b"], 7, (a: Int32, x: String): Int32 => a + 1))
print(mapped(xs, (x: Int32): Int32 => x * 2))
print(mapped(xs, (x: Int32): String => "${x}"))
print(kept(xs, (x: Int32): Boolean => x > 1))
each(xs, (x: Int32): Null => print(x))
until(xs, (x: Int32): Boolean =>
  print(x)
  return x < 2)
print(any(xs, (x: Int32): Boolean => x == 3))
print(all(xs, (x: Int32): Boolean => x > 1))
print(first(xs, (x: Int32): Boolean => x > 1))
print(spread(xs, (x: Int32): Int32[] => [x, x]))
"#;
    let want = vec![r#"106"#, r#"106"#, r#"7.5"#, r#"true"#, r#"14.0"#, r#"9"#, r#"[2, 4, 6]"#, r#"["1", "2", "3"]"#, r#"[2, 3]"#, r#"1"#, r#"2"#, r#"3"#, r#"1"#, r#"2"#, r#"true"#, r#"false"#, r#"2"#, r#"[1, 1, 2, 2, 3, 3]"#];
    let imported = format!(
        "import {{ print }} from \"std/io\"\nimport {{ fold, folds, mapped, kept, each, until, any, all, first, spread }} from \"./{{LIB}}\"\n{body}"
    );
    assert_eq!(run_asan_case_lib(&imported, Some(wraps), false, false), Some(want.iter().map(|s| s.to_string()).collect()), "imported");
    if let Some(out) = run_asan_case_lib(&imported, Some(wraps), true, true) {
        assert_eq!(out, want, "imported, under ASan");
    }
    let local = format!("import {{ print }} from \"std/io\"\n{}{body}", wraps.replace("export ", ""));
    assert_eq!(run(&local), want, "local");
}

/// Sum types are held as bare nodes where other unions are boxes, so a generic wrapper around a combinator
/// must cross that boundary both ways.
const SUM_WRAPPERS: &str = r#"import { reduce, find } from "std/iter"
export type Sum = { "k": "a", "v": Int32 } | { "k": "b" }
export type Enum = { "k": "p" } | { "k": "q" }
export type Tree = { "k": "leaf" } | { "k": "node", "l": Tree, "v": Int32 }
export val fold = <T>(ys: Int32[], init: T, f: (T, Int32) => T): T => ys.reduce(init, f)
export val first = <T>(ys: T[], p: (T) => Boolean): T | Null => ys.find(p)
"#;

const SUM_WRAPPERS_BODY: &str = r#"val two = [1, 2]
val boom = (x: Int32): Int32 => if x == 9 then two[9] else x
val grow = (a: Sum, x: Int32): Sum => { "k": "a", "v": boom(x) }
val run = (ys: Int32[]): Null =>
  val s: Sum = { "k": "b" }
  val e: Enum = { "k": "p" }
  val t: Tree = { "k": "leaf" }
  val o: Sum | Null = null
  val seven: Sum = { "k": "a", "v": 7 }
  print("${fold(ys, s, grow)}")
  print("${fold(ys, s, (a: Sum, x: Int32): Sum => { "k": "a", "v": boom(x) })}")
  print("${fold(ys, seven, (a: Sum, x: Int32): Sum => a)}")
  print("${fold(ys, e, (a: Enum, x: Int32): Enum => { "k": "q" })}")
  print("${fold(ys, t, (a: Tree, x: Int32): Tree => { "k": "node", "l": a, "v": boom(x) })}")
  print("${fold(ys, o, (a: Sum | Null, x: Int32): Sum | Null => { "k": "a", "v": boom(x) })}")
  val xs: Sum[] = [{ "k": "b" }, { "k": "a", "v": ys.length() }]
  print("${first(xs, (x: Sum): Boolean => x["k"] == "a")}")
  val unused = first(xs, (x: Sum): Boolean => true)
  print("${first(xs, (x: Sum): Boolean => false)}")
run([])
run([1, 2])
val faulted = await(async(() => run([1, 9])))
print(if faulted is Error then "faulted" else "no fault")
"#;

#[test]
fn test_sum_type_results_of_combinators_in_generic_wrappers() {
    let header = "import { print } from \"std/io\"\nimport { length } from \"std/array\"\nimport { async, await } from \"std/async\"\n";
    let want: Vec<String> = [
        r#"{"k": "b"}"#,
        r#"{"k": "b"}"#,
        r#"{"k": "a", "v": 7}"#,
        r#"{"k": "p"}"#,
        r#"{"k": "leaf"}"#,
        "null",
        r#"{"k": "a", "v": 0}"#,
        "null",
        r#"{"k": "a", "v": 2}"#,
        r#"{"k": "a", "v": 2}"#,
        r#"{"k": "a", "v": 7}"#,
        r#"{"k": "q"}"#,
        r#"{"k": "node", "l": {"k": "node", "l": {"k": "leaf"}, "v": 1}, "v": 2}"#,
        r#"{"k": "a", "v": 2}"#,
        r#"{"k": "a", "v": 2}"#,
        "null",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let imported = format!(
        "{header}import {{ Sum, Enum, Tree, fold, first }} from \"./{{LIB}}\"\n{SUM_WRAPPERS_BODY}"
    );
    let out = run_asan_case_lib(&imported, Some(SUM_WRAPPERS), false, false).unwrap();
    assert_eq!(out[..want.len()], want[..], "imported");
    assert_eq!(out.last().unwrap(), "faulted", "imported");
    if let Some(checked) = run_asan_case_lib(&imported, Some(SUM_WRAPPERS), true, true) {
        assert_eq!(checked, out, "imported, under ASan");
    }
    let local = format!("{header}{}{SUM_WRAPPERS_BODY}", SUM_WRAPPERS.replace("export ", ""));
    assert_eq!(run_asan_case(&local, false, false), Some(out), "local");
}

#[test]
fn test_sort_comparator_sees_the_same_pairs_and_stays_stable() {
    let out = run(r#"
import { print } from "std/io"
import { map } from "std/iter"
import { sort, push } from "std/array"
import { join, at } from "std/string"

val calls: String[] = []
val words = ["d1", "b1", "c1", "a1", "b2", "a2", "e1"]
val sorted = words.sort((a, b) =>
  push(calls, "${a}:${b}")
  return if at(a, 0) < at(b, 0) then -1 else if at(a, 0) > at(b, 0) then 1 else 0
)
print(sorted.join(" "))
print(calls.join(" "))
print(words.join(" "))
"#);
    assert_eq!(
        out,
        vec![
            "a1 a2 b1 b2 c1 d1 e1",
            "d1:b1 c1:a1 b2:a2 b1:a1 b1:c1 d1:c1 a2:e1 b2:e1 a1:a2 b1:a2 b1:b2 c1:b2 c1:e1 d1:e1",
            "d1 b1 c1 a1 b2 a2 e1",
        ]
    );
}

#[test]
fn test_sorting_strings_does_not_allocate_per_comparison() {
    let program = |n: u32| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ range, map }} from "std/iter"
import {{ sort, length }} from "std/array"

val words = range(0, {n}).map(i => "w${{(i * 7919) % {n}}}")
val sorted = words.sort((a, b) => if a < b then -1 else if a > b then 1 else 0)
print(length(sorted))
"#
        )
    };
    let Some((_, small)) = leak_counts_with_leak_runtime_env(&program(1024), "sort_small", &[]) else { return };
    let (_, large) = leak_counts_with_leak_runtime_env(&program(2048), "sort_large", &[]).unwrap();
    assert!(large - small < 4096, "sorting 1024 more strings allocated {} more times", large - small);
}

// `concat` of two lists of one element type is a list of that type, built at the width expected (#1073).
#[test]
fn test_concat_of_one_element_type_is_a_list_of_it() {
    let src = r#"import { print } from "std/io"
import { concat, range } from "std/iter"
type R = { "n": Int32 }
val opt = (v: Int64[] | Null): Null => if v != null then print("${v} ${v[1]}")
val plain = (v: Int64[]): Null => print("${v} ${v[1]}")
val both = <T>(p: T[], q: T[]): T[] => concat(p, q)
val run = (): Null =>
  val xs: Int32[] = [1, 2]
  val ys: Int64[] = [3, 4]
  val ss: String[] = ["a"]
  opt([1, 2].concat([3]))
  opt(concat(ys, ys))
  opt([5].concat(ys))
  plain([1, 2].concat([3]))
  plain(concat(xs, xs))
  val wide: Int64[] = concat(xs, xs)
  val narrow: UInt8[] = concat([5], [6])
  print("${wide} ${narrow}")
  val nested: Int32[][] = concat([[1]], [[2, 3]])
  val twice = concat(nested, nested)
  print("${twice[3][1] + 1}")
  val rs: R[] = [{ "n": 1 }]
  val rr = concat(rs, rs)
  print("${rr} ${rr[1]["n"] + 1}")
  print("${both(ys, ys)[2]} ${both(ss, ss)}")
  var acc: Int32[] = []
  acc = concat(acc, xs)
  acc = acc.concat([7])
  print("${acc}")
  print("${concat(xs, ss)} ${concat(ys, xs)} ${concat(range(0, 2), xs)}")
run()
"#;
    let want: Vec<String> = [
        "[1, 2, 3] 2",
        "[3, 4, 3, 4] 4",
        "[5, 3, 4] 3",
        "[1, 2, 3] 2",
        "[1, 2, 1, 2] 2",
        "[1, 2, 1, 2] [5, 6]",
        "4",
        r#"[{"n": 1}, {"n": 1}] 2"#,
        r#"3 ["a", "a"]"#,
        "[1, 2, 7]",
        r#"[1, 2, "a"] [3, 4, 1, 2] [0, 1, 1, 2]"#,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
    assert_eq!(run_asan_case(src, false, false), Some(want));
}

#[test]
fn test_loop_over_an_empty_literal_element_type_builds() {
    let out = run(r#"import { print } from "std/io"
import { for, iterOf } from "std/iter"
import { push } from "std/array"
val out: Int32[] = []
val same = <T>(a: T[]): T[] => a
same([]).for(x => out.push(x))
iterOf([]).for(x => out.push(x))
print(out)
"#);
    assert_eq!(out, vec!["[]"]);
}

const SHORT_CIRCUIT_AND_SLICING: &str = r#"import { print } from "std/io"
import { some, every, find, filter, findMap, takeWhile, dropWhile, take, drop, flatMap, dedup, pairwise, sliding, intersperse, range, map, for } from "std/iter"
import { findLast, findIndex, push } from "std/array"
type R = { "n": Int32 }
val numbers = (xs: Int32[]): Null =>
  print(xs.some((x, i) =>
    print("some ${i}")
    return x == 2
  ))
  print(xs.every(x => x < 3))
  print(xs.find(x => x > 1))
  print(xs.findLast(x => x < 3))
  print(xs.findMap(x => if x > 1 then x * 10 else null))
  print(xs.takeWhile(x => x < 3))
  print(xs.dropWhile(x => x < 3))
  print(xs.take(2))
  print(xs.drop(2))
  print(xs.dedup())
  print(xs.pairwise())
  print(xs.sliding(3))
  print(xs.intersperse(0))
val records = (rs: R[]): Null =>
  val kept = rs.filter(r => r["n"] > 0).take(2).flatMap(r => [r, r])
  kept[0]["n"] = 100
  print(rs)
numbers([1, 2, 2, 3])
records([{ "n": 1 }, { "n": 2 }, { "n": 3 }])
"#;

#[test]
fn test_short_circuit_and_slicing_combinators() {
    assert_eq!(
        run(SHORT_CIRCUIT_AND_SLICING),
        [
            "some 0",
            "some 1",
            "true",
            "false",
            "2",
            "2",
            "20",
            "[1, 2, 2]",
            "[3]",
            "[1, 2]",
            "[2, 3]",
            "[1, 2, 3]",
            "[[1, 2], [2, 2], [2, 3]]",
            "[[1, 2, 2], [2, 2, 3]]",
            "[1, 0, 2, 0, 2, 0, 3]",
            r#"[{"n": 100}, {"n": 2}, {"n": 3}]"#,
        ]
    );
}

#[test]
fn test_some_every_and_find_call_their_predicate_directly() {
    let src = r#"import { print } from "std/io"
import { some, every, find } from "std/iter"
val probe = (xs: Int32[], t: Int32): Int32 =>
  val a = xs.some(x => x == t)
  val b = xs.every(x => x != t)
  val c = xs.find(x => x == t)
  return if a && !b && c != null then c else 0
print(probe([1, 2, 3], 2))
"#;
    let body = ir_function(&build_ir(src), "probe");
    assert!(!body.contains("@std_iter_"), "a combinator is still called:\n{body}");
    assert_eq!(run(src), ["2"]);
}

#[test]
fn test_flatmap_list_literal_appends_without_an_inner_list() {
    let src = r#"import { print } from "std/io"
import { flatMap } from "std/iter"
import { push, length } from "std/array"
val twice = (xs: Int32[]): Int32[] => xs.flatMap(x => [x, x + 1])
val grown = (xs: Int32[]): Int32[] =>
  xs.flatMap(x =>
    if length(xs) < 4 then push(xs, x + 10)
    return [x, length(xs)]
  )
print(twice([1, 5]))
print(grown([1, 2]))
"#;
    let body = ir_function(&build_ir(src), "twice");
    assert!(!body.contains("lin_flat_array_alloc_i32(i64 2)"), "an inner list is built:\n{body}");
    assert_eq!(run(src), ["[1, 2, 5, 6]", "[1, 3, 2, 4]"]);
}

#[test]
fn test_box_read_again_in_a_later_block_is_kept() {
    let src = r#"import { print } from "std/io"
import { for, range, map } from "std/iter"
import { push } from "std/array"
val double = (n: Int32): Int32 => n * 2
val keep = (xs: Int32[]): Null =>
  val result: AnyVal[] = []
  xs.for((item: AnyVal) =>
    val k = double(item)
    if k > 1 then push(result, item)
  )
  print(result)
val xs: Int32[] = range(0, 4).map(i => i)
keep(xs)
"#;
    assert_eq!(run(src), ["[1, 2, 3]"]);
}

#[test]
fn test_discarded_if_over_different_types_runs_its_branch() {
    let src = r#"import { print } from "std/io"
import { for } from "std/iter"
import { push } from "std/array"
val out: String[] = []
["a", "b", "c"].for(s =>
  if s == "b" then "skip" else push(out, "${s}!")
)
print(out)
"#;
    assert_eq!(run_rc_strict(src), [r#"["a!", "c!"]"#]);
}

/// A row pushed through an `AnyVal` view keeps its tagged storage under the list's element type.
#[test]
fn test_combinators_read_tagged_rows_under_record_and_number_types() {
    let json_path = scratch("tagged_rows_combinators.json");
    let src = r#"import { print } from "std/io"
import { writeFile, readJson } from "std/fs"
import { find, take, drop, filter, dedup, pairwise, sliding, intersperse, takeWhile } from "std/iter"
import { zip, push } from "std/array"
type R = { "a": Int32 }
val records = (xs: R[]): Null =>
  print(xs.take(2))
  print(xs.drop(1))
  print(xs.takeWhile(x => true))
  print(xs.filter(x => true))
  print(xs.dedup())
  print(xs.pairwise())
  print(xs.sliding(2))
  print(xs.intersperse({ "a": 9 }))
val numbers = (xs: Float64[]): Null =>
  print(xs.find(x => x < 1.5))
  print(xs.zip(xs))
writeFile("JSONPATH", "{\"r\": [[{\"a\": 1, \"b\": 5}, {\"a\": 1}, {\"a\": 2}]], \"n\": [[1, 2.5]]}")
val doc: AnyVal = readJson("JSONPATH")
val rows: AnyVal = doc["r"]
val nums: AnyVal = doc["n"]
val recordRow = (v: AnyVal): R[] =>
  val kept: R[][] = []
  val view: AnyVal = kept
  push(view, v[0])
  return kept[0]
val numberRow = (v: AnyVal): Float64[] =>
  val kept: Float64[][] = []
  val view: AnyVal = kept
  push(view, v[0])
  return kept[0]
records(recordRow(rows))
numbers(numberRow(nums))
"#
    .replace("JSONPATH", &json_path.display().to_string());
    let out = run(&src);
    assert_eq!(out[..9], [
        r#"[{"a": 1}, {"a": 1}]"#,
        r#"[{"a": 1}, {"a": 2}]"#,
        r#"[{"a": 1}, {"a": 1}, {"a": 2}]"#,
        r#"[{"a": 1}, {"a": 1}, {"a": 2}]"#,
        r#"[{"a": 1}, {"a": 2}]"#,
        r#"[[{"a": 1}, {"a": 1}], [{"a": 1}, {"a": 2}]]"#,
        r#"[[{"a": 1}, {"a": 1}], [{"a": 1}, {"a": 2}]]"#,
        r#"[{"a": 1}, {"a": 9}, {"a": 1}, {"a": 9}, {"a": 2}]"#,
        "1.0",
    ]);
}

/// Each result is indexed and walked again: printing alone reads a wrongly stored element correctly.
#[test]
fn test_reading_from_every_combinator_result() {
    let src = include_str!("../fixtures/combinator_reads.lin");
    let want: Vec<String> = include_str!("../fixtures/combinator_reads.out").lines().map(String::from).collect();
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

// A tuple literal built from a generic function's own type parameter is a tuple, not a `T[]`.
const GENERIC_TUPLE_LITERAL_SRC: &str = r#"import { print } from "std/io"
import { map } from "std/iter"
import { push, set } from "std/array"
type R = { "n": Int32, "s": String }
val viaPush = <T>(a: T, b: T): [T, T][] =>
  val l: [T, T][] = []
  l.push([a, b])
  return l
val viaIndex = <T>(a: T, b: T): [T, T][] =>
  val l: [T, T][] = [[a, a]]
  l[0] = [a, b]
  return l
val viaSet = <T>(a: T, b: T): [T, T][] =>
  val l: [T, T][] = [[a, a]]
  set(l, 0, [a, b])
  return l
val x: R = { "n": 1, "s": "x" }
val y: R = { "n": 2, "s": "y" }
print(viaPush(x, y)[0][1]["s"])
print(viaIndex(x, y)[0][1]["n"])
print(viaSet(x, y).map(p => p[0]["n"] + p[1]["n"]))
print(viaPush(1, 2)[0][1])
print(viaIndex(1.5, 2.5)[0][1])
print(viaSet("a", "b").map(p => p[1]))
"#;

#[test]
fn test_tuple_literal_of_an_enclosing_type_parameter_is_a_tuple() {
    let want: Vec<String> = ["y", "2", "[3]", "2", "2.5", r#"["b"]"#].iter().map(|s| s.to_string()).collect();
    assert_eq!(run(GENERIC_TUPLE_LITERAL_SRC), want);
    if let Some(out) = run_asan_case(GENERIC_TUPLE_LITERAL_SRC, true, true) {
        assert_eq!(out, want);
    }
}

// #1100: in a fused chain a callback after a filter received the source index, not the position of
// the item among those that reached it.
const FUSED_FILTER_INDEX_SRC: &str = r#"import { print } from "std/io"
import { range, iterOf, map, filter, reduce, for, flatMap } from "std/iter"
type R = { "n": Int32 }
val run = (xs: Int32[]): Null =>
  print(xs.filter(x => x > 3).map((x, i) => i))
  print(xs.filter(x => x > 3).map((x, i) => x * 10 + (() => i)()))
  print(xs.filter(x => x > 3).filter((x, i) => i % 2 == 0))
  print(xs.filter(x => x > 3).reduce(0, (a, x, i) => a * 10 + i))
  print(xs.filter(x => x > 3).map((x, i) => i).reduce(0, (a, x) => a * 10 + x))
  xs.filter(x => x > 3).for((x, i) => print("${x}@${i}"))
  print(xs.filter(x => x > 3).filter((x, i) => i > 0).filter((x, i) => i > 0).map((x, i) => "${x}:${i}"))
  print(xs.filter(x => x > 3).filter((x, i) => i > 0).map((x, i) => x * 10 + i))
  print(xs.map((x, i) => x + i).filter(x => x > 5).map((x, i) => i))
  print(xs.filter(x => x > 3).flatMap((x, i) => [i]).map((x, i) => x * 10 + i))
  print(xs.filter(x => x > 3).flatMap(x => if x == 9 then [] else [x, x]).filter((x, i) => i % 2 == 1))
  print(range(0, 8).filter(x => x % 2 == 1).map((x, i) => i))
  print(range(9, 0, -2).filter(x => x < 7).map((x, i) => x * 10 + i))
  print(iterOf(xs).filter(x => x > 3).map((x, i) => i))
  val rs: R[] = [{ "n": 5 }, { "n": 2 }, { "n": 9 }]
  print(rs.filter(r => r["n"] > 3).map((r, i) => r["n"] * 10 + i))
run([5, 2, 9, 4, 7, 1])
"#;

#[test]
fn test_index_after_a_fused_filter_is_the_position_at_that_stage() {
    let want: Vec<String> = [
        "[0, 1, 2, 3]",
        "[50, 91, 42, 73]",
        "[5, 4]",
        "123",
        "123",
        "5@0",
        "9@1",
        "4@2",
        "7@3",
        r#"["4:0", "7:1"]"#,
        "[90, 41, 72]",
        "[0, 1, 2, 3]",
        "[0, 11, 22, 33]",
        "[5, 4, 7]",
        "[0, 1, 2, 3]",
        "[50, 31, 12]",
        "[0, 1, 2, 3]",
        "[50, 91]",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(run_rc_strict(FUSED_FILTER_INDEX_SRC), want);
    if let Some(out) = run_asan_case(FUSED_FILTER_INDEX_SRC, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_anyval_store_of_a_list_is_read_at_the_typed_width() {
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "a list of another width pushed into and set in a record list field",
            r##"import { print } from "std/io"
import { push, set } from "std/array"
type R = { "n": Int64[], "d": Float64[] }
val typed: R[] = [{ "n": [7], "d": [7.0] }]
val view: AnyVal = typed
push(view, { "n": [3, 4], "d": [1, 2] })
print("${typed[1]["n"][0]} ${typed[1]["d"][1]}")
set(view, 0, { "n": [5], "d": [3] })
print("${typed[0]["n"][0]} ${typed[0]["d"][0]}")
view[0] = { "n": [6], "d": [4] }
print("${typed[0]["n"][0]} ${typed[0]["d"][0]}")
"##,
            &["3 2.0", "5 3.0", "6 4.0"],
        ),
        (
            "lists and maps of lists",
            r##"import { print } from "std/io"
import { push } from "std/array"
val m: Int64[][] = [[1]]
val v: AnyVal = m
push(v, [3, 4])
v[0] = [5, 6]
print("${m[1][0]} ${m[0][1]} ${m}")
val mm: { String: Int64[] } = { "a": [1] }
val vm: AnyVal = mm
vm["b"] = [8, 9]
val b = mm["b"] ?? []
print("${b[0]} ${b[1]}")
val deep: Int64[][][] = [[[1]]]
val dv: AnyVal = deep
push(dv[0], [9])
dv[0][0] = [7]
print("${deep[0][1][0]} ${deep[0][0][0]}")
"##,
            &["3 6 [[5, 6], [3, 4]]", "8 9", "9 7"],
        ),
        (
            "records and maps inside containers",
            r##"import { print } from "std/io"
import { push } from "std/array"
type R = { "n": Int64[] }
val m: { String: R } = { "a": { "n": [1] } }
val v: AnyVal = m
v["b"] = { "n": [3, 4] }
match m["b"]
  is Null => print("null")
  else => print("ok ${m}")
type Q = { "n": Int32, "s": String }
val rows: Q[][] = [[{ "n": 1, "s": "a" }]]
val rv: AnyVal = rows
push(rv, [{ "s": "b", "n": 2 }])
print("${rows[1][0]["n"]} ${rows[1][0]["s"]}")
val maps: { String: Int32 }[] = [{ "k": 1 }]
val mv: AnyVal = maps
push(mv, { "k": 5 })
print("${(maps[1]["k"] ?? 0) + 1}")
val si: { String: Int32 } = { "a": 1 }
val siv: AnyVal = si
val two: AnyVal = 2.0
siv["b"] = two
print("${(si["b"] ?? 0) + 1}")
"##,
            &["ok {\"a\": {\"n\": [1]}, \"b\": {\"n\": [3, 4]}}", "2 b", "6", "3"],
        ),
        (
            "nullable and union elements keep every member",
            r##"import { print } from "std/io"
import { push } from "std/array"
val ss: (String | Null)[] = ["a"]
val sv: AnyVal = ss
push(sv, null)
push(sv, "b")
print(ss)
val xs: (Int64 | String)[] = [1]
val xv: AnyVal = xs
push(xv, 2)
push(xv, "s")
print(xs)
val fs: (Float64 | Null)[] = [1.0]
val fv: AnyVal = fs
push(fv, 2)
print(fs)
type R = { "n": Int32 }
val rs: (R | Null)[] = [{ "n": 1 }]
val rv: AnyVal = rs
push(rv, { "n": 2.0 })
push(rv, null)
print(rs)
"##,
            &["[\"a\", null, \"b\"]", "[1, 2, \"s\"]", "[1.0, 2.0]", "[{\"n\": 1}, {\"n\": 2}, null]"],
        ),
        (
            "copies, generics, threads and narrowing keep the element type",
            r##"import { print } from "std/io"
import { push, slice } from "std/array"
import { concat } from "std/iter"
import { async, await } from "std/async"
type Strs = String[][]
val raw: AnyVal = [["a"]]
if raw is Strs then
  push(raw, ["b"])
  print(raw)
else print("no")
val ss: String[][] = [["x"], ["y"]]
val part: String[][] = slice(ss, 0, 1)
val joined: String[][] = concat(ss, ss)
val pv: AnyVal = part
push(pv[0], "q")
print("${part} ${joined}")
val box = <T>(x: T): AnyVal => x
val go = () =>
  val inner = box([["t"]])
  push(inner[0], "u")
  print(inner)
  return 0
val done = await(async(go))
val deep: { String: { String: Int32[] } } = { "a": { "b": [1] } }
val dv: AnyVal = deep
dv["a"]["c"] = [2, 3]
push(dv["a"]["b"], 4)
print(deep)
"##,
            &[
                "[[\"a\"], [\"b\"]]",
                "[[\"x\", \"q\"]] [[\"x\", \"q\"], [\"y\"], [\"x\", \"q\"], [\"y\"]]",
                "[[\"t\", \"u\"]]",
                "{\"a\": {\"b\": [1, 4], \"c\": [2, 3]}}",
            ],
        ),
    ];
    for (name, src, expected) in cases {
        assert_eq!(run(src), *expected, "{name}");
    }
}

#[test]
fn test_anyval_store_of_a_value_the_container_cannot_hold_faults() {
    for (typed, store) in [
        (r#"val t: { String: Int32 } = { "a": 1 }"#, r#"view["b"] = 2.5"#),
        (r#"val t: { String: Int32 } = { "a": 1 }"#, r#"view["a"] = "s""#),
        (r#"val t: { String: Int32 } = { "a": 1 }"#, r#"view["b"] = 5000000000"#),
        (r#"val t: String[][] = [["a"]]"#, r#"push(view[0], 1.5)"#),
        (r#"val t: String[][] = [["a"]]"#, r#"push(view, "s")"#),
        (r#"val t: String[][] = [["a"]]"#, r#"view[0] = [1]"#),
        (r#"val t: Int32[][] = [[1]]"#, r#"push(view, [1.5])"#),
        (r#"val t: (String | Null)[] = ["a"]"#, r#"push(view, 1)"#),
        (r#"type R = { "n": Int32 }
val t: { String: R } = { "a": { "n": 1 } }"#, r#"view["b"] = { "n": "s" }"#),
        (r#"type R = { "n": Int32 }
val t: R[][] = [[{ "n": 1 }]]"#, r#"push(view, [{ "m": 1 }])"#),
        (r#"type R = { "names": String[] }
val t: R = { "names": ["a"] }"#, r#"push(view["names"], 1)"#),
    ] {
        let src = format!(
            "import {{ print }} from \"std/io\"\nimport {{ push }} from \"std/array\"\n{typed}\nval view: AnyVal = t\n{store}\nprint(t)\n"
        );
        let err = run_expecting_fault(&src);
        assert!(
            err.contains("is not of the") && err.contains("type"),
            "{typed} / {store}: {err}"
        );
    }
}

#[test]
fn test_a_container_viewed_more_widely_than_declared_does_not_compile() {
    for wider in [
        r#"val a: Int32[] = [1]
val b: (Int32 | String)[] = a"#,
        r#"val a: { String: Int32 } = { "k": 1 }
val b: { String: Int32 | Null } = a"#,
        r#"val a: Int32[][] = [[1]]
val b: (Int32 | String)[][] = a"#,
    ] {
        let (ok, out) = check_source(wider);
        assert!(!ok, "{wider}: {out}");
    }
}

#[test]
fn test_caught_anyval_container_store_fault_does_not_leak() {
    let prog = |rounds: u32| {
        format!(
            r##"import {{ print }} from "std/io"
import {{ push, length }} from "std/array"
import {{ async, await }} from "std/async"
import {{ range, for }} from "std/iter"
type R = {{ "d": Float64[], "name": String }}
range(0, {rounds}).for(i =>
  val a = await(async(() =>
    val m: {{ String: Int32 }} = {{ "a": i }}
    val v: AnyVal = m
    v["k${{i}}"] = "s${{i}}"
    0
  ))
  val b = await(async(() =>
    val l: String[][] = [["n${{i}}"]]
    val v: AnyVal = l
    push(v, ["x${{i}}", i])
    length(l)
  ))
  val c = await(async(() =>
    val t: R[] = [{{ "d": [1.0], "name": "n${{i}}" }}]
    val v: AnyVal = t
    push(v, {{ "d": [i], "name": "m${{i}}" }})
    push(v, {{ "d": ["s${{i}}"], "name": "m${{i}}" }})
    length(t)
  ))
  if i == 0 then print("${{a is Error}} ${{b is Error}} ${{c is Error}}")
)
"##
        )
    };
    assert_eq!(run(&prog(1)), vec!["true true true"]);
    if let Some(out) = run_asan_case(&prog(3), true, true) {
        assert_eq!(out, vec!["true true true"]);
    }
    let few = live_allocs_with_leak_runtime(&prog(10), "anyval_container_store_a");
    let many = live_allocs_with_leak_runtime(&prog(40), "anyval_container_store_b");
    if let (Some(few), Some(many)) = (few, many) {
        assert_eq!(few, many, "live allocations grow with the number of caught faults");
    }
}

#[test]
fn test_a_list_literal_made_as_anyval_takes_any_value() {
    let src = r##"import { print } from "std/io"
import { push } from "std/array"
var t: AnyVal = [1, "x"]
t[1] = { "a": 1 }
print(t)
val n: AnyVal = [["a"]]
push(n, 1)
push(n[0], 2)
print(n)
val o: AnyVal = { "l": ["a"], "d": [["b"]] }
push(o["l"], 1)
push(o["d"][0], 3)
print(o)
val rows: AnyVal = [{ "n": ["a"] }]
push(rows[0]["n"], 1)
push(rows, 7)
print(rows)
val take = (v: AnyVal) =>
  push(v, true)
  print(v)
take(["a"])
take(if true then [["a"]] else [["b"]])
val c: AnyVal = if true then ["a"] else ["b"]
push(c, 1)
print(c)
val h: AnyVal[] = [["a"], { "x": ["y"] }]
push(h[0], 1)
push(h[1]["x"], 2)
print(h)
"##;
    assert_eq!(
        run(src),
        vec![
            "[1, {\"a\": 1}]",
            "[[\"a\", 2], 1]",
            "{\"l\": [\"a\", 1], \"d\": [[\"b\", 3]]}",
            "[{\"n\": [\"a\", 1]}, 7]",
            "[\"a\", true]",
            "[[\"a\"], true]",
            "[\"a\", 1]",
            "[[\"a\", 1], {\"x\": [\"y\", 2]}]",
        ]
    );
}

#[test]
fn test_a_wrong_store_inside_async_is_an_error_value() {
    let src = r##"import { print } from "std/io"
import { push, set } from "std/array"
import { async, await } from "std/async"

type P = { "a": Int32 }

val show = (label: String, r: Null | Error) =>
  print("${label}: ${r}")

val dyn = (): AnyVal => "x"

show("push list", async((): Null =>
  val xs: Int32[] = [1]
  val v: AnyVal = xs
  push(v, dyn())
).await())
show("push tagged list", async((): Null =>
  val xs: (Int32 | Null)[] = [1]
  val v: AnyVal = xs
  push(v, dyn())
).await())
show("set", async((): Null =>
  val xs: (Int32 | Null)[] = [1]
  val v: AnyVal = xs
  set(v, 0, dyn())
).await())
show("index list", async((): Null =>
  val xs: Int32[] = [1]
  val v: AnyVal = xs
  v[0] = dyn()
).await())
show("index tagged list", async((): Null =>
  val xs: (Int32 | Null)[] = [1]
  val v: AnyVal = xs
  v[0] = dyn()
).await())
show("map key", async((): Null =>
  val m: { String: Int32 } = { "a": 1 }
  val v: AnyVal = m
  v["a"] = dyn()
).await())
show("map new key", async((): Null =>
  val m: { String: Int32 } = {}
  val v: AnyVal = m
  v["b"] = dyn()
).await())
show("field", async((): Null =>
  val p: P = { "a": 1 }
  val v: AnyVal = p
  v["a"] = dyn()
).await())
show("record list", async((): Null =>
  val ps: P[] = [{ "a": 1 }]
  val v: AnyVal = ps
  push(v, dyn())
).await())
val captured = () =>
  val shared: (Int32 | Null)[] = [1]
  val sharedMap: { String: Int32 } = { "a": 1 }
  val sv: AnyVal = shared
  val smv: AnyVal = sharedMap
  show("captured list", async((): Null =>
    push(sv, dyn())
  ).await())
  show("captured map", async((): Null =>
    smv["z"] = dyn()
  ).await())
captured()
print("done")
"##;
    let list = "Runtime error: the value stored in the list is not of the list's element type";
    let flat = "Runtime error: cannot store a String into a flat Int32 array";
    let map = "Runtime error: the value stored in the map is not of the map's element type";
    let field = "50:4: Runtime error: the value written to the record field `a` is not of the field's type (it takes Int32, not a String)";
    let record = "Runtime error: cannot push a non-record value into a sealed-ptr record array";
    let mut expected: Vec<String> = [
        ("push list", flat),
        ("push tagged list", list),
        ("set", list),
        ("index list", flat),
        ("index tagged list", list),
        ("map key", map),
        ("map new key", map),
        ("field", field),
        ("record list", record),
        ("captured list", list),
        ("captured map", map),
    ]
    .iter()
    .map(|(at, message)| format!("{at}: {{\"type\": \"error\", \"message\": \"{message}\"}}"))
    .collect();
    expected.push("done".to_string());
    let got: Vec<String> = run(src).iter().map(|l| without_fault_path(l)).collect();
    assert_eq!(got, expected);
}

#[test]
fn test_writes_through_a_narrowed_record_reach_the_value() {
    // A record that already has `P`'s layout is shared, not copied, so every way of writing through
    // the narrowed name is seen through the original.
    let parsed_path = scratch("anyval_narrowed_writes.json");
    let parsed_list_path = scratch("anyval_narrowed_writes_list.json");
    // Parsed records list their fields in key order; a `P` declared in that order shares them.
    let parsed = (
        r#"{ "id": Int32, "rec": In, "recs": In[], "s": String, "tags": Int32[], "w": In | Null }"#,
        r#"{"id": 1, "rec": {"k": 1, "v": "x"}, "recs": [{"k": 1, "v": "x"}], "s": "a", "tags": [1], "w": {"k": 2, "v": "y"}}"#,
        &[r#"["id"] = 9"#, r#"["rec"]["k"] = 8"#, r#"["recs"][0]["k"] = 11"#, r#"["s"] = "z""#, r#"["w"] = null"#][..],
        &[r#"push(@["tags"], 7)"#, r#"push(@["recs"], { "k": 3, "v": "c" })"#][..],
        r#"{"id": 9, "rec": {"k": 8, "v": "x"}, "recs": [{"k": 11, "v": "x"}, {"k": 3, "v": "c"}], "s": "z", "tags": [1, 7], "w": null}"#,
    );
    let typed = (
        r#"{ "id": Int32, "m": { String: Int32 }, "rec": In, "recs": In[], "s": String, "tags": Int32[], "w": In | Null, "o": String | Null, "wide": Int64[], "f": Float64[], "ss": String[], "n": Int32[][] }"#,
        r#"{"id": 1, "m": {"a": 1}, "rec": {"k": 1, "v": "x"}, "recs": [{"k": 1, "v": "x"}], "s": "a", "tags": [1], "w": {"k": 2, "v": "y"}, "o": null, "wide": [1], "f": [1.5], "ss": ["a"], "n": [[1]]}"#,
        &[r#"["id"] = 9"#, r#"["m"]["b"] = 2"#, r#"["rec"]["k"] = 8"#, r#"["recs"][0]["k"] = 11"#, r#"["s"] = "z""#, r#"["w"] = null"#, r#"["o"] = "set""#][..],
        &[
            r#"push(@["tags"], 7)"#,
            r#"push(@["recs"], { "k": 3, "v": "c" })"#,
            r#"push(@["wide"], 7i64)"#,
            r#"push(@["f"], 2.5)"#,
            r#"push(@["ss"], "b")"#,
            r#"push(@["n"][0], 3)"#,
        ][..],
        r#"{"id": 9, "m": {"a": 1, "b": 2}, "rec": {"k": 8, "v": "x"}, "recs": [{"k": 11, "v": "x"}, {"k": 3, "v": "c"}], "s": "z", "tags": [1, 7], "w": null, "o": "set", "wide": [1, 7], "f": [1.5, 2.5], "ss": ["a", "b"], "n": [[1, 3]]}"#,
    );
    for (from_json, (ty, data, sets, pushes, after)) in [(true, parsed), (false, typed)] {
        let writes = |name: &str, indent: &str| -> String {
            sets.iter()
                .map(|set| format!("{indent}{name}{set}\n"))
                .chain(pushes.iter().map(|push| format!("{indent}{}\n", push.replace('@', name))))
                .collect()
        };
        let mut src = format!(
            "import {{ print }} from \"std/io\"\nimport {{ readJson, writeFile }} from \"std/fs\"\nimport {{ push }} from \"std/array\"\n\
             type In = {{ \"k\": Int32, \"v\": String }}\ntype P = {ty}\ntype L = P[]\n\
             val edit = (p: P): Null =>\n{}  return null\nval editFirst = (l: L): Null =>\n  edit(l[0])\n  return null\n",
            writes("p", "  ")
        );
        if from_json {
            src += &format!(
                "writeFile(\"{}\", {:?})\nwriteFile(\"{}\", {:?})\n",
                parsed_path.display(),
                data,
                parsed_list_path.display(),
                format!("[{data}]")
            );
        }
        let mut expected = Vec::new();
        for by_match in [true, false] {
            for (form, list, body) in [
                ("call", false, "edit(x)\n".to_string()),
                ("list", true, "editFirst(x)\n".to_string()),
                ("bind", false, format!("val p: P = x\n{}", writes("p", ""))),
                ("push", false, format!("val acc: P[] = []\npush(acc, x)\n{}", writes("acc[0]", ""))),
                ("listBind", true, format!("val l: L = x\nval p: P = l[0]\n{}", writes("p", ""))),
                ("direct", false, writes("x", "")),
                ("listDirect", true, writes("x[0]", "")),
                ("twice", false, format!("val p: P = x\nval q: P = x\n{}", writes("p", ""))),
            ] {
                let name = format!("{form}{}", if by_match { "Match" } else { "If" });
                let narrowed = if list { "L" } else { "P" };
                let indent = if by_match { "      " } else { "    " };
                let body: String = body.lines().chain(["print(x)"]).map(|l| format!("{indent}{l}\n")).collect();
                src += &format!("val {name} = (x: AnyVal): Null =>\n");
                src += &if by_match {
                    format!("  match x\n    is {narrowed} =>\n{body}    else => print(\"no\")\n")
                } else {
                    format!("  if x is {narrowed} then\n{body}  else print(\"no\")\n")
                };
                src += "  return null\n";
                if from_json {
                    let path = if list { &parsed_list_path } else { &parsed_path };
                    src += &format!("{name}(readJson(\"{}\"))\n", path.display());
                } else {
                    let value = if list { format!("[{data}]") } else { data.to_string() };
                    src += &format!("val {name}Value: {narrowed} = {value}\n{name}({name}Value)\n");
                }
                expected.push(if list { format!("[{after}]") } else { after.to_string() });
            }
        }
        assert_eq!(run(&src), expected, "from_json: {from_json}");
    }
}

#[test]
fn test_storing_a_self_listing_record_through_anyval_shares_it() {
    let output = run(r#"import { print } from "std/io"
import { push, length } from "std/array"
type Node = { "id": Int32, "kids": Node[] }
type N = { "id": Int32, "kids": N[] }
type H = { "one": N, "all": N[] }
val h: H = { "one": { "id": 0, "kids": [] }, "all": [] }
val x: AnyVal = h
val y: Node = { "id": 1, "kids": [] }
val z: AnyVal = y
x["one"] = z
y["id"] = 5
print("field ${h["one"]["id"]}")
y["id"] = 1
push(x["all"], z)
y["id"] = 6
print("push ${h["all"][0]["id"]}")
y["id"] = 1
x["all"][0] = z
y["id"] = 7
print("index ${h["all"][0]["id"]}")
val a: N = { "id": 1, "kids": [] }
val b: N = { "id": 2, "kids": [] }
push(b["kids"], { "id": 3, "kids": [] })
val av: AnyVal = a
val kids: AnyVal = b["kids"]
av["kids"] = kids
push(b["kids"], { "id": 4, "kids": [] })
print("list ${length(a["kids"])}")
"#);
    assert_eq!(output, vec!["field 5", "push 6", "index 7", "list 2"]);
}

#[test]
fn test_a_list_stored_into_typed_record_lists_stays_shared() {
    let output = run(r#"import { print } from "std/io"
import { push } from "std/array"
type P = { "a": Int32, "t": Int32[] }
type Rows = P[][]
type ByKey = { String: P[] }
val d: AnyVal = [[{ "a": 1, "t": [1] }]]
val m: AnyVal = { "k": [{ "a": 1, "t": [1] }] }
val mine: AnyVal = [{ "a": 2, "t": [] }]
val other: AnyVal = [{ "a": 2, "t": [] }]
val go = (): Null =>
  if d is Rows && m is ByKey then
    val typed: Rows = d
    val typedMap: ByKey = m
    push(d, mine)
    push(mine, { "a": 3, "t": [] })
    m["m"] = other
    push(other, { "a": 4, "t": [] })
    print(typed[1])
    print(typedMap["m"])
  else print("no")
  return null
go()
"#);
    assert_eq!(
        output,
        vec![
            r#"[{"a": 2, "t": []}, {"a": 3, "t": []}]"#,
            r#"[{"a": 2, "t": []}, {"a": 4, "t": []}]"#,
        ]
    );
}

#[test]
fn test_tuple_literal_of_a_type_parameter_is_a_tuple_in_every_position() {
    let src = include_str!("../fixtures/generic_tuple_positions.lin");
    let want: Vec<String> = include_str!("../fixtures/generic_tuple_positions.out").lines().map(String::from).collect();
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_list_pushed_or_set_into_a_list_of_tuples_is_refused() {
    let pairs = "val tl: [Int32, Int32][] = [[1, 2]]\nval xs: Int32[] = [1]\n";
    assert_view_refused(&format!("{pairs}push(tl, xs)\n"), &["`tl` is a [Int32, Int32][], but 'push' writes through it"]);
    assert_view_refused(&format!("{pairs}set(tl, 0, xs)\n"), &["`tl` is a [Int32, Int32][], but 'set' writes through it"]);
    assert_view_refused(
        &format!("val add = <V>(l: V[], x: V): Null => push(l, x)\n{pairs}add(tl, xs)\n"),
        &["`tl` is a [Int32, Int32][]", "'add'", "writes through it"],
    );
    assert_view_refused(
        "val g = <T>(x: T[]): Null =>\n  val l: [T, T][] = []\n  push(l, x)\ng([1])\n",
        &["'push' writes through it", "[T, T][]"],
    );
}

#[test]
fn test_push_of_a_value_the_list_cannot_hold_is_refused() {
    assert_view_refused(
        "val l: Int32[] = []\nval x: Int32 | String = \"s\"\npush(l, x)\n",
        &["`l` is a Int32[], but 'push' writes through it"],
    );
}

#[test]
fn test_user_generic_writing_a_value_the_list_cannot_hold_is_refused() {
    let ints = "val l: Int32[] = []\nval x: Int32 | String = \"s\"\n";
    assert_view_refused(
        &format!("val add = <V>(xs: V[], v: V): Null => push(xs, v)\n{ints}add(l, x)\n"),
        &["`l` is a Int32[]", "'add'", "writes through it"],
    );
    assert_view_refused(
        &format!("val put = <V>(xs: V[], v: V): Null =>\n  xs[0] = v\n{ints}put(l, x)\n"),
        &["`l` is a Int32[]", "'put'"],
    );
}

#[test]
fn test_user_generic_that_only_reads_accepts_a_wider_value() {
    let src = view_source(
        "val count = <V>(xs: V[], v: V): Int32 => length(xs)\nval l: Int32[] = [1, 2]\nval x: Int32 | String = \"s\"\nprint(count(l, x))\n",
    );
    assert_eq!(run(&src), vec!["2".to_string()]);
}

/// #1122: a value that may be null is not stored in a list or map that cannot hold null.
#[test]
fn test_a_possibly_null_value_stored_in_a_list_that_cannot_hold_null_is_refused() {
    let types = [("Int32", "1"), ("String", "\"s\""), ("R", "{ \"n\": 1 }"), ("S", "{ \"k\": \"c\", \"r\": 1 }")];
    for (ty, value) in types {
        let head = format!(
            "type R = {{ \"n\": Int32 }}\ntype S = {{ \"k\": \"c\", \"r\": Int32 }} | {{ \"k\": \"r\", \"w\": Int32 }}\n\
             val m: {{ String: {ty} }} = {{ \"a\": {value} }}\nval out: {ty}[] = [{value}]\nval x = m[\"a\"]\n"
        );
        for store in [
            "push(out, x)\n",
            "out.push(x)\n",
            "set(out, 0, x)\n",
            "out.set(0, x)\n",
            "push(out, m[\"a\"])\n",
            "val add = <V>(l: V[], v: V): Null => push(l, v)\nadd(out, x)\n",
            "val add = <V>(l: V[], v: V): Null => push(l, v)\nval pass = <V>(l: V[], v: V): Null => add(l, v)\npass(out, x)\n",
        ] {
            let held = format!("`out` as `({ty} | Null)[]`");
            let shown = if ty == "S" { "which cannot hold null" } else { held.as_str() };
            assert_view_refused(&format!("{head}{store}"), &["this value is a", "| Null", "check for null first", shown]);
        }
    }
    let ints = "val m: { String: Int32 } = {}\nval out: Int32[] = []\n";
    for store in [
        "val f = (l: Int32[], v: Int32 | Null): Null => push(l, v)\n",
        "type M = Int32 | Null\nval f = (l: Int32[], v: M): Null => push(l, v)\n",
        "val g = <T>(l: T[], n: { String: T }): Null => push(l, n[\"k\"])\ng(out, m)\n",
        "val extend = <V>(l: V[], xs: V[]): Null => xs.for(x => l.push(x))\nval o: (Int32 | Null)[] = [null]\nextend(out, o)\n",
        "val put = <V>(n: { String: V }, v: V): Null =>\n  n[\"k\"] = v\nput(m, m[\"a\"])\n",
    ] {
        assert_view_refused(&format!("{ints}{store}"), &["cannot hold null"]);
    }
    assert_view_refused(
        "import { shared, set as replaceShared } from \"std/async\"\nval m: { String: Int32 } = {}\nval s = shared(1)\nreplaceShared(s, m[\"a\"])\n",
        &["Shared<Int32>, which cannot hold null"],
    );
}

#[test]
fn test_narrowed_values_and_lists_that_hold_null_still_compile() {
    let src = r#"import { print } from "std/io"
import { push, set } from "std/array"
type R = { "n": Int32 }
type S = { "k": "c", "r": Int32 } | { "k": "r", "w": Int32 }
val add = <V>(xs: V[], v: V): Null => push(xs, v)

val ints = (m: { String: Int32 }): Null =>
  val out: Int32[] = [0]
  val x = m["a"]
  if x != null then push(out, x)
  if x is Int32 then set(out, 0, x)
  push(out, x ?? 2)
  match x
    is Int32 => add(out, x)
    else => print("none")
  m["w"] = 3
  push(out, m["w"])
  print(out)

val strings = (m: { String: String }): Null =>
  val out: String[] = []
  val x = m["a"]
  if x != null then add(out, x)
  push(out, m["zz"] ?? "d")
  print(out)

val records = (m: { String: R }): Null =>
  val out: R[] = []
  val x = m["a"]
  if x != null then push(out, x)
  if x is R then add(out, x)
  print(out)

val sums = (m: { String: S }): Null =>
  val out: S[] = []
  val x = m["a"]
  if x != null then push(out, x)
  add(out, m["zz"] ?? { "k": "r", "w": 9 })
  print(out)

val holders = (m: { String: R }): Null =>
  val a: (R | Null)[] = []
  push(a, m["zz"])
  add(a, m["zz"])
  set(a, 0, m["a"])
  val b: Null[] = []
  push(b, null)
  val c: AnyVal[] = []
  push(c, m["zz"])
  val d: AnyVal = []
  push(d, m["zz"])
  val lists: { String: R[] } = {}
  lists["a"] = lists["a"] ?? []
  lists["a"].push({ "n": 4 })
  print(a)
  print(b)
  print(c)
  print(d)
  print(lists)

ints({ "a": 1 })
strings({ "a": "s" })
records({ "a": { "n": 1 } })
sums({ "a": { "k": "c", "r": 1 } })
holders({ "a": { "n": 1 } })
"#;
    let want: Vec<String> = [
        "[1, 1, 1, 1, 3]".to_string(),
        r#"["s", "d"]"#.to_string(),
        r#"[{"n": 1}, {"n": 1}]"#.to_string(),
        r#"[{"k": "c", "r": 1}, {"k": "r", "w": 9}]"#.to_string(),
        r#"[{"n": 1}, null]"#.to_string(),
        "[null]".to_string(),
        "[null]".to_string(),
        "[null]".to_string(),
        r#"{"a": [{"n": 4}]}"#.to_string(),
    ]
    .to_vec();
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_flatten_of_a_literal_with_an_empty_list_inside_a_generic() {
    let src = r#"import { print } from "std/io"
import { flatten } from "std/iter"
type R = { "n": Int32 }
val g = <T>(a: T, b: T): T[] => [[b], [], [a]].flatten()
val h = <T>(a: T): T[] => [[], [a]].flatten()
val r: R = { "n": 1 }
print(g(1, 2))
print(g("x", "y"))
print(g(r, { "n": 2 }))
print(h(r))
"#;
    let want: Vec<String> = ["[2, 1]", r#"["y", "x"]"#, r#"[{"n": 2}, {"n": 1}]"#, r#"[{"n": 1}]"#].iter().map(|s| s.to_string()).collect();
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

/// Narrowed parsed data passed on, bound and iterated, whose lists and maps typed code cannot read
/// as they were parsed (#1110, #1113).
#[test]
fn test_narrowed_nested_containers_reach_typed_code() {
    let row = r#"{"a": 1, "s": "x"}"#;
    let extra = r#"{"a": 1, "s": "x", "zz": 1}"#;
    let reordered = r#"{"s": "x", "a": 1}"#;
    // The type, the data holding records R or a map M, an access to a number, and an iteration.
    let shapes: &[(&str, &str, &str, &str)] = &[
        ("R[][]", "[[R]]", r#"b[0][0]["a"]"#, r#"x.for(l => print(l[0]["a"]))"#),
        ("R[][][]", "[[[R]]]", r#"b[0][0][0]["a"]"#, r#"x.for(p => p.for(l => print(l[0]["a"])))"#),
        ("{ String: R[] }", r#"{"k": [R]}"#, r#"b["k"][0]["a"]"#, r#"keys(x).for(k => print(x[k][0]["a"]))"#),
        ("{ String: R[][] }", r#"{"k": [[R]]}"#, r#"b["k"][0][0]["a"]"#, r#"keys(x).for(k => print(x[k][0][0]["a"]))"#),
        ("{ String: R }[]", r#"[{"k": R}]"#, r#"b[0]["k"]["a"]"#, r#"x.for(m => print(m["k"]["a"]))"#),
        (r#"{ "f": R[][] }"#, r#"{"f": [[R]]}"#, r#"b["f"][0][0]["a"]"#, r#"x["f"].for(l => print(l[0]["a"]))"#),
        (r#"{ "f": { String: R[] } }"#, r#"{"f": {"k": [R]}}"#, r#"b["f"]["k"][0]["a"]"#, r#"print(x["f"]["k"][0]["a"])"#),
        (r#"{ "f": { String: R }[] }"#, r#"{"f": [{"k": R}]}"#, r#"b["f"][0]["k"]["a"]"#, r#"x["f"].for(m => print(m["k"]["a"]))"#),
        (r#"{ "f": R[] | Null }"#, r#"{"f": [R]}"#, r#"b["f"][0]["a"]"#, r#"print(x["f"][0]["a"])"#),
        (r#"{ "f": R[] }[]"#, r#"[{"f": [R]}]"#, r#"b[0]["f"][0]["a"]"#, r#"x.for(r => print(r["f"][0]["a"]))"#),
        (r#"{ "m": { String: Int32 } }"#, r#"{"m": M}"#, r#"b["m"]["a"]"#, r#"print(x["m"]["a"])"#),
        (r#"{ "m": { String: Int32 } }[]"#, r#"[{"m": M}]"#, r#"b[0]["m"]["a"]"#, r#"x.for(r => print(r["m"]["a"]))"#),
        (r#"{ "p": { "m": { String: Int32 } } }"#, r#"{"p": {"m": M}}"#, r#"b["p"]["m"]["a"]"#, r#"print(x["p"]["m"]["a"])"#),
    ];
    let mut src = String::from(
        "import { print } from \"std/io\"\nimport { readJson, writeFile } from \"std/fs\"\nimport { for } from \"std/iter\"\n\
         import { keys } from \"std/object\"\ntype R = { \"a\": Int32, \"s\": String }\n",
    );
    let mut expected = Vec::new();
    for (s, (ty, data, access, iter)) in shapes.iter().enumerate() {
        for (v, row) in [row, extra, reordered].into_iter().enumerate() {
            let mut data = data.replace('R', row).replace('M', r#"{"a": 1}"#);
            // A record holding a map may have more fields than its type too.
            if v == 1 && !data.contains(r#""a": 1, "s""#) {
                let end = data.rfind('}').unwrap();
                data.insert_str(end, r#", "zz": 1"#);
            }
            let path = scratch(&format!("narrowed_nested_{s}_{v}.json"));
            let n = format!("{s}_{v}");
            src += &format!(
                "type T{n} = {ty}\nwriteFile(\"{path}\", {data:?})\n\
                 val use{n} = (b: T{n}): Null =>\n  print({access})\n  return null\n\
                 val pass{n} = (x: AnyVal): Null =>\n  match x\n    is T{n} => use{n}(x)\n    else => print(\"no\")\n  return null\n\
                 val bind{n} = (x: AnyVal): Null =>\n  if x is T{n} then\n    val b: T{n} = x\n    print({access})\n  else print(\"no\")\n  return null\n\
                 val iter{n} = (x: AnyVal): Null =>\n  match x\n    is T{n} => {iter}\n    else => print(\"no\")\n  return null\n\
                 pass{n}(readJson(\"{path}\"))\nbind{n}(readJson(\"{path}\"))\niter{n}(readJson(\"{path}\"))\n",
                path = path.display(),
            );
            expected.extend(["1", "1", "1"].map(String::from));
        }
    }
    // Rows also held under another name.
    src += "val one: AnyVal = { \"a\": 1, \"s\": \"x\" }\nval held: AnyVal = [[one]]\ntype H = R[][]\n\
            val useHeld = (b: H): Null =>\n  print(b[0][0][\"a\"])\n  return null\n\
            if held is H then useHeld(held) else print(\"no\")\n";
    expected.push("1".to_string());
    assert_eq!(run(&src), expected);
}

#[test]
fn test_a_literal_made_as_anyval_takes_any_value_at_any_depth() {
    let src = r##"import { print } from "std/io"
import { push, set } from "std/array"

type H = { "extra": AnyVal, "n": Int32 }

val c: AnyVal = { "xs": [1, 2] }
push(c["xs"], "x")
print(c)

val take = (v: AnyVal) =>
  push(v["a"]["b"], "y")
  print(v)
take({ "a": { "b": [1] } })

val make = (): AnyVal => { "r": [true], "n": [[1.5]] }
val m = make()
push(m["r"], 1)
push(m["n"][0], "z")
print(m)

val ret = (b: Boolean): AnyVal =>
  if b then
    return { "early": [1] }
  return { "late": [2] }
val early = ret(true)
push(early["early"], "q")
val late = ret(false)
push(late["late"], "q")
print("${early} ${late}")

val xs: AnyVal[] = []
push(xs, [1, 2])
push(xs[0], "x")
xs[0] = [3]
push(xs[0], null)
set(xs, 0, [4])
push(xs[0], "s")
push(xs, { "k": [5] })
push(xs[1]["k"], "s")
print(xs)

val o: AnyVal = {}
o["list"] = [5]
push(o["list"], "six")
o["obj"] = { "q": [6] }
push(o["obj"]["q"], false)
print(o)

val flag = true
val i: AnyVal = if flag then { "a": [1] } else [2]
push(i["a"], "if")
print(i)

val mt: AnyVal = match 1
  is Int32 => { "m": [1] }
  else => [3]
push(mt["m"], "match")
print(mt)

val mm: { String: AnyVal } = { "p": [1], "q": { "r": [2] } }
val mv: AnyVal = mm
push(mv["p"], "x")
push(mv["q"]["r"], "y")
print(mm)

val h: H = { "extra": { "z": [1] }, "n": 1 }
push(h["extra"]["z"], "w")
print(h)

val rows: AnyVal = [{ "v": [1], "w": 1 }]
push(rows[0]["v"], "r")
rows[0]["w"] = "w"
print(rows)

val withDefault = (v: AnyVal = { "d": [1] }) =>
  push(v["d"], "s")
  print(v)
withDefault()

val spread: AnyVal = { ...{ "s": [1] }, "l": [2] }
push(spread["s"], "a")
push(spread["l"], "b")
print(spread)
"##;
    assert_eq!(
        run(src),
        vec![
            "{\"xs\": [1, 2, \"x\"]}",
            "{\"a\": {\"b\": [1, \"y\"]}}",
            "{\"r\": [true, 1], \"n\": [[1.5, \"z\"]]}",
            "{\"early\": [1, \"q\"]} {\"late\": [2, \"q\"]}",
            "[[4, \"s\"], {\"k\": [5, \"s\"]}]",
            "{\"list\": [5, \"six\"], \"obj\": {\"q\": [6, false]}}",
            "{\"a\": [1, \"if\"]}",
            "{\"m\": [1, \"match\"]}",
            "{\"p\": [1, \"x\"], \"q\": {\"r\": [2, \"y\"]}}",
            "{\"extra\": {\"z\": [1, \"w\"]}, \"n\": 1}",
            "[{\"v\": [1, \"r\"], \"w\": \"w\"}]",
            "{\"d\": [1, \"s\"]}",
            "{\"s\": [1, \"a\"], \"l\": [2, \"b\"]}",
        ]
    );
}

#[test]
fn test_a_typed_list_seen_as_anyval_keeps_its_element_type() {
    let src = r##"import { print } from "std/io"
import { push } from "std/array"
import { map } from "std/iter"
import { async, await } from "std/async"

val typed: Int32[] = [1]
val message = (r: Null | Error) =>
  if r is Error then print(r["message"]) else print("stored")

message(async((): Null =>
  val xs: Int32[] = [1]
  val held: AnyVal = { "xs": xs }
  push(held["xs"], "x")
).await())
message(async((): Null =>
  val mapped: AnyVal = [1, 2].map(x => x)
  push(mapped, "x")
).await())
"##;
    assert_eq!(run(src), vec!["Runtime error: cannot store a String into a flat Int32 array"; 2]);
}

// `take`, `drop`, `slice` and `reverse` of a list are one bulk copy (`lin_list_copy` /
// `lin_list_reversed`). The result shares the elements, never the list's own storage.
#[test]
fn test_list_copies_are_independent_of_their_source() {
    assert_union_case(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { take, drop, range, map } from "std/iter"
import { push, slice, reverse } from "std/array"
type P = { "n": Int32, "name": String }
val show = (label: String, xs: Int32[], ys: Int32[]): Null => print("${label} ${toString(xs)} ${toString(ys)}")

val ints: Int32[] = [1, 2, 3, 4, 5]
val a = ints.take(3)
val b = ints.drop(3)
val c = ints.slice(1, -1)
val d = ints.reverse()
a[0] = 100
b[0] = 200
c[0] = 300
d[0] = 400
ints[1] = 20
push(a, 6)
show("ints", ints, a)
show("parts", b, c)
show("rev", d, ints.reverse())
show("bounds", ints.take(-1), ints.drop(-1))
show("over", ints.take(9), ints.drop(9))
show("empty", ints.take(0).reverse(), ints.slice(4, 2))

val floats: Float64[] = [1.5, 2.5, 3.5]
print("${toString(floats.reverse())} ${toString(floats.drop(1))}")
val bytes: UInt8[] = [1u8, 2u8, 3u8]
print(toString(bytes.reverse().take(2)))
val flags: Boolean[] = [true, false, false]
print(toString(flags.reverse()))

val strs: String[] = range(0, 4).map(i => "s${i}")
val s = strs.reverse()
val t = strs.drop(2)
s[0] = "x"
t[0] = "y"
print("${toString(strs)} ${toString(s)} ${toString(t)} ${toString(strs.take(2))}")

val nested: Int32[][] = [[1], [2], [3]]
val inner = nested.reverse()
push(inner[0], 9)
print("${toString(nested)} ${toString(inner)}")

val rows: P[] = range(0, 3).map(i => { "n": i, "name": "r${i}" })
val some = rows.drop(1)
val back = rows.reverse()
some[0]["n"] = 41
back[0] = { "n": 7, "name": "new" }
push(some, { "n": 8, "name": "extra" })
print("${toString(rows)}")
print("${toString(some)}")
print("${toString(back)}")

val mixed: (Int32 | String)[] = [1, "two", 3]
print(toString(mixed.reverse().take(2)))
val gaps: (Int32 | Null)[] = [1, null, 3]
print(toString(gaps.drop(1)))
"#,
        &[
            "ints [1, 20, 3, 4, 5] [100, 2, 3, 6]",
            "parts [200, 5] [300, 3, 4]",
            "rev [400, 4, 3, 2, 1] [5, 4, 3, 20, 1]",
            "bounds [] [1, 20, 3, 4, 5]",
            "over [1, 20, 3, 4, 5] []",
            "empty [] []",
            "[3.5, 2.5, 1.5] [2.5, 3.5]",
            "[3, 2]",
            "[false, false, true]",
            r#"["s0", "s1", "s2", "s3"] ["x", "s2", "s1", "s0"] ["y", "s3"] ["s0", "s1"]"#,
            "[[1], [2], [3, 9]] [[3, 9], [2], [1]]",
            r#"[{"n": 0, "name": "r0"}, {"n": 41, "name": "r1"}, {"n": 2, "name": "r2"}]"#,
            r#"[{"n": 41, "name": "r1"}, {"n": 2, "name": "r2"}, {"n": 8, "name": "extra"}]"#,
            r#"[{"n": 7, "name": "new"}, {"n": 41, "name": "r1"}, {"n": 0, "name": "r0"}]"#,
            r#"[3, "two"]"#,
            "[null, 3]",
        ],
    );
}

// A list reached through `AnyVal` can be stored tagged under its static type: the copy of one reads
// as its type says, and writing to the copy or the source is not seen by the other.
#[test]
fn test_list_copies_of_a_tagged_list() {
    assert_union_case(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { take, drop, reduce } from "std/iter"
import { slice, reverse, sum } from "std/array"
type P = { "n": Int32 }
type Ints = Int32[]
type Ps = P[]
val anyInts: AnyVal = [1, 2, 3, 4]
val anyRows: AnyVal = [{ "n": 1 }, { "n": 2 }, { "n": 3 }]
val run = (ints: Int32[], rows: P[]): Null =>
  val a = ints.drop(1)
  val b = ints.reverse()
  val c = rows.reverse()
  val d = rows.take(2)
  a[0] = 50
  ints[3] = 40
  print("${toString(ints)} ${toString(a)} ${toString(b)} ${ints.slice(1).sum()}")
  c[0]["n"] = 30
  print("${toString(rows)} ${toString(c)} ${toString(d)} ${d.reduce(0, (acc, p) => acc + p["n"])}")
if anyInts is Ints && anyRows is Ps then run(anyInts, anyRows) else print("no")
"#,
        &[
            "[1, 2, 3, 40] [50, 3, 4] [4, 3, 2, 1] 45",
            r#"[{"n": 1}, {"n": 2}, {"n": 30}] [{"n": 30}, {"n": 2}, {"n": 1}] [{"n": 1}, {"n": 2}] 3"#,
        ],
    );
}

// The copy of a list widened to `AnyVal` still refuses an element its type rules out.
#[test]
fn test_list_copy_keeps_its_element_type_when_widened() {
    let err = run_failing_binary(
        r#"import { print } from "std/io"
import { take } from "std/iter"
val put = (v: AnyVal): Null => v[0] = 1
val strs: String[] = ["a", "b"]
put(strs.take(1))
print("unreachable")
"#,
    );
    assert!(err.contains("not of the list's element type"), "{err}");
}

// Copies of a list shared between threads are each thread's own.
#[test]
fn test_list_copies_of_a_list_shared_between_threads() {
    assert_union_case(
        r#"import { print } from "std/io"
import { toString, join } from "std/string"
import { async, await } from "std/async"
import { take, drop, map, range } from "std/iter"
import { reverse, sum } from "std/array"
val names: String[] = range(0, 50).map(i => "n${i}")
val nums: Int32[] = range(0, 50).map(i => i)
val job = (k: Int32): Int32 =>
  val mine = nums.reverse().drop(k).take(3)
  mine[0] = mine[0] + 1000
  val labels = names.drop(k).take(2).reverse()
  labels[0] = "z"
  return mine.sum()
val ps = range(0, 8).map(k => async(() => job(k)))
print(toString(ps.map(p => await(p))))
print("${nums.take(3).sum()} ${names.take(2).join(",")}")
"#,
        &["[1144, 1141, 1138, 1135, 1132, 1129, 1126, 1123]", "3 n0,n1"],
    );
}

#[test]
fn test_list_copies_do_not_leak() {
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ take, drop, range, map, for }} from "std/iter"
import {{ slice, reverse, length }} from "std/array"
type P = {{ "n": Int32, "name": String }}
var t = 0
range(0, {n}).for(i =>
  val strs = [ "a${{i}}", "b${{i}}", "c${{i}}" ]
  val rows: P[] = [ {{ "n": i, "name": "p${{i}}" }} ]
  val nested = [[i], [i + 1]]
  t = t + strs.drop(1).reverse().take(1).length() + rows.reverse().slice(0).length() + nested.reverse().drop(1).length()
)
print(toString(t))
"#
            )
        },
        "list_copies",
    );
}

#[test]
fn test_list_copies_and_string_reads_stay_bulk() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { take, drop, find } from "std/iter"
import { reverse, length } from "std/array"
val rotate = (xs: Int32[], cut: Int32): Int32[] => xs.drop(cut).reverse().take(cut)
val six = (ws: String[]): String | Null => ws.find(w => length(w) == 6)
print(toString(rotate([1, 2, 3], 1)))
print(toString(six(["abcdef"])))
"#,
    );
    let rotate = ir_function(&ir, "rotate");
    assert!(!rotate.contains("_array_push"), "a list copy pushes per element:\n{rotate}");
    assert!(ir.contains("call ptr @lin_list_copy("), "take and drop are not bulk copies");
    assert!(ir.contains("call ptr @lin_list_reversed("), "reverse is not a bulk copy");
    assert!(ir.contains("slot_ok"), "a tagged list element is read through a call");
    assert!(ir.contains("slen_fast"), "a string's length is not open-coded");
}

// `filter(…).map((x, i) => …).sum()` folds inside the chain's loop. The position a callback is given
// after a `filter` is its position in the filtered list.
#[test]
fn test_total_of_a_chain_counts_positions_after_the_filter() {
    assert_union_case(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { filter, map, range } from "std/iter"
import { sum, product } from "std/array"
type P = { "n": Int32, "on": Boolean }
type Ints = Int32[]
val ints: Int32[] = [5, 6, 7, 8, 9, 10]
print(toString(ints.filter(x => x % 2 == 0).map((x, i) => x * (i + 1)).sum()))
print(toString(ints.filter((x, i) => i > 1).map((x, i) => i).sum()))
print(toString(ints.filter(x => x > 5).filter((x, i) => i % 2 == 0).map((x, i) => x * 100 + i).sum()))
print(toString(ints.filter(x => x > 7).map((x, i) => x - i).product()))
print(toString(ints.filter(x => x > 99).map(x => x).sum()))
print(toString(ints.filter(x => x > 99).map(x => x).product()))
print(toString(range(0, 5).map((x, i) => x + i).sum()))
val rows: P[] = range(0, 6).map(i => { "n": i * 10, "on": i % 2 == 1 })
print(toString(rows.filter(p => p["on"]).map((p, i) => p["n"] + i).sum()))
val floats: Float64[] = [1.5, 2.0, 4.0]
print(toString(floats.filter(x => x < 3.0).map((x, i) => x * 2.0).sum()))
val small: Int8[] = [100i8, 100i8]
print(toString(small.map(x => x).sum()))
val logged = ints.filter(x =>
  print("f${x}")
  return x > 8
).map((x, i) =>
  print("m${x} ${i}")
  return x
).sum()
print(toString(logged))
val anyInts: AnyVal = [1, 2, 3]
if anyInts is Ints then print(toString(anyInts.filter(x => x > 1).map((x, i) => x * 10 + i).sum()))
"#,
        &[
            "52", "6", "2403", "512", "0", "1", "20", "93", "7.0", "-56",
            "f5", "f6", "f7", "f8", "f9", "f10", "m9 0", "m10 1", "19", "51",
        ],
    );
}

#[test]
fn test_total_of_a_chain_builds_no_list() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { filter, map } from "std/iter"
import { sum } from "std/array"
val total = (xs: Int32[]): Int32 => xs.filter(x => x > 1).map((x, i) => x * i).sum()
print(toString(total([1, 2, 3])))
"#,
    );
    let total = ir_function(&ir, "total");
    assert!(!total.contains("array_alloc"), "the chain still builds a list to add up:\n{total}");
}

#[test]
fn test_string_list_index_out_of_bounds_still_faults() {
    let err = run_failing_binary(
        r#"import { print } from "std/io"
val ws: String[] = ["a", "b"]
val at = (i: Int32): String => ws[i]
print(at(1))
print(at(2))
"#,
    );
    assert!(err.contains("array index 2 out of bounds (len 2)"), "{err}");
    let err = run_failing_binary(
        r#"import { print } from "std/io"
val ws: String[] = ["a", "b"]
val at = (i: Int32): String => ws[i]
print(at(0 - 1))
"#,
    );
    assert!(err.contains("array index -1 out of bounds"), "{err}");
}

// #1122: an `AnyVal` stored in a typed list by a call is checked as `a[0] = y` checks it.
#[test]
fn test_a_dynamic_value_stored_by_a_call_is_checked_like_an_index_store() {
    for (ty, init, value, used_as) in [
        ("String", "[\"x\"]", "null", "String is Null"),
        ("String", "[\"x\"]", "5", "String is Int32"),
        ("Boolean", "[true]", "null", "Boolean is Null"),
        ("Int32", "[1]", "\"q\"", "Int32 is String"),
        ("UInt8", "[1]", "300", "UInt8 is the integer 300"),
        ("Int32[]", "[[1]]", "5", "Int32[] is Int32"),
        ("String[]", "[[\"a\"]]", "null", "String[] is Null"),
        ("Int32 | String", "[1]", "true", "Int32 | String is Boolean"),
    ] {
        for store in ["a[0] = y", "push(a, y)", "set(a, 0, y)", "a.push(y)", "add(a, y)"] {
            let src = view_source(&format!(
                "val add = <T>(xs: T[], x: T): Null => push(xs, x)\nval y: AnyVal = {value}\nval a: ({ty})[] = {init}\n{store}\nprint(a)\n"
            ));
            let err = run_expect_err(&src);
            assert!(err.contains(&format!("an AnyVal value used as {used_as}")), "{ty} {value} {store}: {err}");
        }
    }
    for body in [
        "val m: { String: String } = {}\nval p = <T>(d: { String: T }, v: T): Null => d[\"k\"] = v\np(m, y)\n",
        "val a: String[] = []\nval add = <T>(xs: T[], x: T): Null => push(xs, x)\nval over = <T>(xs: T[], x: T): Null => add(xs, x)\nover(a, y)\n",
        "val a: String[][] = [[]]\npush(a[0], y)\n",
        "val a: String[] = []\nval ys: AnyVal[] = [\"a\", 5]\nys.for(v => a.push(v))\n",
        "val a: String[] = []\nval g = <T>(xs: T[], v: AnyVal): Null => push(xs, v)\ng(a, y)\n",
        "val a: String[] = [\"x\"]\nval g = <T>(xs: T[], v: AnyVal): Null => xs[0] = v\ng(a, y)\n",
        "val m: { String: String } = {}\nval g = <T>(d: { String: T }, v: AnyVal): Null => d[\"k\"] = v\ng(m, y)\n",
    ] {
        let err = run_expect_err(&view_source(&format!("val y: AnyVal = 5\n{body}")));
        assert!(err.contains("an AnyVal value used as String is Int32"), "{body}: {err}");
    }
    let shared = "import { print } from \"std/io\"\nimport { shared, get, set } from \"std/async\"\nval y: AnyVal = 5\nval s = shared(\"x\")\nset(s, y)\nprint(get(s))\n";
    assert!(run_expect_err(shared).contains("an AnyVal value used as String is Int32"));
    for (ty, value) in [("R", "{ \"n\": 1 }"), ("{ String: Int32 }", "{}")] {
        assert_view_refused(&format!("type R = {{ \"n\": Int32 }}\nval y: AnyVal = {value}\nval a: ({ty})[] = []\npush(a, y)\n"), &["AnyVal"]);
    }
}

#[test]
fn test_a_dynamic_value_that_fits_is_stored_and_a_fault_releases_it() {
    let src = view_source(
        r#"import { async, await } from "std/async"
val good: AnyVal = "go"
val bad: AnyVal = [1, 2]
val names: String[] = []
push(names, good)
set(names, 0, good)
names.push(good)
val ints: Int32[] = []
val seven: AnyVal = 7
push(ints, seven)
val wide: AnyVal[] = []
push(wide, bad)
val failed = await(async(() =>
  val own: String[] = ["ow"]
  push(own, bad)
))
print(names)
print(ints)
print(wide)
print(failed)
type R = { "n": Int32 }
val put = <T>(xs: T[], v: AnyVal): Null => xs[0] = v
val records: R[] = [{ "n": 1 }]
val eight: AnyVal = { "n": 8 }
put(records, eight)
print(records)
"#,
    );
    let out = run(&src);
    assert_eq!(&out[..3], &["[\"go\", \"go\"]", "[7]", "[[1, 2]]"]);
    assert!(out[3].contains("an AnyVal value used as String is an array"), "{out:?}");
    assert_eq!(out[4], "[{\"n\": 8}]");
    if let Some(san) = run_asan_case_full(&src, None, true, true, true) {
        let strip = |lines: &[String]| lines.iter().map(|l| without_fault_path(l)).collect::<Vec<_>>();
        assert_eq!(strip(&san), strip(&out));
    }
}

/// `sum` and `product` after a `flatMap` add up the finished list: folding inside the chain's loop
/// builds every inner list at a much higher cost.
#[test]
fn test_total_of_a_flat_map_chain_allocates_no_more_than_the_listed_form() {
    const PAIR: &str = "flatMap(x => [x, x + r])";
    let chains = [
        ("first", format!("xs.{PAIR}.map(x => x + 1).filter(x => x % 3 != 0)")),
        ("middle", format!("xs.map(x => x + 1).{PAIR}.filter(x => x % 3 != 0)")),
        ("last", format!("xs.map(x => x + 1).filter(x => x % 3 != 0).{PAIR}")),
    ];
    for (position, chain) in &chains {
        for total in ["sum", "product"] {
            let program = |step: String| {
                format!(
                    r#"import {{ print }} from "std/io"
import {{ range, map, filter, flatMap, for }} from "std/iter"
import {{ sum, product }} from "std/array"
val xs: Int32[] = range(0, 1000).map(i => i % 7)
var t = 0
range(0, 1).for(r =>
{step}
)
print(t)
"#
                )
            };
            let direct = program(format!("  t = t + {chain}.{total}()"));
            let listed = program(format!("  val ys = {chain}\n  t = t + ys.{total}()"));
            let tag = format!("flatmap_{total}_{position}");
            let Some((live, allocs)) = leak_counts_with_leak_runtime_env(&direct, &tag, &[]) else { return };
            let (_, listed_allocs) = leak_counts_with_leak_runtime_env(&listed, &tag, &[]).unwrap();
            assert!(live < 16, "{total} with flatMap {position} leaks: live_allocs={live}");
            assert!(
                allocs <= listed_allocs + 4,
                "{total} with flatMap {position}: total_allocs={allocs}, listed form {listed_allocs}"
            );
            assert_eq!(run(&direct), run(&listed));
        }
    }
}

/// A float total behind a `filter` adds up the finished list; behind `map` alone it folds in the loop.
#[test]
fn test_float_total_of_a_filtered_chain_is_not_folded_into_it() {
    let program = |step: &str| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, map, filter, for }} from "std/iter"
import {{ sum, push }} from "std/array"
val xs: Float64[] = []
range(0, 100).for(i => push(xs, i))
var t: Float64 = 0.0
range(0, 50).for(r =>
{step}
)
print(t)
"#
        )
    };
    for (chain, folded) in [("xs.filter(x => x > r)", false), ("xs.map(x => x + r)", true)] {
        let direct = program(&format!("  t = t + {chain}.sum()"));
        let listed = program(&format!("  val ys = {chain}\n  t = t + ys.sum()"));
        let Some((_, allocs)) = leak_counts_with_leak_runtime_env(&direct, "float_total", &[]) else { return };
        let (_, listed_allocs) = leak_counts_with_leak_runtime_env(&listed, "float_total", &[]).unwrap();
        assert_eq!(allocs + 50 <= listed_allocs, folded, "{chain}: total_allocs={allocs}, listed form {listed_allocs}");
        assert_eq!(run(&direct), run(&listed));
    }
}

const CHECKED_STORE_HEADER: &str = r#"import { print } from "std/io"
import { push, set } from "std/array"
import { shared, get, set as store } from "std/async"
type R = { "n": Int32 }
type S = { "k": "c", "r": Int32 } | { "k": "r", "w": Int32 }
type Tree = { "kids": Tree[] }
val pass = <T>(xs: T[], x: T): Null => push(xs, x)
val inner = <T>(xs: T[], v: AnyVal): Null => push(xs, v)
val innerIndex = <T>(xs: T[], v: AnyVal): Null => xs[0] = v
val put = <T>(d: { String: T }, k: String, v: T): Null => d[k] = v
"#;

const STORES_BY_CALL: [&str; 6] = ["push(a, y)", "set(a, 0, y)", "a.push(y)", "pass(a, y)", "inner(a, y)", "innerIndex(a, y)"];

// An `AnyVal` stored by a call is checked all the way down, not only for its kind.
#[test]
fn test_a_dynamic_value_stored_by_a_call_is_checked_element_by_element() {
    for (ty, good, bad) in [
        ("R[]", "[{ \"n\": 7 }]", "[{ \"n\": \"x\" }]"),
        ("R[]", "[{ \"n\": 7 }]", "[{ \"m\": 1 }]"),
        ("Int32[]", "[7]", "[\"x\"]"),
        ("String[][]", "[[\"z\"]]", "[[1]]"),
        ("[Int32, String]", "[7, \"z\"]", "[1]"),
        ("S", "{ \"k\": \"r\", \"w\": 7 }", "{ \"k\": \"c\", \"r\": \"x\" }"),
        ("S[]", "[{ \"k\": \"c\", \"r\": 7 }]", "[{ \"k\": \"c\", \"r\": \"x\" }]"),
        ("Tree[]", "[{ \"kids\": [] }]", "[{ \"kids\": [{ \"kids\": 5 }] }]"),
    ] {
        let list = |value: &str, store: &str| {
            format!("{CHECKED_STORE_HEADER}val y: AnyVal = {value}\nval a: ({ty})[] = [{good}]\n{store}\nprint(a)\n")
        };
        let map = |value: &str| {
            format!("{CHECKED_STORE_HEADER}val y: AnyVal = {value}\nval m: {{ String: {ty} }} = {{}}\nput(m, \"k\", y)\nprint(m)\n")
        };
        let cell = |value: &str| {
            format!("{CHECKED_STORE_HEADER}val y: AnyVal = {value}\nval g: {ty} = {good}\nval s = shared(g)\nstore(s, y)\nprint(get(s))\n")
        };
        let mut bad_sources: Vec<String> = STORES_BY_CALL.iter().map(|s| list(bad, s)).collect();
        bad_sources.push(map(bad));
        bad_sources.push(cell(bad));
        for src in bad_sources {
            let err = run_expect_err(&src);
            assert!(err.contains("Runtime error: an AnyVal value used as") || err.contains("cannot convert"), "{src}{err}");
        }

        // Every accepted store in one program, each on its own values.
        let mut src = CHECKED_STORE_HEADER.to_string();
        for (k, store) in STORES_BY_CALL.iter().enumerate() {
            let store = store
                .replace("(a, ", &format!("(a{k}, "))
                .replace("a.push", &format!("a{k}.push"))
                .replace("y)", &format!("y{k})"));
            src.push_str(&format!("val y{k}: AnyVal = {good}\nval a{k}: ({ty})[] = [{good}]\n{store}\nprint(a{k})\n"));
        }
        src.push_str(&format!("val ym: AnyVal = {good}\nval m: {{ String: {ty} }} = {{}}\nput(m, \"k\", ym)\nprint(m)\n"));
        src.push_str(&format!("val yc: AnyVal = {good}\nval g: {ty} = {good}\nval s = shared(g)\nstore(s, yc)\nprint(get(s))\n"));
        assert_eq!(run(&src).len(), STORES_BY_CALL.len() + 2, "{src}");
    }
}

// The result of an `(AnyVal) => AnyVal` call is an `AnyVal` like any other, so it is checked where it
// is stored or bound, whatever expression hands it on.
#[test]
fn test_the_result_of_an_anyval_call_is_checked_like_an_anyval_variable() {
    let header = format!("{CHECKED_STORE_HEADER}val any = (v: AnyVal): AnyVal => v\nval apply = (f: (AnyVal) => AnyVal, v: AnyVal): AnyVal => f(v)\n");
    for src in [
        "val a: Int32[][] = []\na.push(any([1, \"b\"]))",
        "val a: Int32[][] = []\nval z = any([1, \"b\"])\npush(a, z)",
        "val a: Int32[][] = []\nval c = true\na.push(if c then any([1, \"b\"]) else any([1]))",
        "val a: Int32[][] = []\na.push(apply(any, [1, \"b\"]))",
        "val m: { String: R[] } = {}\nm[\"k\"] = any([{ \"n\": \"z\" }])",
        "val y: Int32[] = any([1, \"b\"])",
        "val h: Function = any\nval a: Int32[][] = []\na.push(h([1, \"b\"]))",
    ] {
        let err = run_expect_err(&format!("{header}{src}\n"));
        assert!(err.contains("Runtime error: an AnyVal value used as"), "{src}\n{err}");
    }
    for src in [
        "val a: R[] = [{ \"n\": 1 }]\na[0] = any({ \"n\": 2 })",
        "val y: R = any({ \"n\": 2 })",
    ] {
        let err = run_expect_err(&format!("{header}{src}\n"));
        assert!(err.contains("got AnyVal"), "{src}\n{err}");
    }
}

// An `AnyVal` passed for a `T` that another argument fixed is converted to `T`, whatever the function
// does with it. A library function that only looks for it (`indexOf`) takes any value.
#[test]
fn test_a_dynamic_value_passed_for_a_fixed_type_parameter_is_checked() {
    let header = r#"import { print } from "std/io"
import { append, prepend, indexOf, arrayAllocateFilled } from "std/array"
val add = <T>(xs: T[], x: T): T[] => [...xs, x]
val opt = <T>(xs: T[], x: T | Null): T[] => if x == null then xs else [...xs, x]
"#;
    for (ty, good, bad) in [
        ("String", "\"a\"", "5"),
        ("String", "\"a\"", "[\"q\"]"),
        ("Int32 | Null", "1", "\"x\""),
        ("Boolean", "true", "0"),
        ("Float64", "1.5", "\"x\""),
        ("Int32[]", "[1]", "[\"q\"]"),
    ] {
        let src = |value: &str, body: &str| format!("{header}val y: AnyVal = {value}\nval a: ({ty})[] = [{good}]\n{body}\n");
        for body in ["print(append(a, y))", "print(a.append(y))", "print(prepend(a, y))", "print(add(a, y))", "print(opt(a, y))"] {
            // `AnyVal` is refused where a list or `Null` is expected.
            if ty == "Int32[]" && body.contains("opt") {
                continue;
            }
            let err = run_expect_err(&src(bad, body));
            assert!(err.contains("Runtime error: an AnyVal value used as"), "{ty} {bad} {body}\n{err}");
            run(&src(good, body));
        }
        if ty != "Int32[]" {
            run(&src(bad, "print(a.indexOf(y))"));
        }
    }
    let record = "type R = { \"n\": Int32 }\nval pick = <T>(a: T, b: T): T => b\nval y: AnyVal = { \"n\": \"q\" }\nval g: R = { \"n\": 1 }\nval s: R = pick(g, y)\n";
    let err = run_expect_err(record);
    assert!(err.contains("got AnyVal"), "{err}");
}

// A comparison takes an `AnyVal` as it is: a value of another shape is not found, not a fault.
#[test]
fn test_a_comparison_takes_an_anyval_without_converting_it() {
    let header = r#"import { print } from "std/io"
import { indexOf } from "std/array"
import { test, suite, run, expect, toBe } from "std/test"
type R = { "n": Int32 }
type S = { "k": "c", "r": Int32 } | { "k": "r", "w": Int32 }
"#;
    for (ty, items, held, others) in [
        ("Int32[]", "[[1], [2]]", "[2]", ["[\"a\"]", "[2, 3]"]),
        ("[Int32, String]", "[[1, \"a\"], [2, \"b\"]]", "[2, \"b\"]", ["[\"a\", 1]", "[2]"]),
        ("R", "[{ \"n\": 1 }, { \"n\": 2 }]", "{ \"n\": 2 }", ["{ \"n\": \"a\" }", "5"]),
        ("S", "[{ \"k\": \"c\", \"r\": 1 }, { \"k\": \"r\", \"w\": 2 }]", "{ \"k\": \"r\", \"w\": 2 }", ["{ \"k\": \"c\", \"r\": \"z\" }", "[1]"]),
        ("R[]", "[[{ \"n\": 1 }], [{ \"n\": 2 }]]", "[{ \"n\": 2 }]", ["[{ \"n\": \"a\" }]", "[\"a\"]"]),
        ("{ String: Int32 }", "[{ \"x\": 1 }, { \"x\": 2 }]", "{ \"x\": 2 }", ["{ \"x\": \"q\" }", "5"]),
    ] {
        let src = |value: &str| {
            format!("{header}val y: AnyVal = {value}\nval a: ({ty})[] = {items}\nval g: {ty} = a[1]\nprint(a.indexOf(y))\nrun(suite(\"s\", [test(\"t\", () => [expect(g).toBe(y)])]))\n")
        };
        for (value, index, passed) in [(held, "1", 1), (others[0], "-1", 0), (others[1], "-1", 0)] {
            // A failed test ends the program with an error.
            let out = if passed == 1 { run(&src(value)).join("\n") } else { run_expect_err(&src(value)) };
            assert!(out.lines().any(|l| l == index), "{ty} {value}\n{out}");
            assert!(out.contains(&format!("\"passed\":{passed}")) && !out.contains("fault"), "{ty} {value}\n{out}");
        }
    }
    // A function handed to the search takes the value as its `T`, so it is checked.
    let err = run_expect_err("import { print } from \"std/io\"\nimport { lowerBound } from \"std/array\"\nval y: AnyVal = 5\nval a = [\"q\", \"r\"]\nprint(lowerBound(a, y, (p, q) => if p == q then 0 else 1))\n");
    assert!(err.contains("Runtime error: an AnyVal value used as String"), "{err}");
}

// A typed list fixes `T`, so the error is about the `AnyVal` argument, not the list.
#[test]
fn test_an_anyval_record_argument_is_reported_where_it_is_passed() {
    let header = r#"import { push, set, append } from "std/array"
type R = { "n": Int32 }
val any = (v: AnyVal): AnyVal => v
val put = <T>(xs: T[], x: T): Null => push(xs, x)
val rput = <T>(x: T, xs: T[]): Null => push(xs, x)
val both = <T>(xs: T[], a: T, b: T): Null => push(xs, a)
val mput = <T>(m: { String: T }, k: String, v: T): Null => m[k] = v
val rec: AnyVal = { "n": 1 }
val rs: R[] = []
val m: { String: R } = {}
"#;
    for (call, argument, column) in [
        ("put(rs, rec)", 2, 9),
        ("rs.put(rec)", 2, 8),
        ("rs.push(any({ \"n\": 1 }))", 2, 12),
        ("push(rs, rec)", 2, 10),
        ("set(rs, 0, rec)", 3, 12),
        ("val x = append(rs, rec)", 2, 20),
        ("rput(rec, rs)", 1, 6),
        ("both(rs, rec, rec)", 2, 10),
        ("mput(m, \"k\", rec)", 3, 14),
    ] {
        let err = run_expect_err(&format!("{header}{call}\n"));
        assert!(err.contains(&format!("Argument {argument} has type AnyVal, expected R")), "{call}\n{err}");
        assert!(err.contains("an `AnyVal` value is not converted to `R` implicitly") && err.contains("R.fromJson(v)"), "{call}\n{err}");
        assert!(err.contains(&format!(".lin:11:{column} ")), "{call}\n{err}");
    }
}

// A list that was a `String[]` is not walked again; one that was wider still is.
#[test]
fn test_a_list_held_as_anyval_is_accepted_as_strings_only_when_it_holds_strings() {
    let src = |ty: &str, items: &str| {
        format!(
            "import {{ print }} from \"std/io\"\nimport {{ length }} from \"std/array\"\nval typed: ({ty})[] = {items}\nval held: AnyVal = typed\nval count = (xs: String[]) => length(xs)\nprint(count(held))\nprint(count(held))\n"
        )
    };
    assert_eq!(run(&src("String", "[\"a\", \"b\"]")), vec!["2", "2"]);
    for (ty, items) in [("String | Int32", "[\"a\", 1]"), ("String | Null", "[\"a\", null]"), ("AnyVal", "[\"a\", 1]")] {
        let err = run_expect_err(&src(ty, items));
        assert!(err.contains("an AnyVal value used as"), "{ty}: {err}");
    }
}

/// A `filter` of a record list keeps the list's own records, however the list is stored.
#[test]
fn test_record_filter_keeps_the_lists_own_records() {
    let json_path = scratch("record_filter_identity.json");
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { writeFile, readJson } from "std/fs"
import { filter, for } from "std/iter"
import { push, length } from "std/array"
type R = { "a": Int32 }
type S = { "k": "s", "a": Int32 }
type T = { "k": "t", "b": Int32 }
type U = S | T
val check = (xs: R[], min: Int32): Null =>
  val kept = xs.filter(x => x["a"] > min)
  kept[0]["a"] = kept[0]["a"] + 100
  print(toString(xs))
  print(toString(kept))
  val all = xs.filter(x =>
    x["a"] = x["a"] + 1
    return x["a"] > 0
  )
  all[1]["a"] = all[1]["a"] + 1000
  print(toString(xs))
  print(toString(all))
val union = (xs: U[], min: Int32): Null =>
  val kept = xs.filter(u => match u["k"]
    is "s" => u["a"] > min
    else => true
  )
  print(toString(kept))
writeFile("JSONPATH", "{\"r\": [[{\"a\": 1, \"b\": 5}, {\"a\": 4}, {\"a\": 2}]]}")
val doc: AnyVal = readJson("JSONPATH")
val rows: AnyVal = doc["r"]
val recordRow = (v: AnyVal): R[] =>
  val kept: R[][] = []
  val view: AnyVal = kept
  push(view, v[0])
  return kept[0]
check(recordRow(rows), 1)
check([{ "a": 1 }, { "a": 4 }, { "a": 2 }], 1)
var built: R[] = []
push(built, { "a": 1 })
push(built, { "a": 4 })
push(built, { "a": 2 })
check(built, 1)
union([{ "k": "s", "a": 1 }, { "k": "t", "b": 2 }, { "k": "s", "a": 9 }], 3)
"#
    .replace("JSONPATH", &json_path.display().to_string());
    let lists = [
        r#"[{"a": 1}, {"a": 104}, {"a": 2}]"#,
        r#"[{"a": 104}, {"a": 2}]"#,
        r#"[{"a": 2}, {"a": 1105}, {"a": 3}]"#,
        r#"[{"a": 2}, {"a": 1105}, {"a": 3}]"#,
    ];
    let mut want = lists.repeat(3);
    want.push(r#"[{"k": "t", "b": 2}, {"k": "s", "a": 9}]"#);
    assert_eq!(run_rc_strict(&src), want);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_record_filter_splices_a_literal_predicate() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { filter, range, map } from "std/iter"
import { length } from "std/array"
type R = { "a": Int32 }
val keptCount = (xs: R[], min: Int32): Int32 => length(xs.filter(x => x["a"] > min))
val rows: R[] = range(0, 10).map(i => { "a": i })
print(toString(keptCount(rows, 2) + keptCount(rows, 5)))
"#,
    );
    let body: Vec<&str> = ir
        .lines()
        .skip_while(|l| !(l.starts_with("define") && l.contains("@keptCount(")))
        .take_while(|l| *l != "}")
        .collect();
    assert!(!body.is_empty(), "keptCount was not found:\n{ir}");
    assert!(!body.iter().any(|l| l.contains("@\"filter$")), "the record filter was not spliced:\n{}", body.join("\n"));
}

/// A `find` leaves the later searches of the same number list reading it directly.
#[test]
fn test_search_after_find_does_not_test_the_element_tag_per_element() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, some, every, find } from "std/iter"
val both = (xs: Int32[], k: Int32): Int32 =>
  val found = xs.find(x => x > k)
  val a = if xs.some(x => x > 9000) then 1 else 0
  val b = if xs.every(x => x >= 0) then 1 else 0
  val c = match found
    is Null => 0
    else => found
  return a + b * 2 + c * 4
val nums: Int32[] = range(0, 100).map(i => i)
print(toString(both(nums, 5)))
"#;
    assert_eq!(run(src), ["26"]);
    let ir = build_ir(src);
    let mut block = "";
    for line in ir.lines() {
        if let Some((label, _)) = line.split_once(':').filter(|_| !line.starts_with(' ')) {
            block = label;
        }
        if block.starts_with("some_body") || block.starts_with("every_body") {
            assert!(!line.contains("switch i8 %tup_tag"), "{block} tests the element tag:\n{ir}");
        }
    }
}

/// `some`, `every` and `find` over a number list test whole blocks first: the answer must not depend
/// on where in a block the deciding element is.
#[test]
fn test_block_search_agrees_with_a_loop_at_every_position() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, some, every, find, for } from "std/iter"
import { toUInt8 } from "std/number"
val check = (xs: Int32[], k: Int32): Int32 =>
  val any = if xs.some(x => x == k) then 1 else 0
  val all = if xs.every(x => x != k) then 1 else 0
  val hit = match xs.find(x => x >= k)
    is Null => -1
    else => 1
  val seat = match xs.find((x, i) => i == k)
    is Null => -2
    else => 7
  var wrong = 0
  var seen = false
  xs.for(x => if x == k then seen = true else null)
  if (any == 1) != seen then wrong = wrong + 1 else null
  if (all == 1) == seen then wrong = wrong + 1 else null
  if (hit == 1) != (k < length(xs)) then wrong = wrong + 1 else null
  if (seat == 7) != (k < length(xs)) then wrong = wrong + 1 else null
  return wrong
var wrong = 0
[0, 1, 63, 64, 65, 127, 128, 129, 200].for(n =>
  val xs: Int32[] = range(0, n).map(i => i)
  range(0, n + 2).for(k => wrong = wrong + check(xs, k))
)
print(toString(wrong))
val floats: Float64[] = range(0, 200).map(i => if i == 150 then 0.0 / 0.0 else i * 1.0)
print(toString(floats.some(x => x != x)))
print(toString(floats.every(x => x == x)))
print(toString(floats.find(x => x > 148.5)))
print(toString(floats.find(x => x != x)))
val bytes: UInt8[] = range(0, 200).map(i => i.toUInt8())
print(toString(bytes.some(x => x == 199)))
print(toString(bytes.every(x => x < 199)))
"#
    .replace("length(xs)", "n")
    .replace("val check = (xs: Int32[], k: Int32): Int32 =>", "val check = (xs: Int32[], k: Int32, n: Int32): Int32 =>")
    .replace("check(xs, k)", "check(xs, k, n)");
    assert_eq!(run(&src), ["0", "true", "false", "149.0", "NaN", "true", "false"]);
}

#[test]
fn test_search_over_a_number_list_vectorises() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, some } from "std/iter"
val missing = (xs: Int32[], k: Int32): Boolean => xs.some(x => x == k)
val nums: Int32[] = range(0, 5000).map(i => i)
print(toString(missing(nums, -1)))
"#;
    let path = scratch("block_search.lin");
    let bin = scratch("block_search_bin");
    fs::write(&path, src).unwrap();
    let out = lin_cmd()
        .args(["build", path.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env_remove("LIN_NO_OPT")
        .env_remove("LIN_SANITIZE")
        .output()
        .expect("failed to invoke lin binary");
    let _ = fs::remove_file(&bin);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ir = fs::read_to_string(bin.with_extension("ll")).expect("LLVM IR .ll not emitted");
    assert!(ir.contains("skip_header"), "no block loop:\n{ir}");
    assert!(ir.lines().any(|l| l.contains("icmp eq <")), "the block loop was not vectorised:\n{ir}");
}

const WINDOWED_MAP_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, sliding, for } from "std/iter"
import { chunk, sum, length, push } from "std/array"
val same = (xs: Int32[], n: Int32): Boolean =>
  val windows = xs.sliding(n)
  val pieces = xs.chunk(n)
  val a = xs.sliding(n).map(w => w.sum() * 31 + w[0] + w.length())
  val b = windows.map(w => w.sum() * 31 + w[0] + w.length())
  val c = xs.chunk(n).map((w, i) => w.sum() * 31 + w[w.length() - 1] + i)
  val d = pieces.map((w, i) => w.sum() * 31 + w[w.length() - 1] + i)
  val e = xs.chunk(n).map(w => "${w[0]}:${w.length()}")
  val f = pieces.map(w => "${w[0]}:${w.length()}")
  return toString(a) == toString(b) && toString(c) == toString(d) && toString(e) == toString(f)
var wrong = 0
[0, 1, 7, 8, 9, 64, 65].for(len =>
  val xs: Int32[] = range(0, len).map(i => i * 3 + 1)
  [-1, 0, 1, 2, 7, 8, 9, 100].for(n => if same(xs, n) then null else wrong = wrong + 1)
)
print(toString(wrong))
val floats: Float64[] = [1.5, 2.5, 3.5, 4.5, 5.5]
print(toString(floats.chunk(2).map(w => w.sum())))
print(toString(floats.sliding(3).map(w => w[2] - w[0])))
var kept: Int32[][] = []
val nums: Int32[] = [1, 2, 3, 4, 5]
val lengths = nums.sliding(2).map(w =>
  push(kept, w)
  return w.length()
)
print(toString(kept))
val grown: Int32[] = [1, 2, 3]
val seen = grown.chunk(2).map(w =>
  push(grown, w[0])
  return w.sum()
)
print(toString(seen))
var tagged: Int32[][] = []
val view: AnyVal = tagged
push(view, [5, 6, 7, 8])
print(toString(tagged[0].chunk(3).map(w => w.sum())))
"#;

/// `map` straight over `sliding` or `chunk` refills one window when the callback only reads it.
#[test]
fn test_map_over_windows_reads_what_a_list_of_windows_holds() {
    let want = [
        "0",
        "[4.0, 8.0, 5.5]",
        "[2.0, 2.0, 2.0]",
        "[[1, 2], [2, 3], [3, 4], [4, 5]]",
        "[3, 3]",
        "[18, 8]",
    ];
    assert_eq!(run_rc_strict(WINDOWED_MAP_SRC), want);
    if let Some(out) = run_asan_case(WINDOWED_MAP_SRC, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_map_over_windows_builds_no_list_of_windows() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, sliding } from "std/iter"
import { sum } from "std/array"
val sums = (xs: Int32[]): Int32 => xs.sliding(4).map(w => w[0] + w[3]).sum()
val nums: Int32[] = range(0, 10).map(i => i)
print(toString(sums(nums)))
"#,
    );
    let body: Vec<&str> = ir
        .lines()
        .skip_while(|l| !(l.starts_with("define") && l.contains("@sums(")))
        .take_while(|l| *l != "}")
        .collect();
    assert!(!body.is_empty(), "sums was not found:\n{ir}");
    assert!(!body.iter().any(|l| l.contains("@\"sliding$")), "the windows were built:\n{}", body.join("\n"));
}

const JOINED_RANGES_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, take, drop, concat, for } from "std/iter"
import { reverse, slice, length, push } from "std/array"
val same = (xs: Int32[], ys: Int32[], n: Int32, m: Int32): Boolean =>
  val a = xs.drop(n)
  val b = ys.take(m)
  val c = xs.slice(n, m)
  val d = ys.slice(m)
  val joined = concat(a, b)
  return toString(concat(xs.drop(n), ys.take(m))) == toString(joined)
    && toString(concat(xs.drop(n), ys.take(m)).reverse()) == toString(joined.reverse())
    && toString(concat(xs.slice(n, m), ys.slice(m))) == toString(concat(c, d))
    && toString(concat(xs.take(n), ys)) == toString(concat([a, xs.take(n)][1], ys))
    && toString(xs.slice(n, m).reverse()) == toString(c.reverse())
    && toString(xs.drop(n).reverse()) == toString(a.reverse())
    && toString(concat(xs, ys).reverse()) == toString([concat(xs, ys)][0].reverse())
var wrong = 0
val bounds: Int32[] = [-9, -2, -1, 0, 1, 2, 4, 5, 6, 99]
[0, 1, 5].for(len =>
  val xs: Int32[] = range(0, len).map(i => i + 1)
  val ys: Int32[] = range(0, 3).map(i => i + 100)
  bounds.for(n => bounds.for(m => if same(xs, ys, n, m) then null else wrong = wrong + 1))
)
print(toString(wrong))
val floats: Float64[] = [1.5, 2.5, 3.5]
print(toString(concat(floats.drop(1), floats.take(1)).reverse()))
val words = ["a${1}", "b${2}", "c${3}"]
val turned = concat(words.drop(1), words.take(1))
print(toString(turned.reverse()))
push(words, "d")
push(turned, "e")
print(toString([words, turned]))
var tagged: Int32[][] = []
val view: AnyVal = tagged
push(view, [5, 6, 7, 8])
val stored = tagged[0]
val back = concat(stored.drop(2), stored.take(2)).reverse()
push(stored, 9)
print(toString([stored, back]))
val nums: Int32[] = [1, 2, 3]
val whole = concat(nums.take(3), nums.drop(3))
push(nums, 4)
push(whole, 5)
print(toString([nums, whole]))
var acc: Int32[] = []
range(0, 4).for(i => acc = concat(acc, nums.take(i)))
print(toString(acc))
"#;

/// `concat` and `reverse` over `take`, `drop` and `slice` copy their ranges into one list.
#[test]
fn test_joined_ranges_read_what_separate_lists_hold() {
    let want = [
        "0",
        "[1.5, 3.5, 2.5]",
        "[\"a1\", \"c3\", \"b2\"]",
        "[[\"a1\", \"b2\", \"c3\", \"d\"], [\"b2\", \"c3\", \"a1\", \"e\"]]",
        "[[5, 6, 7, 8, 9], [6, 5, 8, 7]]",
        "[[1, 2, 3, 4], [1, 2, 3, 5]]",
        "[1, 1, 2, 1, 2, 3]",
    ];
    assert_eq!(run_rc_strict(JOINED_RANGES_SRC), want);
    if let Some(out) = run_asan_case(JOINED_RANGES_SRC, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_joined_ranges_build_no_part_lists() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, take, drop, concat } from "std/iter"
import { reverse } from "std/array"
val rotate = (xs: Int32[], c: Int32): Int32[] => concat(xs.drop(c), xs.take(c)).reverse()
val nums: Int32[] = range(0, 10).map(i => i)
print(toString(rotate(nums, 3)))
"#,
    );
    let body: Vec<&str> = ir
        .lines()
        .skip_while(|l| !(l.starts_with("define") && l.contains("@rotate(")))
        .take_while(|l| *l != "}")
        .collect();
    assert!(body.iter().any(|l| l.contains("@lin_list_joined(")), "not joined:\n{}", body.join("\n"));
    for part in ["take$", "drop$", "lin_array_concat", "lin_list_reversed", "reverse$"] {
        assert!(!body.iter().any(|l| l.contains(part)), "{part} remains:\n{}", body.join("\n"));
    }
}

const INDEX_OF_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, for, reduce } from "std/iter"
import { toFloat64 } from "std/number"
import { indexOf, push } from "std/array"
import { length } from "std/array"
val slow = (xs: Int32[], t: Int32, from: Int32): Int32 =>
  val start = if from < 0 then xs.length() + from else from
  return range(0, xs.length()).reduce(-1, (found, i) => if found == -1 && i >= start && xs[i] == t then i else found)
var wrong = 0
[0, 1, 63, 64, 65, 128, 200].for(len =>
  val xs: Int32[] = range(0, len).map(i => i % 150)
  [-1000, -130, -65, -1, 0, 1, 63, 64, 65, 127, 199, 1000].for(from =>
    [0, 1, 62, 63, 64, 127, 149, 150].for(t =>
      if xs.indexOf(t, from) == slow(xs, t, from) then null else wrong = wrong + 1
    )
    if xs.indexOf(64) == slow(xs, 64, 0) then null else wrong = wrong + 1
  )
)
print(toString(wrong))
var floats: Float64[] = range(0, 100).map(i => i.toFloat64())
val zero = 0.0
floats[70] = zero / zero
floats[80] = -0.0
print(toString([floats.indexOf(floats[70]), floats.indexOf(0.0, 1), floats.indexOf(99.0)]))
var tagged: Int32[][] = []
val view: AnyVal = tagged
push(view, [5, 6, 7, 8])
print(toString([tagged[0].indexOf(7), tagged[0].indexOf(5, 1), tagged[0].indexOf(8, -1)]))
"#;

/// `indexOf` over a list of numbers skips whole blocks which do not hold the value.
#[test]
fn test_index_of_numbers_matches_a_scan() {
    let want = ["0", "[-1, 80, 99]", "[2, -1, 3]"];
    assert_eq!(run_rc_strict(INDEX_OF_SRC), want);
    if let Some(out) = run_asan_case(INDEX_OF_SRC, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_index_of_numbers_searches_in_blocks() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map } from "std/iter"
import { indexOf } from "std/array"
val find = (xs: Int32[], t: Int32): Int32 => xs.indexOf(t)
val nums: Int32[] = range(0, 10).map(i => i)
print(toString(find(nums, 3)))
"#,
    );
    let body: Vec<&str> = ir
        .lines()
        .skip_while(|l| !(l.starts_with("define") && l.contains("@find(")))
        .take_while(|l| *l != "}")
        .collect();
    assert!(body.iter().any(|l| l.starts_with("skip_body")), "no block search:\n{}", body.join("\n"));
}

// A `String[]` is sorted by the compiler over a snapshot, so a comparator that writes to the list
// being sorted does not change what is compared or returned.
#[test]
fn test_sorting_strings_reads_a_snapshot_of_the_list() {
    let out = run(r#"
import { print } from "std/io"
import { range, map } from "std/iter"
import { sort, push } from "std/array"
import { join } from "std/string"

val order = (a: String, b: String): Int32 => if a < b then -1 else if a > b then 1 else 0
val generic = <T>(xs: T[], cmp: (T, T) => Int32): T[] => xs.sort(cmp)

val run = (flip: Int32): Null =>
  val words = range(0, 6).map(i => "w${(i * 5) % 6}")
  val none: String[] = []
  val sorted = words.sort((a, b) =>
    words[0] = "changed${a}"
    push(words, "${b}")
    return flip * order(a, b)
  )
  print(sorted.join(" "))
  print("${none.sort(order)} ${["x"].sort(order)}")
  print(generic(sorted, order).join(" "))
  print(generic(["b", "c", "a"], (a, b) => order(b, a)).join(" "))

run(-1)
"#);
    assert_eq!(out, vec!["w5 w4 w3 w2 w1 w0", "[] [\"x\"]", "w0 w1 w2 w3 w4 w5", "c b a"]);
}

#[test]
fn test_a_library_function_reads_an_anyval_of_another_kind_as_before() {
    let output = run(r#"import { print } from "std/io"
import { concat } from "std/iter"
import { keys, values, entries } from "std/object"
val any = (v: AnyVal): AnyVal => v
print(concat(any([3, 1]), any([4])))
print(keys(any(5)))
print(values(any("s")))
print(entries(any([1])))
"#);
    assert_eq!(output, vec!["[3, 1, 4]", "[]", "[]", "[]"]);
}

#[test]
fn test_a_whole_float_anyval_converts_where_a_call_takes_an_integer() {
    let output = run(r#"import { print } from "std/io"
import { push, append, prepend, set } from "std/array"
val any = (v: AnyVal): AnyVal => v
val ints: Int32[] = [1]
ints.push(any(2.0))
val v: AnyVal = 3.0
ints.push(v)
ints.set(0, any(4.0))
print(append(ints, any(5.0)))
print(prepend(ints, any(6.0)))
val bytes: UInt8[] = []
bytes.push(any(255.0))
print(bytes)
val longs: Int64[] = []
longs.push(any(-9223372036854775808.0))
print(longs)
"#);
    assert_eq!(output, vec!["[4, 2, 3, 5]", "[6, 4, 2, 3]", "[255]", "[-9223372036854775808]"]);
}

#[test]
fn test_a_float_anyval_that_is_no_whole_number_in_range_is_a_fault() {
    for (ty, value) in [
        ("Int32", "2.5"),
        ("Int32", "0.0 / 0.0"),
        ("Int32", "1.0 / 0.0"),
        ("Int32", "2147483648.0"),
        ("UInt8", "300.0"),
        ("UInt32", "-1.0"),
        ("Int64", "9223372036854775808.0"),
        ("UInt64", "18446744073709551616.0"),
    ] {
        let err = run_expect_err(&format!(
            "import {{ push }} from \"std/array\"\nval any = (v: AnyVal): AnyVal => v\nval a: {ty}[] = []\na.push(any({value}))\n"
        ));
        assert!(err.contains(&format!("an AnyVal value used as {ty} is Float64")), "{ty} {value}: {err}");
    }
    let err = run_expect_err("val v: AnyVal = 2.0\nval a: Int32[] = [1]\na[0] = v\n");
    assert!(err.contains("an AnyVal value used as Int32 is Float64"), "{err}");
}

#[test]
fn test_a_call_result_that_is_only_read_is_not_converted() {
    let output = run(r#"import { print } from "std/io"
import { indexOf } from "std/array"
import { keys, entries } from "std/object"
val any = (v: AnyVal): AnyVal => v
print(indexOf([[1], [2]], any("s")))
print(indexOf([[1], [2]], any([2])))
print(keys(any(5)))
print(entries(any("s")))
"#);
    assert_eq!(output, vec!["-1", "1", "[]", "[]"]);
}

#[test]
fn test_the_keys_an_anyval_call_result_gives_omit_and_pick_are_checked() {
    let output = run(r#"import { print } from "std/io"
import { omit, pick } from "std/object"
val any = (v: AnyVal): AnyVal => v
val m: { String: Int32 } = { "a": 1, "b": 2 }
val names: String[] = ["a"]
val none: Int32[] = []
print([omit(m, any(names)), pick(m, any(["a"])), omit(m, any(none))])
"#);
    assert_eq!(output, vec!["[{\"b\": 2}, {\"a\": 1}, {\"a\": 1, \"b\": 2}]"]);
    for (ty, value) in [
        ("Int32[]", "[1, 2]"),
        ("UInt8[]", "[1u8]"),
        ("Float64[]", "[1.5]"),
        ("Boolean[]", "[true]"),
        ("{ \"a\": Int32 }[]", "[{ \"a\": 1 }]"),
        ("Int32[][]", "[[1]]"),
        ("Null[]", "[null]"),
        ("AnyVal", "[\"a\", 1]"),
    ] {
        for call in ["omit", "pick"] {
            let err = run_expect_err(&format!(
                "import {{ {call} }} from \"std/object\"\nval any = (v: AnyVal): AnyVal => v\nval m: {{ String: Int32 }} = {{ \"a\": 1 }}\nval ks: {ty} = {value}\nval x = {call}(m, any(ks))\n"
            ));
            assert!(err.contains("an AnyVal value used as String[] is wrong"), "{call} {ty}: {err}");
        }
    }
}

#[test]
fn test_an_anyval_refused_for_a_map_parameter_says_how_to_pass_it() {
    let err = run_expect_err(
        "import { get } from \"std/object\"\nval v: AnyVal = 1\nval x = get(v, \"a\")\n",
    );
    assert!(err.contains("declare `type T = { String: AnyVal }`"), "{err}");
    let output = run(r#"import { print } from "std/io"
import { get, merge } from "std/object"
import { fromJson } from "std/json"
type T = { String: AnyVal }
val v: AnyVal = { "a": 1 }
if v is T then
  print(get(v, "a"))
val u = T.fromJson(v)
if u is T then
  print(merge(u, u))
"#);
    assert_eq!(output, vec!["1", "{\"a\": 1}"]);
}

#[test]
fn test_concat_of_an_anyval_that_is_no_list_is_a_fault() {
    let output = run(r#"import { print } from "std/io"
import { concat } from "std/iter"
val any = (v: AnyVal): AnyVal => v
print(concat(any([3, 1]), any(null)))
print([1, 2].concat(any(["a"])))
"#);
    assert_eq!(output, vec!["[3, 1]", "[1, 2, \"a\"]"]);
    for value in ["5", "2.5", "\"s\"", "true", "{ \"a\": 1 }"] {
        for call in ["concat(v, [4])", "concat([4], v)"] {
            let err = run_expect_err(&format!(
                "import {{ concat }} from \"std/iter\"\nval v: AnyVal = {value}\nval x = {call}\n"
            ));
            assert!(err.contains("an AnyVal value used as"), "{value} {call}: {err}");
        }
    }
}

/// A record `filter` inside a chain hands on the list's own records, however the list is stored.
#[test]
fn test_record_filter_fuses_into_a_chain() {
    let json_path = scratch("record_filter_chain.json");
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { writeFile, readJson } from "std/fs"
import { filter, for, map, reduce, flatMap, range } from "std/iter"
import { push, length, sum, zip } from "std/array"
type R = { "a": Int32 }
type N = { "name": String, "a": Int32, "tags": String[] }
type S = { "k": "s", "a": Int32 }
type T = { "k": "t", "b": Int32 }
type U = S | T
val check = (xs: R[], min: Int32): Null =>
  val out: R[] = []
  print(toString(xs.filter(x => x["a"] > min).map(x => x["a"] * 2).sum()))
  print(toString(xs.filter(x => x["a"] > min).map((x, i) => x["a"] * 100 + i).map(v => v + 1)))
  print(toString(xs.filter(x => x["a"] > min).filter((x, i) => i > 0).map((x, i) => x["a"] + i).sum()))
  print(toString(xs.filter(x => x["a"] > min).reduce(0, (s, x, i) => s + x["a"] * (i + 1))))
  print(toString(xs.filter(x => x["a"] > min).flatMap(x => [x["a"], x["a"]]).sum()))
  print(toString(zip(xs, xs).filter(p => p[0]["a"] > min).map(p => p[1]["a"]).sum()))
  xs.filter(x => x["a"] > min).for(x =>
    x["a"] = x["a"] + 10
    push(out, x)
  )
  val m = xs.filter(x =>
    x["a"] = x["a"] + 1
    return x["a"] > min
  ).map(x =>
    x["a"] = x["a"] + 100
    push(out, x)
    return x["a"]
  )
  out[0]["a"] = out[0]["a"] + 1000
  print(toString(m))
  print(toString(xs))
  print(toString(out))
val heap = (xs: N[]): Null =>
  print(toString(xs.filter(x => x["a"] > 1).map(x => length(x["name"])).sum()))
  print(toString(xs.filter(x => x["a"] > 1).reduce(0, (s, x) => s + length(x["tags"]))))
  print(toString(xs.filter(x => x["a"] > 1).filter(x => length(x["name"]) > 0).map(x => x["a"]).sum()))
  val kept: String[] = []
  xs.filter(x => x["a"] > 1).for(x => push(kept, x["name"]))
  print(toString(kept))
val union = (xs: U[], min: Int32): Null =>
  print(toString(xs.filter(u => match u["k"]
    is "s" => u["a"] > min
    else => true
  ).map(u => u["k"])))
writeFile("JSONPATH", "{\"r\": [[{\"a\": 1, \"b\": 5}, {\"a\": 4}, {\"a\": 2}], [{\"name\": \"ab\", \"a\": 3, \"tags\": [\"x\"], \"z\": 1}, {\"name\": \"c\", \"a\": 1, \"tags\": []}]]}")
val doc: AnyVal = readJson("JSONPATH")
val rows: AnyVal = doc["r"]
val recordRow = (v: AnyVal): R[] =>
  val kept: R[][] = []
  val view: AnyVal = kept
  push(view, v)
  return kept[0]
val namedRow = (v: AnyVal): N[] =>
  val kept: N[][] = []
  val view: AnyVal = kept
  push(view, v)
  return kept[0]
range(0, 2).for(_ =>
  check(recordRow(rows[0]), 1)
  check([{ "a": 1 }, { "a": 4 }, { "a": 2 }], 1)
  heap(namedRow(rows[1]))
  heap([{ "name": "ab${1}", "a": 3, "tags": ["x${2}"] }, { "name": "c", "a": 1, "tags": [] }])
  union([{ "k": "s", "a": 1 }, { "k": "t", "b": 2 }, { "k": "s", "a": 9 }], 3)
)
"#
    .replace("JSONPATH", &json_path.display().to_string());
    let want = [
        r#"12"#,
        r#"[401, 202]"#,
        r#"2"#,
        r#"8"#,
        r#"12"#,
        r#"6"#,
        r#"[102, 115, 113]"#,
        r#"[{"a": 102}, {"a": 1115}, {"a": 113}]"#,
        r#"[{"a": 1115}, {"a": 113}, {"a": 102}, {"a": 1115}, {"a": 113}]"#,
        r#"12"#,
        r#"[401, 202]"#,
        r#"2"#,
        r#"8"#,
        r#"12"#,
        r#"6"#,
        r#"[102, 115, 113]"#,
        r#"[{"a": 102}, {"a": 1115}, {"a": 113}]"#,
        r#"[{"a": 1115}, {"a": 113}, {"a": 102}, {"a": 1115}, {"a": 113}]"#,
        r#"2"#,
        r#"1"#,
        r#"3"#,
        r#"["ab"]"#,
        r#"3"#,
        r#"1"#,
        r#"3"#,
        r#"["ab1"]"#,
        r#"["t", "s"]"#,
        r#"2456"#,
        r#"[111501, 11302]"#,
        r#"113"#,
        r#"1341"#,
        r#"2456"#,
        r#"1228"#,
        r#"[102, 1226, 224]"#,
        r#"[{"a": 102}, {"a": 2226}, {"a": 224}]"#,
        r#"[{"a": 2226}, {"a": 224}, {"a": 102}, {"a": 2226}, {"a": 224}]"#,
        r#"12"#,
        r#"[401, 202]"#,
        r#"2"#,
        r#"8"#,
        r#"12"#,
        r#"6"#,
        r#"[102, 115, 113]"#,
        r#"[{"a": 102}, {"a": 1115}, {"a": 113}]"#,
        r#"[{"a": 1115}, {"a": 113}, {"a": 102}, {"a": 1115}, {"a": 113}]"#,
        r#"2"#,
        r#"1"#,
        r#"3"#,
        r#"["ab"]"#,
        r#"3"#,
        r#"1"#,
        r#"3"#,
        r#"["ab1"]"#,
        r#"["t", "s"]"#,
    ];
    assert_eq!(run_rc_strict(&src), want);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_record_filter_in_a_chain_builds_no_list() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { filter, range, map } from "std/iter"
import { sum } from "std/array"
type R = { "a": Int32 }
val total = (xs: R[], min: Int32): Int32 => xs.filter(x => x["a"] > min).map(x => x["a"] * 2).sum()
val rows: R[] = range(0, 10).map(i => { "a": i })
print(toString(total(rows, 2) + total(rows, 5)))
"#,
    );
    let body: Vec<&str> = ir
        .lines()
        .skip_while(|l| !(l.starts_with("define") && l.contains("@total(")))
        .take_while(|l| *l != "}")
        .collect();
    assert!(!body.is_empty(), "total was not found:\n{ir}");
    let builds = |l: &&str| l.contains("filter$") || l.contains("_push") || l.contains("lin_box_record");
    assert!(!body.iter().any(builds), "the filtered list was built:\n{}", body.join("\n"));
}

/// The filter of a chain finishes before the next step wherever a callback could tell (#1138).
#[test]
fn test_record_filter_in_a_chain_finishes_before_the_next_step() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { filter, map, reduce, for } from "std/iter"
import { push, sum, length } from "std/array"
type R = { "a": Int32 }
val run = (xs: R[], ys: R[]): Null =>
  print(toString(xs.filter(x =>
    print("keep? ${x["a"]}")
    return x["a"] > 1
  ).map(x =>
    print("map ${x["a"]}")
    return x["a"]
  ).sum()))
  print(toString(xs.filter(x => x["a"] > xs[0]["a"]).map(x =>
    xs[0]["a"] = xs[0]["a"] + 100
    return x["a"]
  )))
  print(toString(xs.filter(x => ys[1]["a"] > 0).map(x =>
    ys[1]["a"] = 0
    return x["a"]
  )))
  print(toString(xs.filter(x => x["a"] > 0).map(x =>
    push(xs, { "a": 7 })
    return x["a"]
  )))
  print(toString(length(xs)))
  xs.filter(x => x["a"] > length(ys) - 4).for(x => push(ys, x))
  print(toString(ys))
run([{ "a": 1 }, { "a": 4 }, { "a": 2 }], [{ "a": 1 }, { "a": 4 }, { "a": 2 }])
val same: R[] = [{ "a": 1 }, { "a": 4 }, { "a": 2 }]
run(same, same)
"#;
    let want = [
        r#"keep? 1"#,
        r#"keep? 4"#,
        r#"keep? 2"#,
        r#"map 4"#,
        r#"map 2"#,
        r#"6"#,
        r#"[4, 2]"#,
        r#"[201, 4, 2]"#,
        r#"[201, 4, 2]"#,
        r#"6"#,
        r#"[{"a": 1}, {"a": 0}, {"a": 2}, {"a": 201}, {"a": 4}, {"a": 2}, {"a": 7}, {"a": 7}, {"a": 7}]"#,
        r#"keep? 1"#,
        r#"keep? 4"#,
        r#"keep? 2"#,
        r#"map 4"#,
        r#"map 2"#,
        r#"6"#,
        r#"[4, 2]"#,
        r#"[201, 0, 2]"#,
        r#"[201, 2]"#,
        r#"5"#,
        r#"[{"a": 201}, {"a": 0}, {"a": 2}, {"a": 7}, {"a": 7}, {"a": 201}, {"a": 2}, {"a": 7}, {"a": 7}]"#,
    ];
    assert_eq!(run(src), want);
}

#[test]
fn test_sort_by_a_difference_comparator() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { sort } from "std/array"
import { map } from "std/iter"

type R = { "k": Int32, "s": String }
val MIN: Int32 = -2147483647 - 1
val MAX: Int32 = 2147483647
val xs: Int32[] = [3, -1, 2, 3, 0]
val wide: Int32[] = [MAX, -5, MIN, 7, 0]
val rows: R[] = [{ "k": 2, "s": "a" }, { "k": 1, "s": "b" }, { "k": 2, "s": "c" }]
print(toString(xs.sort((a, b) => a - b)))
print(toString(xs.sort((a, b) => b - a)))
print(toString(xs))
print(toString(wide.sort((a, b) => a - b).map(x => x)) == toString(wide.sort((a, b) => 0 + (a - b))))
val sorted = rows.sort((a, b) => b["k"] - a["k"])
sorted[0]["s"] = "changed"
print(toString(sorted))
print(toString(rows.sort((a, b) => a["k"] - b["k"])))
"#);
    assert_eq!(
        output,
        [
            "[-1, 0, 2, 3, 3]",
            "[3, 3, 2, 0, -1]",
            "[3, -1, 2, 3, 0]",
            "true",
            r#"[{"k": 2, "s": "changed"}, {"k": 2, "s": "c"}, {"k": 1, "s": "b"}]"#,
            r#"[{"k": 1, "s": "b"}, {"k": 2, "s": "changed"}, {"k": 2, "s": "c"}]"#,
        ]
    );
}

#[test]
fn test_flat_map_over_part_of_a_list_keeps_values_and_order() {
    let program = r#"import { print } from "std/io"
import { toString, join } from "std/string"
import { range, map, flatMap, filter, for, take, drop } from "std/iter"
import { push, set, slice, length } from "std/array"
type R = { "id": Int32, "name": String }
val mk = (i: Int32): R => { "id": i, "name": "n${i}" }
val lists = (): Int32[][] => [[1, 2, 3, 4, 5], [6], [], [7, 8, 9]]
val show = (xs: Int32[]): String => xs.map(x => toString(x)).join(",")
val say = (label: String, v: Int32): Int32 =>
  print("${label} ${v}")
  return v
val ranges = (n: Int32, m: Int32) =>
  val ls = lists()
  print("take ${show(ls.flatMap(xs => xs.take(n)))}")
  print("drop ${show(ls.flatMap(xs => xs.drop(n)))}")
  print("slice ${show(ls.flatMap(xs => xs.slice(n, m)))}")
  print("from ${show(ls.flatMap(xs => xs.slice(n)))}")
  print("filter ${show(ls.flatMap(xs => xs.filter(x => x > n)))}")
  print("map ${show(ls.flatMap(xs => xs.map((x, i) => x * 10 + i)))}")
  print("both ${show(ls.flatMap(xs => xs.drop(1).filter(x => x > n).map(x => x * 2)))}")
  print("sliced ${show(ls.flatMap(xs => xs.slice(1, 4).map((x, i) => x * 100 + i)))}")
  print("outer ${show(ls.flatMap((xs, k) => xs.take(k)).map((x, i) => x * 100 + i).filter((x, i) => i % 2 == 0))}")
val effects = () =>
  val ls = lists()
  ls.flatMap(xs => xs.take(2).map(x => say("inner", x))).for(x => print("outer ${x}"))
  print(show(ls.flatMap(xs => xs.filter(x => say("keep", x) > 2)).map(x => say("after", x))))
  print(show(ls.flatMap(xs => xs.take(say("bound", 2))).map(x => say("then", x))))
val writingSource = () =>
  val ls = lists()
  ls.flatMap(xs => xs.take(3)).for(x =>
    if x < 3 then
      set(ls[0], 2, 30)
      push(ls[1], 60)
    print("saw ${x}")
  )
  print(show(ls[1]))
val records = () =>
  val groups: R[][] = range(0, 3).map(g => range(0, 4).map(i => mk(g * 10 + i)))
  val picked: R[] = groups.flatMap(rs => rs.take(2))
  val named = groups.flatMap(rs => rs.drop(2).filter(r => r["id"] > 2)).map(r => r["id"])
  set(groups[0], 0, mk(999))
  print("records ${picked[0]["id"]} ${picked[0]["name"]} ${picked.length()} ${show(named)}")
val writingFromTheCallback = () =>
  val ls = lists()
  print(show(ls.flatMap(xs => xs.take(3).map(x =>
    if xs.length() > 2 then set(xs, 2, 100)
    return x
  ))))
  print(show(ls.flatMap(xs => xs.drop(1).filter(x =>
    if xs.length() > 2 then set(xs, 2, x + 1)
    return x > 1
  ))))
  print(show(ls.flatMap(xs => xs)))
ranges(2, 4)
ranges(-1, -1)
ranges(9, 1)
effects()
writingSource()
records()
writingFromTheCallback()
"#;
    assert_eq!(
        run_rc_strict(program),
        [
            "take 1,2,6,7,8",
            "drop 3,4,5,9",
            "slice 3,4,9",
            "from 3,4,5,9",
            "filter 3,4,5,6,7,8,9",
            "map 10,21,32,43,54,60,70,81,92",
            "both 6,8,10,16,18",
            "sliced 200,301,402,800,901",
            "outer 600,802",
            "take ",
            "drop 1,2,3,4,5,6,7,8,9",
            "slice ",
            "from 5,6,9",
            "filter 1,2,3,4,5,6,7,8,9",
            "map 10,21,32,43,54,60,70,81,92",
            "both 4,6,8,10,16,18",
            "sliced 200,301,402,800,901",
            "outer 600,802",
            "take 1,2,3,4,5,6,7,8,9",
            "drop ",
            "slice ",
            "from ",
            "filter ",
            "map 10,21,32,43,54,60,70,81,92",
            "both ",
            "sliced 200,301,402,800,901",
            "outer 600,802",
            "inner 1",
            "inner 2",
            "inner 6",
            "inner 7",
            "inner 8",
            "outer 1",
            "outer 2",
            "outer 6",
            "outer 7",
            "outer 8",
            "keep 1",
            "keep 2",
            "keep 3",
            "keep 4",
            "keep 5",
            "keep 6",
            "keep 7",
            "keep 8",
            "keep 9",
            "after 3",
            "after 4",
            "after 5",
            "after 6",
            "after 7",
            "after 8",
            "after 9",
            "3,4,5,6,7,8,9",
            "bound 2",
            "bound 2",
            "bound 2",
            "bound 2",
            "then 1",
            "then 2",
            "then 6",
            "then 7",
            "then 8",
            "1,2,6,7,8",
            "saw 1",
            "saw 2",
            "saw 3",
            "saw 6",
            "saw 7",
            "saw 8",
            "saw 9",
            "6,60,60",
            "records 0 n0 6 3,12,13,22,23",
            "1,2,3,6,7,8,9",
            "2,100,4,5,8,100",
            "1,2,6,4,5,6,7,8,101",
        ]
    );
    run_asan_case(program, true, true);
}

#[test]
fn test_flat_map_over_part_of_a_list_builds_no_list_for_it() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, flatMap, filter, find, for, take } from "std/iter"
type R = { "id": Int32 }
val lists: Int32[][] = range(0, 10).map(i => [i, i + 1, i + 2])
val heads = (xs: Int32[][]): Int32[] => xs.flatMap(x => x.take(2))
print(toString(heads(lists)))
"#,
    );
    let body: Vec<&str> = ir
        .lines()
        .skip_while(|l| !(l.starts_with("define") && l.contains("@heads(")))
        .take_while(|l| *l != "}")
        .collect();
    assert!(!body.is_empty(), "@heads was not found:\n{ir}");
    let body = body.join("\n");
    assert!(!body.contains("@lin_list_copy"), "each input still builds its part:\n{body}");
}

#[test]
fn test_find_index_and_find_last_index_with_a_predicate_at_the_call() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, for, range } from "std/iter"
import { push, findIndex, findLastIndex, length } from "std/array"
type R = { "k": Int32, "s": String }

val basic = (): String =>
  val rs: R[] = range(0, 5).map(i => { "k": i % 3, "s": "s${i}" })
  val none: R[] = []
  val anys: AnyVal[] = [1, "a", null, 1]
  val strs = ["a", "b", "a"]
  return "${rs.findIndex(r => r["k"] == 1)} ${rs.findLastIndex(r => r["k"] == 1)} ${rs.findIndex(r => r["s"] == "zz")} ${rs.findLastIndex(r => r["s"] == "zz")} ${none.findIndex(r => r["k"] == 1)} ${none.findLastIndex(r => r["k"] == 1)} ${anys.findIndex(x => x == null)} ${anys.findLastIndex(x => x == 1)} ${strs.findIndex((x, i) => x == "a" && i > 0)} ${strs.findLastIndex((x, i) => i < 2)} ${toString(rs)}"

val calls = (): String =>
  val log: String[] = []
  val xs = [5, 6, 7, 6]
  val a = xs.findIndex((x, i) =>
    push(log, "a${i}")
    return x == 6
  )
  val b = xs.findLastIndex((x, i) =>
    push(log, "b${i}")
    return x == 6
  )
  return "${a} ${b} ${toString(log)}"

val growing = (): String =>
  val xs = [1, 2, 3]
  val a = xs.findIndex(x =>
    if length(xs) < 6 then push(xs, x + 10)
    return x == 11
  )
  val ys = [1, 2, 3]
  val b = ys.findLastIndex(y =>
    if length(ys) < 6 then push(ys, y + 10)
    return y > 10
  )
  return "${a} ${toString(xs)} ${b} ${toString(ys)}"

val early = (): String =>
  val xs = [1, 2, 3, 4]
  val a = xs.findIndex(x =>
    if x < 3 then return false
    return true
  )
  val b = xs.findLastIndex(x =>
    if x > 2 then return false
    return true
  )
  return "${a} ${b}"

val nested = (): String =>
  val rows = [[1, 2], [3], [4, 5]]
  var seen = 0
  val at = rows.findIndex(row => row.findLastIndex(x =>
    seen = seen + 1
    return x == 3
  ) >= 0)
  return "${at} ${seen}"

range(0, 100).for(_ => basic())
print(basic())
print(calls())
print(growing())
print(early())
print(nested())
"#);
    assert_eq!(
        output,
        [
            r#"1 4 -1 -1 -1 -1 2 3 2 1 [{"k": 0, "s": "s0"}, {"k": 1, "s": "s1"}, {"k": 2, "s": "s2"}, {"k": 0, "s": "s3"}, {"k": 1, "s": "s4"}]"#,
            r#"1 3 ["a0", "a1", "b0", "b1", "b2", "b3"]"#,
            r#"-1 [1, 2, 3, 11, 12, 13] -1 [1, 2, 3, 11, 12, 13]"#,
            r#"2 1"#,
            r#"1 3"#,
        ]
    );
}

#[test]
fn test_unique_compares_values_not_their_printed_form() {
    let program = r#"import { print } from "std/io"
import { toString } from "std/string"
import { unique, length } from "std/array"
import { range, map, for } from "std/iter"
type R = { "id": Int32, "tags": String[] }
type P = { "x": Int32 }
range(0, 50).for(k =>
  val lists = [["a,s:b"], ["a", "b"], ["a", "b"], []]
  print(toString(lists.unique()))
  val mixed: (Int32 | Float64 | String | Boolean | Null)[] = [1, 1.0, "1", true, null, 1, null, true, 1.0]
  print(toString(mixed.unique()))
  val floats: Float64[] = [1.5, 2.0, 1.5, -0.0, 0.0]
  print(toString(floats.unique()))
  val flags: Boolean[] = [true, false, true]
  print(toString(flags.unique()))
  val tagged: R[] = [{ "id": 1, "tags": ["a"] }, { "id": 1, "tags": ["a"] }, { "id": 1, "tags": ["b"] }]
  print(toString(tagged.unique().length()))
  val either: (P | String | Int32[])[] = [{ "x": 1 }, "x", { "x": 1 }, [1, 2], [1, 2], { "x": 2 }, "x"]
  print(toString(either.unique().length()))
  val maps: { String: Int32 }[] = [{ "a": 1, "b": 2 }, { "b": 2, "a": 1 }, { "a": 1 }]
  print(toString(maps.unique().length()))
  val many = range(0, 300).map(i => "w${i % 90}")
  print(toString(many.unique().length()))
)
"#;
    let expected = [
        r#"[["a,s:b"], ["a", "b"], []]"#,
        r#"[1, "1", true, null]"#,
        "[1.5, 2.0, -0.0]",
        "[true, false]",
        "2",
        "4",
        "2",
        "90",
    ];
    let output = run_rc_strict(program);
    assert_eq!(output.len(), expected.len() * 50);
    assert_eq!(output[..expected.len()], expected);
    run_asan_case(program, true, true);
}

/// `unique` keeps an element exactly when no earlier kept one is `==` to it.
#[test]
fn test_unique_agrees_with_equality() {
    let program = r#"import { print } from "std/io"
import { toString } from "std/string"
import { unique, length, push } from "std/array"
import { some, for } from "std/iter"
type P = { "w": Float64, "name": String }
val nan = 0.0 / 0.0
val byEquality = <T>(xs: T[]): T[] =>
  val kept: T[] = []
  xs.for(x => if kept.some(y => y == x) then null else push(kept, x))
  return kept
val check = <T>(label: String, xs: T[]) =>
  print("${label} ${toString(xs.unique())} ${toString(xs.unique()) == toString(byEquality(xs))}")
val floats: Float64[] = [nan, 0.0, -0.0, nan, 2.5, 2.5]
check("floats", floats)
val numbers: (Int32 | Float64)[] = [1, 1.0, 2.0, 2, nan, nan]
check("numbers", numbers)
val records: P[] = [
  { "w": nan, "name": "a" }, { "w": nan, "name": "a" },
  { "w": 0.0, "name": "b" }, { "w": -0.0, "name": "b" }, { "w": 0.0, "name": "c" }
]
check("records", records)
val unions: (P | String | Null)[] = [{ "w": 1.0, "name": "a" }, "a", null, { "w": 1.0, "name": "a" }, null]
check("unions", unions)
val lists: Float64[][] = [[1.0], [1.0], [nan], [nan], [0.0], [-0.0], []]
check("lists", lists)
val any: AnyVal[] = [
  [1], [1.0], { "a": 1, "b": [2] }, { "b": [2.0], "a": 1.0 }, { "a": nan }, { "a": nan },
  2i64, 2, 2u8, 2.0f32, 9007199254740993i64, 9007199254740992i64, "2", true, 1
]
check("any", any)
"#;
    let output = run_rc_strict(program);
    assert_eq!(output.len(), 6);
    for line in &output {
        assert!(line.ends_with(" true"), "{line}");
    }
    run_asan_case(program, true, true);
}

#[test]
fn test_min_by_and_max_by_over_records_keep_the_record_that_won() {
    let program = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, for } from "std/iter"
import { minBy, maxBy, set, push, length } from "std/array"
type R = { "id": Int32, "w": Float64, "name": String }
val mk = (i: Int32): R => { "id": i, "w": 1.5 * ((i * 7) % 5), "name": "n${i}" }
val rows = (): R[] => range(0, 12).map(i => mk(i))
val say = (label: String, r: R) => print("${label} ${r["id"]} ${r["name"]}")
val plain = (xs: R[], k: Int32) =>
  say("min", xs.minBy(p => p["w"]))
  say("max", xs.maxBy(p => p["w"]))
  say("maxInt", xs.maxBy(p => (p["id"] + k) % 7))
  say("nanFirst", xs.minBy(p => if p["id"] == 0 then 0.0 / 0.0 else p["w"]))
  say("nanLater", xs.maxBy(p => if p["id"] > 2 then 0.0 / 0.0 else p["w"]))
val one = () => say("one", [mk(3)].minBy(p => p["w"]))
val outlives = () =>
  val xs = rows()
  val best = xs.maxBy(p => p["id"])
  set(xs, 11, mk(100))
  say("outlives", best)
val replacing = () =>
  val xs = rows()
  val best = xs.minBy(p =>
    val key = (p["id"] + 3) % 12
    set(xs, p["id"] % 12, mk(p["id"] + 100))
    return key
  )
  say("replaced", best)
  say("after", xs[9])
val growing = () =>
  val xs = rows()
  val best = xs.maxBy(p =>
    if xs.length() < 20 then push(xs, mk(xs.length()))
    return p["id"]
  )
  say("grown", best)
  print(toString(xs.length()))
val counting = () =>
  val xs = rows()
  var seen = 0
  say("counted", xs.minBy(p =>
    seen = seen + 1
    print("key ${p["id"]}")
    return p["w"]
  ))
  print(toString(seen))
range(0, 1).for(k =>
  plain(rows(), k)
  one()
  outlives()
  replacing()
  growing()
  counting()
)
"#;
    assert_eq!(
        run_rc_strict(program),
        [
            "min 0 n0",
            "max 2 n2",
            "maxInt 6 n6",
            "nanFirst 0 n0",
            "nanLater 2 n2",
            "one 3 n3",
            "outlives 11 n11",
            "replaced 9 n9",
            "after 109 n109",
            "grown 12 n12",
            "20",
            "key 0",
            "key 1",
            "key 2",
            "key 3",
            "key 4",
            "key 5",
            "key 6",
            "key 7",
            "key 8",
            "key 9",
            "key 10",
            "key 11",
            "counted 0 n0",
            "12",
        ]
    );
    run_asan_case(program, true, true);
    let empty = run_expecting_fault(
        r#"import { minBy } from "std/array"
type R = { "w": Int32 }
val none: R[] = []
val best = none.minBy(p => p["w"])
"#,
    );
    assert!(empty.contains("array index 0 out of bounds"), "{empty}");
}

#[test]
fn test_max_by_over_records_reads_in_place() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map } from "std/iter"
import { maxBy } from "std/array"
type R = { "id": Int32, "w": Int32 }
val rows: R[] = range(0, 10).map(i => { "id": i, "w": i % 4 })
val heaviest = (xs: R[]): Int32 => xs.maxBy(p => p["w"])["id"]
print(toString(heaviest(rows)))
"#,
    );
    let body: Vec<&str> = ir
        .lines()
        .skip_while(|l| !(l.starts_with("define") && l.contains("@heaviest(")))
        .take_while(|l| *l != "}")
        .collect();
    assert!(!body.is_empty(), "@heaviest was not found:\n{ir}");
    let body = body.join("\n");
    assert!(body.contains("argby_body"), "the stdlib function is still called:\n{body}");
}

/// `take`, `drop` and `slice` of a list that is only read are views of it. Every shape here must
/// print what the copying form printed, and a source written during or after the reads must not show.
#[test]
fn test_a_slice_only_read_behaves_as_a_copy() {
    let program = r#"import { print } from "std/io"
import { at } from "std/array"
import { toString, join } from "std/string"
import { range, map, for, filter, reduce, some, find, take, drop } from "std/iter"
import { slice, min, max, sum, push, set, length, indexOf } from "std/array"
val both = (xs: Int32[], k: Int32): Int32 =>
  val part = xs.slice(k % 4, length(xs))
  return part.min() + part.max() * 1000 + part.sum()
val direct = (xs: Int32[], k: Int32): Int32 => xs.slice(1, k).sum() + xs.take(k).sum() * 7 + xs.drop(k).length() * 100000
val writes = (xs: Int32[]): Int32 =>
  val part = xs.slice(0, 3)
  set(xs, 0, 99)
  return part.sum()
val writesInside = (xs: Int32[]): Int32 => xs.slice(0, 3).map(x =>
  set(xs, 1, 50)
  return x
).sum()
val strings = (xs: String[]) =>
  val part = xs.take(2)
  print("${part[0]} ${part[1]} ${part.length()} ${part.indexOf("b")}")
val temp = (k: Int32) =>
  val part = range(0, 10).map(i => "s${i + k}").slice(2, 5)
  val junk = range(0, 10).map(i => "j${i}")
  print("${part[0]} ${part[2]} ${junk.length()} ${part.filter(x => x != "s3").length()}")
type R = { "id": Int32, "name": String }
val records = (rows: R[], k: Int32) =>
  val part = rows.slice(k, k + 4)
  val first = part.find(p => p["id"] > k)
  print("${toString(first)} ${part.map(p => p["name"]).join(",")} ${toString(part[1])} ${part.filter(p => p["id"] % 2 == 0).length()}")
val mixed = (xs: (Int32 | String | Null)[], k: Int32) =>
  val part = xs.drop(k)
  print("${toString(part[0])} ${part.length()} ${part.map(x => toString(x)).join(" ")}")
val nested = (xs: Int32[][]) =>
  val part = xs.take(2)
  print("${toString(part[1])} ${part.map(row => row.sum()).sum()}")
val kept = (xs: Int32[]): Int32[] =>
  val part = xs.slice(0, 2)
  return part
val pick = (xs: Int32[]): Int32 => xs.slice(2, 5)[0]
val empty = (xs: String[]) => print("${xs.slice(5, 2).length()} ${xs.take(0 - 1).length()} ${xs.drop(9).map(x => x).length()}")
range(0, 3).for(k =>
  val rows: R[] = range(0, 8).map(i => { "id": i, "name": "r${i * 3 + k}" })
  records(rows, k)
  mixed([1, "two${k}", null, 4], k)
  nested([[k, 2], [3, 4 + k], [5]])
  val source = [k, 2, 3, 4, 5]
  val copy = kept(source)
  set(source, 0, 41)
  print("${toString(copy)} ${pick(source)}")
  empty(["a", "b"])
)
range(0, 3).for(k =>
  val xs = range(0, 20).map(i => i * 3 + k)
  print("${both(xs, k)} ${direct(xs, k + 4)} ${writes(xs)} ${writesInside(xs)}")
  strings(["a", "b", "c"])
  temp(k)
)
"#;
    assert_eq!(
        run_rc_strict(program),
        [
            r#"{"id": 1, "name": "r3"} r0,r3,r6,r9 {"id": 1, "name": "r3"} 2"#,
            r#"1 4 1 two0 null 4"#,
            r#"[3, 4] 9"#,
            r#"[0, 2] 3"#,
            r#"0 0 0"#,
            r#"{"id": 2, "name": "r7"} r4,r7,r10,r13 {"id": 2, "name": "r7"} 2"#,
            r#"two1 3 two1 null 4"#,
            r#"[3, 5] 11"#,
            r#"[1, 2] 3"#,
            r#"0 0 0"#,
            r#"{"id": 3, "name": "r11"} r8,r11,r14,r17 {"id": 3, "name": "r11"} 2"#,
            r#"null 2 null 4"#,
            r#"[3, 6] 13"#,
            r#"[2, 2] 3"#,
            r#"0 0 0"#,
            r#"57570 1600144 9 108"#,
            r#"a b 2 1"#,
            r#"s2 s4 10 2"#,
            r#"58593 1500279 12 110"#,
            r#"a b 2 1"#,
            r#"s3 s5 10 2"#,
            r#"59611 1400454 15 112"#,
            r#"a b 2 1"#,
            r#"s4 s6 10 3"#,
        ]
    );
    run_asan_case(program, true, true);
}

#[test]
fn test_a_slice_only_read_copies_nothing() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map } from "std/iter"
import { slice, min, max, sum, set, length } from "std/array"
val stats = (xs: Int32[], k: Int32): Int32 =>
  val part = xs.slice(k % 4, length(xs))
  return part.min() + part.max() * 1000 + part.sum()
val written = (xs: Int32[]): Int32 =>
  val part = xs.slice(0, 3)
  set(xs, 0, 99)
  return part.sum()
val numbers = range(0, 20).map(i => i * 3)
print(toString(stats(numbers, 1) + written(numbers)))
"#,
    );
    let body = |name: &str| {
        let lines: Vec<&str> = ir
            .lines()
            .skip_while(|l| !(l.starts_with("define") && l.contains(&format!("@{name}("))))
            .take_while(|l| *l != "}")
            .collect();
        assert!(!lines.is_empty(), "@{name} was not found:\n{ir}");
        lines.join("\n")
    };
    assert!(body("stats").contains("@lin_list_view("), "not a view:\n{}", body("stats"));
    assert!(!body("written").contains("@lin_list_view("), "a view of a list then written:\n{}", body("written"));
}

/// A slice view when its source is reassigned, captured by a writer, read on another thread, or
/// loses its last other reference first.
#[test]
fn test_a_slice_view_outlives_changes_to_its_source() {
    let program = r#"import { print } from "std/io"
import { toString, join } from "std/string"
import { range, map, for, filter, reduce, take, drop } from "std/iter"
import { slice, sum, set, push, length } from "std/array"
import { async, await } from "std/async"
var shared = range(0, 8).map(i => "g${i}")
val clobber = () =>
  shared = range(0, 3).map(i => "new${i}")
val reassigned = (k: Int32) =>
  var xs = range(0, 8).map(i => "s${i + k}")
  val part = xs.slice(1, 4)
  xs = range(0, 8).map(i => "t${i}")
  print("${part.join(",")} ${xs.slice(1, 4).join(",")}")
val reassignedDuring = (k: Int32) =>
  var xs = range(0, 8).map(i => "s${i + k}")
  print(xs.slice(1, 4).map(s =>
    xs = range(0, 2).map(i => "u${i}")
    return s
  ).join(","))
  print(xs.join(","))
val globalReassigned = () =>
  val part = shared.take(3)
  clobber()
  print(part.join(","))
  print(shared.slice(0, 2).map(s =>
    clobber()
    return s
  ).join(","))
val captured = (k: Int32) =>
  val xs = range(0, 8).map(i => i + k)
  val poke = () => set(xs, 2, 100)
  val part = xs.slice(1, 5)
  poke()
  print("${part.sum()} ${xs.sum()}")
  print(toString(xs.slice(1, 5).map(x =>
    poke()
    return x
  ).sum()))
  val keep = range(0, 4).map(i => "c${i}")
  val later = () => keep.slice(1, 3).join(",")
  push(keep, "c4")
  print("${later()} ${keep.slice(3, 5).map(s => "${s}${keep.length()}").join(",")}")
val dies = (k: Int32): String => range(0, 8).map(i => "d${i + k}").slice(2, 5).map(s => "${s}!").join(",")
val diesBound = (k: Int32) =>
  val part = range(0, 8).map(i => "b${i + k}").drop(5)
  val churn = range(0, 8).map(i => "z${i}")
  print("${part.join(",")} ${churn.take(2).join(",")}")
val words: String[] = ["w0", "w1", "w2", "w3"]
val threaded = () =>
  val job = async(() => words.slice(1, 3).join("+"))
  val here = words.slice(0, 2).join("-")
  print("${here} ${job.await()}")
range(0, 3).for(k =>
  reassigned(k)
  reassignedDuring(k)
  globalReassigned()
  captured(k)
  print(dies(k))
  diesBound(k)
  threaded()
)
"#;
    assert_eq!(
        run_rc_strict(program),
        [
            r#"s1,s2,s3 t1,t2,t3"#,
            r#"s1,s2,s3"#,
            r#"u0,u1"#,
            r#"g0,g1,g2"#,
            r#"new0,new1"#,
            r#"10 126"#,
            r#"108"#,
            r#"c1,c2 c35,c45"#,
            r#"d2!,d3!,d4!"#,
            r#"b5,b6,b7 z0,z1"#,
            r#"w0-w1 w1+w2"#,
            r#"s2,s3,s4 t1,t2,t3"#,
            r#"s2,s3,s4"#,
            r#"u0,u1"#,
            r#"new0,new1,new2"#,
            r#"new0,new1"#,
            r#"14 133"#,
            r#"111"#,
            r#"c1,c2 c35,c45"#,
            r#"d3!,d4!,d5!"#,
            r#"b6,b7,b8 z0,z1"#,
            r#"w0-w1 w1+w2"#,
            r#"s3,s4,s5 t1,t2,t3"#,
            r#"s3,s4,s5"#,
            r#"u0,u1"#,
            r#"new0,new1,new2"#,
            r#"new0,new1"#,
            r#"18 140"#,
            r#"114"#,
            r#"c1,c2 c35,c45"#,
            r#"d4!,d5!,d6!"#,
            r#"b7,b8,b9 z0,z1"#,
            r#"w0-w1 w1+w2"#,
        ]
    );
    run_asan_case(program, true, true);
}

/// A function handed to a reader by value runs: what it writes must not show through a slice the
/// reader, or an enclosing binding, is still reading.
#[test]
fn test_a_slice_read_with_a_function_value_that_writes_the_source() {
    let program = r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter, reduce, for, take, some, find } from "std/iter"
import { push, length, slice, sum, minBy, maxBy } from "std/array"
type F = (Int32) => Int32
type O = { "f": F, "xs": Int32[] }
type R = { "id": Int32, "w": Int32 }
val shared = [1, 2, 3, 4]
val top = (i: Int32): Int32 =>
  shared[2] = shared[2] + 1000
  return i
val given = (cb: F, o: O, fs: F[], alias: F): Null =>
  print(shared.slice(0, 3).map(cb))
  print(shared.slice(0, 3).map(o["f"]))
  print(shared.slice(0, 3).map(fs[0]))
  print(shared.slice(0, 3).map(alias))
  print(shared.take(3).map(x => cb(x)))
  print(shared.take(3).reduce(0, (a, x) => a + cb(x)))
  print(shared.take(3).filter(x => o["f"](x) > 0))
  print(shared.take(3).map(x => shared.slice(0, 3).map(cb).sum()))
  val head = shared.slice(0, 3)
  print(head.map(cb))
  print(head.sum())
  val part = shared.take(3)
  val fed = part.map(top)
  print("${toString(part)} ${toString(fed)} ${toString(part.sum())}")
  return null
val local = (): Null =>
  val xs = [1, 2, 3, 4]
  val grow = (i: Int32) =>
    xs[2] = 99
    push(xs, i)
  xs.slice(0, 3).for(grow)
  print(xs)
  val poke = (i: Int32): Int32 =>
    xs[1] = xs[1] + 100
    return i
  print(xs.slice(0, 3).map(poke))
  print(xs.slice(0, 3).some(x => poke(x) < 0))
  val head = xs.slice(0, 3)
  val again = poke
  print(head.map(again))
  print(head)
  return null
val captured = (cb: F): () => Null => () => print(shared.slice(0, 3).map(cb))
val rows: R[] = [{ "id": 0, "w": 5 }, { "id": 1, "w": 4 }, { "id": 2, "w": 3 }]
val replace = (r: R): Int32 =>
  rows[2] = { "id": 9, "w": 100 }
  rows[0]["w"] = rows[0]["w"] + 1
  return r["w"]
val byName = (key: (R) => Int32): Null =>
  print(rows.minBy(key))
  print(rows.maxBy(key))
  print(rows.minBy(r => key(r)))
  return null
given(top, { "f": top, "xs": shared }, [top], top)
local()
captured(top)()
byName(replace)
print(rows.minBy(replace))
print(rows.maxBy(r => replace(r)))
print(rows.map(r => r["w"] + replace(r)))
print(shared)
"#;
    assert_eq!(
        run_rc_strict(program),
        [
            r#"[1, 2, 3]"#,
            r#"[1, 2, 3003]"#,
            r#"[1, 2, 6003]"#,
            r#"[1, 2, 9003]"#,
            r#"[1, 2, 12003]"#,
            r#"15006"#,
            r#"[1, 2, 18003]"#,
            r#"[21006, 24006, 27006]"#,
            r#"[1, 2, 30003]"#,
            r#"30006"#,
            r#"[1, 2, 33003] [1, 2, 33003] 33006"#,
            r#"[1, 2, 99, 4, 1, 2, 3]"#,
            r#"[1, 2, 99]"#,
            r#"false"#,
            r#"[1, 602, 99]"#,
            r#"[1, 602, 99]"#,
            r#"[1, 2, 36003]"#,
            r#"{"id": 1, "w": 4}"#,
            r#"{"id": 9, "w": 100}"#,
            r#"{"id": 1, "w": 4}"#,
            r#"{"id": 1, "w": 4}"#,
            r#"{"id": 9, "w": 100}"#,
            r#"[41, 8, 200]"#,
            r#"[1, 2, 39003, 4]"#,
        ]
    );
    run_asan_case(program, true, true);
}

#[test]
fn test_a_slice_read_with_an_imported_function_that_writes_the_source() {
    let out = run_entry_cycle(
        "slice_view_import",
        r#"import { print } from "std/io"
import { map, take } from "std/iter"
import { slice } from "std/array"
import { data, poke, through } from "./b"
print(data.slice(0, 3).map(poke))
print(data.take(3).map(x => poke(x)))
val head = data.slice(0, 3)
print(head.map(poke))
print(head)
print(through(poke))
"#,
        r#"import { map } from "std/iter"
import { slice } from "std/array"
export val data = [1, 2, 3, 4]
export val poke = (i: Int32): Int32 =>
  data[2] = data[2] + 100
  data[1] = data[1] + 10
  return i
export val through = (cb: (Int32) => Int32): Int32[] => data.slice(0, 3).map(cb)
"#,
    );
    assert_eq!(out, "[1, 2, 3]\n[1, 32, 303]\n[1, 62, 603]\n[1, 62, 603]\n[1, 92, 903]\n");
}

// #1146: a step over `chunk` or `sliding` that only reads its window makes no list of windows. Each
// case runs the step both ways, over the call and over the same windows bound to a name first, and
// the two must print the same.

/// `val name` lines printing each step over `call` and over `ws`, the same windows made first.
fn window_cases(call: &str, steps: &[&str]) -> String {
    let mut out = String::new();
    for step in steps {
        out.push_str(&format!("  print(\"=\")\n  print({call}{step})\n  print(\"-\")\n  print(ws{step})\n"));
    }
    out
}

fn assert_window_sides_agree(lines: &[String]) {
    let cases: Vec<&[String]> = lines.split(|l| l == "=").skip(1).collect();
    assert!(!cases.is_empty());
    for case in cases {
        let sides: Vec<&[String]> = case.split(|l| l == "-").collect();
        assert_eq!(sides.len(), 2, "{case:?}");
        assert_eq!(sides[0], sides[1], "fast (left) and slow (right) differ");
    }
}

const WINDOW_STEPS: &[&str] = &[
    ".map(w => \"${length(w)} ${w[0]}\").toString()",
    ".map(w => w[length(w) - 1]).toString()",
    ".map((w, i) => \"${i}:${w[0]}\").toString()",
    ".map(w => w.map(x => x)).toString()",
    ".map(w => w.filter((x, j) => j > 0)).toString()",
    ".map(w => w.reduce(0, (a, x, j) => a * 10 + j + 1)).toString()",
    ".map(w => w.reduce(\"\", (a, x) => \"${a}${x};\")).toString()",
    ".map(w => \"${w.some(x => \"${x}\" == \"${w[0]}\")} ${w.every(x => \"${x}\" == \"${w[0]}\")}\").toString()",
    ".map(w => w).toString()",
    ".reduce(\"\", (a, w, i) => \"${a}|${i}:${w[0]}:${length(w)}\")",
    ".reduce(0, (a, w) => a * 7 + length(w))",
    ".some(w => length(w) < 2)",
    ".every(w => \"${w[0]}\" == \"${w[0]}\")",
    ".for(w => print(\"${w[0]} ${length(w)}\"))",
    ".for(w => w.for((x, j) => print(\"${j} ${x}\")))",
];

#[test]
fn test_window_steps_match_the_windows_made_first() {
    let kinds: &[(&str, &str)] = &[
        ("Int32", "range(0, n).map(i => i * 3 - 4)"),
        ("Float64", "range(0, n).map(i => i.toFloat64() / 4.0)"),
        ("UInt8", "range(0, n).map(i => (i * 90).toUInt8())"),
        ("String", "range(0, n).map(i => \"s${i}\")"),
        ("R", "range(0, n).map(i => { \"n\": i, \"s\": \"r${i}\" })"),
        ("Int32 | String", "range(0, n).map(i => if i % 2 == 0 then i else \"o${i}\")"),
        ("Int32[]", "range(0, n).map(i => [i, i + 1])"),
    ];
    let mut src = String::from(
        "import { print } from \"std/io\"\n\
         import { range, map, filter, reduce, for, some, every, sliding } from \"std/iter\"\n\
         import { length, chunk, sum, product } from \"std/array\"\n\
         import { toString } from \"std/string\"\n\
         import { toFloat64, toUInt8 } from \"std/number\"\n\
         type R = { \"n\": Int32, \"s\": String }\n",
    );
    let mut calls = String::new();
    for (k, (elem, make)) in kinds.iter().enumerate() {
        src.push_str(&format!("val make{k} = (n: Int32): ({elem})[] => {make}\n"));
        for maker in ["sliding", "chunk"] {
            src.push_str(&format!(
                "val {maker}{k} = (xs: ({elem})[], n: Int32) =>\n  val ws = xs.{maker}(n)\n{}",
                window_cases(&format!("xs.{maker}(n)"), WINDOW_STEPS)
            ));
            for len in [0, 1, 5] {
                for size in [-2, 0, 1, 2, 3, len, len + 1, 2147483647] {
                    calls.push_str(&format!("{maker}{k}(make{k}({len}), {size})\n"));
                }
            }
        }
    }
    src.push_str(&calls);
    assert_window_sides_agree(&run(&src));
}

#[test]
fn test_window_folds_and_literal_widths_match_the_windows_made_first() {
    let mut src = String::from(
        "import { print } from \"std/io\"\n\
         import { range, map, reduce, for, sliding } from \"std/iter\"\n\
         import { length, chunk, sum, product } from \"std/array\"\n\
         import { toString } from \"std/string\"\n\
         import { toFloat64 } from \"std/number\"\n",
    );
    for (k, elem) in ["Int32", "Int64", "Float64"].iter().enumerate() {
        let data = if *elem == "Float64" { "[1.5, -2.0, 0.1, 0.2, 0.3, 7.0, 9.5]" } else { "[3, 1, -4, 1, 5, 9, 2]" };
        src.push_str(&format!("val data{k}: {elem}[] = {data}\n"));
        for maker in ["sliding", "chunk"] {
            for size in [1, 2, 3, 7, 8] {
                let steps = [
                    ".map(w => w.sum()).toString()",
                    ".map(w => w.product()).toString()",
                    ".map(w => w[0] + w[length(w) - 1]).toString()",
                ];
                src.push_str(&format!(
                    "val {maker}{k}_{size} = (xs: {elem}[]) =>\n  val ws = xs.{maker}({size})\n{}{maker}{k}_{size}(data{k})\n",
                    window_cases(&format!("xs.{maker}({size})"), &steps)
                ));
            }
        }
    }
    assert_window_sides_agree(&run(&src));
}

#[test]
fn test_window_index_faults_like_the_window_made_first() {
    let header = "import { print } from \"std/io\"\n\
                  import { map, for, sliding } from \"std/iter\"\n\
                  import { length, chunk } from \"std/array\"\n\
                  import { toString } from \"std/string\"\n";
    for (maker, size, index, elem, list) in [
        ("sliding", 2, "2", "Int32", "[1, 2, 3]"),
        ("sliding", 2, "0 - 1", "Int32", "[1, 2, 3]"),
        ("sliding", 3, "k", "String", "[\"a\", \"b\", \"c\", \"d\"]"),
        ("chunk", 2, "1", "Int32", "[1, 2, 3]"),
        ("chunk", 2, "5", "R", "[{ \"n\": 1 }, { \"n\": 2 }]"),
        ("chunk", 3, "length(w)", "Float64", "[1.5, 2.5]"),
    ] {
        let step = format!(".for(w =>\n    print(\"at ${{w[0]}}\")\n    print(w[{index}])\n  )\n");
        let body = |source: String| {
            format!(
                "{header}type R = {{ \"n\": Int32 }}\nval go = (xs: {elem}[], k: Int32) =>\n{source}\
                 val data: {elem}[] = {list}\ngo(data, 3)\n"
            )
        };
        let fast = body(format!("  xs.{maker}({size}){step}"));
        // A read of a window in place names its site; the list read it stands for does not always.
        // The first line only: a sanitised build also reports what the fault left live.
        let at = |e: String| e[e.find("Runtime error").expect("a fault")..].lines().next().unwrap().to_string();
        let slow = body(format!("  val ws = xs.{maker}({size})\n  ws{step}"));
        assert_eq!(at(run_expecting_fault(&fast)), at(run_expecting_fault(&slow)), "{maker}({size}) w[{index}]");
        assert_eq!(run_failing_binary_stdout(&fast), run_failing_binary_stdout(&slow), "{maker}({size}) w[{index}]");
    }
}

// The windows are made before the step first runs, so a step that writes the source sees the
// elements as they were.
#[test]
fn test_window_steps_that_change_the_source() {
    let lib = "import { push } from \"std/array\"\n\
               export val shared: Int32[] = [1, 2, 3, 4]\n\
               export val grow = () => push(shared, 9)\n";
    let src = "import { print } from \"std/io\"\n\
        import { map, for, sliding } from \"std/iter\"\n\
        import { length, chunk, push, sum } from \"std/array\"\n\
        import { toString } from \"std/string\"\n\
        import { shared, grow } from \"./{LIB}\"\n\
        type R = { \"n\": Int32 }\n\
        print(shared.chunk(2).map(w =>\n  grow()\n  return w.sum()\n).toString())\n\
        print(shared.toString())\n\
        var own: Int32[] = [1, 2, 3, 4]\n\
        own.sliding(2).for(w =>\n  own = [0]\n  print(w[0] + w[1])\n)\n\
        var named = [\"a\", \"b\", \"c\"]\n\
        val drop = () => named = []\n\
        named.chunk(2).for(w =>\n  drop()\n  print(\"${w[0]} ${length(w)}\")\n)\n\
        var local: Int32[] = [1, 2, 3]\n\
        print(local.sliding(2).map(w =>\n  local[2] = 100\n  return w.sum()\n).toString())\n\
        val recs: R[] = [{ \"n\": 1 }, { \"n\": 2 }, { \"n\": 3 }]\n\
        recs.sliding(2).for(w => w[1][\"n\"] = w[0][\"n\"] + w[1][\"n\"])\n\
        print(recs.toString())\n\
        val kept: Int32[][] = []\n\
        [1, 2, 3].sliding(2).for(w => push(kept, w))\n\
        print(kept.toString())\n";
    let want = ["[3, 7]", "[1, 2, 3, 4, 9, 9]", "3", "5", "7", "a 2", "c 1", "[3, 5]",
        "[{\"n\": 1}, {\"n\": 3}, {\"n\": 6}]", "[[1, 2], [2, 3]]"];
    let plain = run_asan_case_lib(src, Some(lib), false, false).expect("build");
    assert_eq!(plain, want);
    if let Some(checked) = run_asan_case_lib(src, Some(lib), true, true) {
        assert_eq!(checked, want, "ASan + leak detector");
    }
}

#[test]
fn test_window_steps_release_what_they_read() {
    let src = "import { print } from \"std/io\"\n\
        import { range, map, filter, reduce, for, some, every, sliding } from \"std/iter\"\n\
        import { length, chunk, sum } from \"std/array\"\n\
        import { toString } from \"std/string\"\n\
        type R = { \"n\": Int32, \"s\": String }\n\
        val strs = range(0, 9).map(i => \"s${i}\")\n\
        val recs: R[] = range(0, 9).map(i => { \"n\": i, \"s\": \"r${i}\" })\n\
        val mixed: (Int32 | String)[] = range(0, 9).map(i => if i % 2 == 0 then i else \"o${i}\")\n\
        print(strs.sliding(3).map(w => w[0]).toString())\n\
        print(strs.chunk(4).map(w => w.map(x => x)).toString())\n\
        print(recs.sliding(3).map(w => w[1]).toString())\n\
        print(recs.sliding(3).map(w => w[0][\"n\"] + w[2][\"n\"]).toString())\n\
        print(recs.chunk(4).map(w => w.reduce(0, (a, r) => a + r[\"n\"])).toString())\n\
        print(recs.chunk(4).map(w => w.reduce(\"\", (a, r) => \"${a}${r[\"s\"]}\")).toString())\n\
        print(mixed.sliding(2).map(w => w[1]).toString())\n\
        print(mixed.chunk(2).reduce(\"\", (a, w) => \"${a}${w[0]}\"))\n\
        print(strs.sliding(2))\n\
        print(recs.sliding(8))\n\
        print(mixed.sliding(8))\n";
    let plain = run_asan_case(src, false, false).expect("build");
    if let Some(checked) = run_asan_case(src, true, true) {
        assert_eq!(checked, plain, "ASan + leak detector");
    }
}

#[test]
fn test_window_kept_or_stored_by_the_step_is_its_own_list() {
    let src = "import { print } from \"std/io\"\n\
        import { map, for, sliding } from \"std/iter\"\n\
        import { length, chunk, push, sum } from \"std/array\"\n\
        import { toString } from \"std/string\"\n\
        import { async, await } from \"std/async\"\n\
        type R = { \"n\": Int32 }\n\
        val data: Int32[] = [1, 2, 3, 4]\n\
        val later = data.sliding(2).map(w => () => w[0] + w[1])\n\
        print(later.map(f => f()).toString())\n\
        var last: Int32[] = []\n\
        data.chunk(3).for(w => last = w)\n\
        print(last.toString())\n\
        val changed = data.sliding(2).map(w =>\n  w[0] = w[0] * 10\n  return w\n)\n\
        print(changed.toString())\n\
        print(data.toString())\n\
        print(data.chunk(2).map(w => async(() => w.sum())).map(p => p.await()).toString())\n\
        val anyNumbers: AnyVal = [5, 6, 7]\n\
        val numbers: Int32[] = anyNumbers\n\
        print(numbers.sliding(2).map(w => w.sum()).toString())\n\
        print(numbers.sliding(2).toString())\n\
        val anyRecords: AnyVal = [{ \"n\": 1 }, { \"n\": 2 }, { \"n\": 3 }]\n\
        val records: R[] = anyRecords\n\
        val windows = records.sliding(2)\n\
        windows[0][1][\"n\"] = 20\n\
        print(windows.toString())\n\
        print(records.sliding(2).map(w => w[0][\"n\"] + w[1][\"n\"]).toString())\n\
        val faults = async(() =>\n  val names = [\"a${1}\", \"b${2}\", \"c${3}\"]\n  \
        return names.sliding(2).map(w => \"${w[0]}${w[2]}\")\n)\n\
        print(faults.await() is Error)\n";
    let want = ["[3, 5, 7]", "[4]", "[[10, 2], [20, 3], [30, 4]]", "[1, 2, 3, 4]", "[3, 7]", "[11, 13]",
        "[[5, 6], [6, 7]]", "[[{\"n\": 1}, {\"n\": 20}], [{\"n\": 20}, {\"n\": 3}]]", "[21, 23]", "true"];
    assert_eq!(run(src), want);
    if let Some(checked) = run_asan_case(src, true, true) {
        assert_eq!(checked, want, "ASan + leak detector");
    }
}

#[test]
fn test_window_step_makes_no_list_per_window() {
    let src = "import { print } from \"std/io\"\n\
        import { range, map, reduce, for, some, sliding } from \"std/iter\"\n\
        import { length, chunk, sum } from \"std/array\"\n\
        type R = { \"n\": Int32, \"s\": String }\n\
        val go = (ints: Int32[], recs: R[], strs: String[]) =>\n\
        \x20 ints.sliding(3).for(w => print(w[0] + w[2]))\n\
        \x20 print(ints.chunk(4).reduce(0, (a, w) => a + w.sum()))\n\
        \x20 print(recs.sliding(3).reduce(0, (a, w) => a + w[0][\"n\"] + w[2][\"n\"]))\n\
        \x20 print(recs.chunk(4).reduce(0, (a, w) => a + w.reduce(0, (b, r) => b + r[\"n\"])))\n\
        \x20 print(strs.sliding(3).some(w => w[0] == \"s900\"))\n\
        go(range(0, 1000).map(i => i), range(0, 1000).map(i => { \"n\": i, \"s\": \"r\" }), range(0, 1000).map(i => \"s${i}\"))\n";
    let Some((live, total)) = leak_counts_with_leak_runtime_env(src, "window_in_place", &[]) else { return };
    // The one left is the output buffer.
    assert!(live <= 1, "{live} left");
    // The 2,000 records and strings of the data, and no 2,000 windows on top.
    assert!(total < 3500, "{total} allocations");
}

/// A step over `ws` or the call that makes them, with `inner` run over each window.
fn inner_steps(inner: &str) -> [String; 5] {
    [
        format!(".map(w => \"${{{inner}}}\").toString()"),
        format!(".for(w => print(\"${{{inner}}}\"))"),
        format!(".reduce(\"\", (acc, w) => \"${{acc}}|${{{inner}}}\")"),
        format!(".some(w => \"${{{inner}}}\" == \"\")"),
        format!(".every(w => \"${{{inner}}}\" != \"\")"),
    ]
}

#[test]
fn test_combinators_over_a_window_match_the_window_made_first() {
    const ANY: &[&str] = &[
        "w.map(x => x)",
        "w.map((x, i) => \"${i}:${x}\")",
        "w.filter((x, i) => i > 0)",
        "w.flatMap(x => [x, x])",
        "w.zip(w)",
        "w.zip(w).map(p => p[1])",
        "w.concat(w)",
        "w.find((x, i) => i == 1)",
        "w.findIndex((x, i) => i == 1)",
        "w.reduce(\"\", (a, x) => \"${a}${x},\")",
        "w.map(x => x).reduce(\"\", (a, x) => \"${a}${x},\")",
        "w.filter((x, i) => i > 0).map(x => \"${x}\").join(\"-\")",
        "w.some((x, i) => i > 0)",
        "w.every((x, i) => i < 2)",
        "w.chunk(2)",
        "w.sliding(2)",
        "w.chunk(2).map(c => c.map(x => x))",
        "w.sliding(2).map(c => c[0])",
        "w.sliding(2).map(c => c.sliding(1).map(d => d[0]))",
        "w.indexOf(w[0])",
        "length(w)",
    ];
    const INTS: &[&str] = &["w.sum()", "w.sort((a, b) => b - a)", "w.map(x => x * 2).sum()",
        "w.sliding(2).map(c => c.sum())", "w.chunk(2).reduce(0, (a, c) => a + c[0])"];
    const STRINGS: &[&str] = &["w.join(\"+\")", "w.sortBy(x => x)", "w.sort((a, b) => b.length() - a.length())",
        "w.find(x => x == \"s2\")"];
    const RECORDS: &[&str] = &[
        "w.map(r => r[\"s\"])",
        "w.map(r => r[\"n\"]).sum()",
        "w.map(r => r[\"s\"]).join(\",\")",
        "w.filter(r => r[\"n\"] > 1)",
        "w.find(r => r[\"n\"] == 2)",
        "w.findIndex(r => r[\"n\"] == 2)",
        "w.some(r => r[\"n\"] > 1)",
        "w.every(r => r[\"n\"] > 0)",
        "w.flatMap(r => [r[\"n\"]])",
        "w.sort((a, b) => b[\"n\"] - a[\"n\"])",
        "w.sortBy(r => r[\"s\"])",
        "w.reduce(0, (a, r) => a + r[\"n\"])",
        "w.sliding(2).map(c => c.map(r => r[\"s\"]))",
        "w.chunk(2).map(c => c.reduce(0, (a, r) => a + r[\"n\"]))",
        "w.sliding(2).map(c => c.some(r => r[\"n\"] == 2))",
    ];
    let kinds: &[(&str, &str, &[&str])] = &[
        ("Int32", "range(0, n).map(i => i * 3 - 4)", INTS),
        ("String", "range(0, n).map(i => \"s${i}\")", STRINGS),
        ("R", "range(0, n).map(i => { \"n\": i, \"s\": \"r${i}\" })", RECORDS),
        ("Int32 | String", "range(0, n).map(i => if i % 2 == 0 then i else \"o${i}\")", &[]),
    ];
    for (elem, make, own) in kinds {
        let mut src = format!(
            "import {{ print }} from \"std/io\"\n\
             import {{ range, map, filter, reduce, for, some, every, find, flatMap, concat, sliding }} from \"std/iter\"\n\
             import {{ length, chunk, sum, zip, sort, sortBy, findIndex, indexOf }} from \"std/array\"\n\
             import {{ toString, join }} from \"std/string\"\n\
             type R = {{ \"n\": Int32, \"s\": String }}\n\
             val make = (n: Int32): ({elem})[] => {make}\n"
        );
        let mut calls = String::new();
        for (k, inner) in ANY.iter().chain(own.iter()).enumerate() {
            for maker in ["sliding", "chunk"] {
                let mut body = String::new();
                for step in inner_steps(inner) {
                    body.push_str(&window_cases(&format!("xs.{maker}(3)"), &[step.as_str()]));
                }
                src.push_str(&format!("val {maker}{k} = (xs: ({elem})[]) =>\n  val ws = xs.{maker}(3)\n{body}"));
                calls.push_str(&format!("{maker}{k}(make(5))\n"));
            }
        }
        src.push_str(&calls);
        assert_window_sides_agree(&run(&src));
        // Storage read as `AnyVal` and narrowed again.
        if *elem == "Int32" {
            let tagged = src.replace("(make(5))\n", "(stored)\n");
            let tagged = tagged.replacen(
                "val make = ",
                "val anyNumbers: AnyVal = [5, 1, 4, 2, 3]\nval stored: Int32[] = anyNumbers\nval make = ",
                1,
            );
            assert_window_sides_agree(&run(&tagged));
        }
    }
}

/// Union fields of records in a list, read through a callback's element and as `list[i]["f"]`, and held
/// while the record they came from is written. `n` records.
fn union_field_read_program(n: u32) -> String {
    format!(
        r#"import {{ print }} from "std/io"
import {{ for, range, map }} from "std/iter"
import {{ push, length }} from "std/array"
import {{ toString }} from "std/string"
import {{ frozen }} from "std/async"

type Cfg = {{ "n": Int32 | Null, "tag": String | Null, "list": Int32[] | Null, "any": AnyVal, "u": String | Int32 }}

val make = (i: Int32): Cfg => {{
  "n": if i % 3 == 0 then null else i,
  "tag": if i % 2 == 0 then null else "t${{toString(i)}}",
  "list": if i % 2 == 0 then [i] else null,
  "any": "a${{toString(i)}}",
  "u": if i % 2 == 0 then "u${{toString(i)}}" else i
}}

val sum = (cfgs: Cfg[]): Int32 =>
  var out = 0
  cfgs.for(c =>
    val tag = c["tag"] ?? "none"
    out = out + length(tag) + (c["n"] ?? 3) + length(toString(c["u"])) + length(toString(c["list"] ?? []))
  )
  return out

val held = (cfgs: Cfg[]): String[] =>
  val out: String[] = []
  cfgs.for(c =>
    val tag = c["tag"]
    val u = c["u"]
    val list = c["list"]
    val any = c["any"]
    cfgs.for(o =>
      o["tag"] = "w${{toString(o["n"] ?? 0)}}"
      o["u"] = "v${{toString(o["n"] ?? 0)}}"
      o["list"] = [o["n"] ?? 0]
      o["any"] = "b${{toString(o["n"] ?? 0)}}"
    )
    out.push("${{toString(tag)}} ${{toString(u)}} ${{toString(list)}} ${{toString(any)}}")
  )
  return out

val cfgs: Cfg[] = range(0, {n}).map(make)
print(toString(sum(cfgs)))
val still = frozen(range(0, {n}).map(make))
print(toString(sum(still)))
print(toString(still.map(c => c["u"]).length()))
var total = 0
range(0, {n}).for(i =>
  val before = cfgs[i]["tag"]
  val beforeList = cfgs[i]["list"]
  val alias = cfgs[i]
  alias["tag"] = "new"
  alias["list"] = [i, i]
  total = total + length(toString(before)) + length(toString(beforeList))
)
print(toString(total))
print(toString(held(cfgs).length()))
print(held(cfgs)[0])"#
    )
}

#[test]
fn test_union_fields_read_in_place_outlive_a_write_of_their_record_under_asan() {
    let n = 30u32;
    let digits = |i: u32| i.to_string().len() as u32;
    let sum: u32 = (0..n)
        .map(|i| {
            let tag = if i % 2 == 0 { 4 } else { 1 + digits(i) };
            let count = if i % 3 == 0 { 3 } else { i };
            let u = if i % 2 == 0 { 1 + digits(i) } else { digits(i) };
            let list = if i % 2 == 0 { 2 + digits(i) } else { 2 };
            tag + count + u + list
        })
        .sum();
    let total: u32 = (0..n)
        .map(|i| if i % 2 == 0 { 4 + 2 + digits(i) } else { 1 + digits(i) + 4 })
        .sum();
    let source = union_field_read_program(n);
    let want = vec![
        sum.to_string(),
        sum.to_string(),
        n.to_string(),
        total.to_string(),
        n.to_string(),
        "w0 v0 [0] b0".to_string(),
    ];
    assert_eq!(run(&source), want);
    if let Some(out) = run_asan_case(&source, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_a_field_read_through_a_list_keeps_its_value_past_a_write_of_the_element() {
    let source = r#"import { print } from "std/io"
import { for, range, map } from "std/iter"
import { length, push } from "std/array"
import { toString } from "std/string"

type Cfg = { "n": Int32, "tag": String | Null }
type Named = { "tag": String | Null }
type Box = { "one": Cfg, "many": Cfg[] }

val make = (i: Int32): Cfg => {
  "n": i,
  "tag": "t${toString(i)}"
}

val size = (s: String | Null): Int32 =>
  if s is String then
    return length(s)
  return 0

val fresh = (): String => "a-much-longer-string-${toString(7)}"

val elem = (xs: Cfg[]): Int32 =>
  val before = xs[0]["tag"]
  val alias = xs[0]
  alias["tag"] = fresh()
  return size(before)

val twoStep = (xs: Cfg[]): Int32 =>
  val e = xs[0]
  val before = e["tag"]
  val alias = xs[0]
  alias["tag"] = fresh()
  return size(before)

val narrow = (xs: Cfg[]): Int32 =>
  val e = xs[0]
  val before = e["tag"]
  val alias: Named = xs[0]
  alias["tag"] = fresh()
  return size(before)

val narrowRec = (c: Cfg, d: Cfg): Int32 =>
  val before = c["tag"]
  val alias: Named = d
  alias["tag"] = fresh()
  return size(before)

val nested = (b: Box): Int32 =>
  val before = b["one"]["tag"]
  val alias = b["one"]
  alias["tag"] = fresh()
  return size(before)

val nestedElem = (b: Box): Int32 =>
  val before = b["many"][0]["tag"]
  val alias = b["many"][0]
  alias["tag"] = fresh()
  return size(before)

val replaced = (xs: Cfg[]): Int32 =>
  val before = xs[0]["tag"]
  xs[0] = make(100)
  return size(before)

val local = (c: Cfg): Int32 =>
  val xs: Cfg[] = []
  xs.push(c)
  val before = xs[0]["tag"]
  c["tag"] = fresh()
  return size(before)

val outer = (b: Box): Int32 =>
  val before = b["one"]["tag"]
  b["one"] = make(1000)
  return size(before)

val loop = (xs: Cfg[]): Int32 =>
  var total = 0
  range(0, xs.length()).for(i =>
    val before = xs[i]["tag"]
    xs.for(o =>
      o["tag"] = fresh()
    )
    total = total + size(before)
  )
  return total

val write = (c: Cfg): Null =>
  c["tag"] = fresh()

val literal = (c: Cfg): Int32 =>
  val xs: Cfg[] = [c]
  val before = xs[0]["tag"]
  c["tag"] = fresh()
  return size(before)

val literalCall = (c: Cfg): Int32 =>
  val xs: Cfg[] = [c]
  val before = xs[0]["tag"]
  write(c)
  return size(before)

val byKey = (m: { String: Cfg }, c: Cfg): Int32 =>
  val before = m["k"]["tag"]
  c["tag"] = fresh()
  return size(before)

val reread = (xs: Cfg[]): String =>
  val before = xs[0]["tag"]
  val alias = xs[0]
  alias["tag"] = fresh()
  val after = xs[0]["tag"]
  return "${toString(size(before))} ${toString(size(after))}"

val list = (): Cfg[] => range(0, 3).map(make)
print("elem ${toString(elem(list()))}")
print("twoStep ${toString(twoStep(list()))}")
print("narrow ${toString(narrow(list()))}")
val c = make(0)
print("narrowRec ${toString(narrowRec(c, c))}")
print("nested ${toString(nested({ "one": make(0), "many": list() }))}")
print("nestedElem ${toString(nestedElem({ "one": make(0), "many": list() }))}")
print("replaced ${toString(replaced(list()))}")
print("local ${toString(local(make(0)))}")
print("outer ${toString(outer({ "one": make(0), "many": list() }))}")
print("loop ${toString(loop(list()))}")
print("literal ${toString(literal(make(0)))}")
print("literalCall ${toString(literalCall(make(0)))}")
val c = make(0)
print("byKey ${toString(byKey({ "k": c }, c))}")
print("reread ${reread(range(0, 3).map(make))}")"#;
    let want = ["elem 2", "twoStep 2", "narrow 2", "narrowRec 2", "nested 2", "nestedElem 2", "replaced 2", "local 2", "outer 2", "loop 46", "literal 2", "literalCall 2", "byKey 2", "reread 2 22"];
    assert_eq!(run(source), want);
    if let Some(out) = run_asan_case(source, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_union_fields_read_in_place_do_not_leak_per_element() {
    let rounds = |n: u32| {
        let program = union_field_read_program(6);
        let defs = program.split("val cfgs: Cfg[] =").next().unwrap();
        format!(
            r#"{defs}val round = (i: Int32): Int32 =>
  val cfgs: Cfg[] = range(0, 6).map(make)
  return sum(cfgs) + held(cfgs).length()
var total = 0
range(0, {n}).for(i => total = total + round(i))
print(toString(total > 0))"#
        )
    };
    assert_no_per_call_leak(rounds, "union_field_read_in_place");
}

#[test]
fn test_reading_a_union_field_of_a_record_in_a_list_copies_no_record() {
    let ir = build_ir(&union_field_read_program(3));
    let sum = ir_function(&ir, "sum");
    assert!(!sum.contains("@lin_sealed_alloc(") && !sum.contains("@lin_obj_alloc("), "an element is copied:\n{sum}");
}

/// Stores into `Boolean[]`, which are inline for a plain list: also through a module value, a list
/// given an element shape by a wider view, on another thread and into a frozen list.
const BOOL_STORES: &str = r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { arrayAllocateFilled, push } from "std/array"
import { toString } from "std/string"
import { frozen, async, await } from "std/async"

val globalFlags: Boolean[] = arrayAllocateFilled(3, false)

val mark = (xs: Boolean[], i: Int32): Null =>
  xs[i] = true

val grid = arrayAllocateFilled(5, false)
range(0, 5).for(i => if i % 2 == 0 then grid[i] = true)
print(toString(grid))
grid[0] = false
grid.push(true)
grid[5] = false
print(toString(grid))
mark(globalFlags, 1)
print(toString(globalFlags))
val seen: AnyVal = grid
mark(grid, 1)
print(toString(seen))
val holes: (Boolean | Null)[] = [null, true]
val asFlags = arrayAllocateFilled(2, false)
holes[0] = true
print(toString(holes))
val t = async(() =>
  val own = arrayAllocateFilled(3, false)
  mark(own, 2)
  return own
)
print(toString(t.await()))
val threads = (n: Int32): Null =>
  val local = arrayAllocateFilled(n, false)
  val t2 = async(() =>
    mark(local, 1)
    return local
  )
  print(toString(t2.await()))
  print(toString(local))
threads(2)
val still = frozen(arrayAllocateFilled(2, false))
print(toString(still))"#;

#[test]
fn test_boolean_array_stores_under_asan() {
    let want = vec![
        "[true, false, true, false, true]".to_string(),
        "[false, false, true, false, true, false]".to_string(),
        "[false, true, false]".to_string(),
        "[false, true, true, false, true, false]".to_string(),
        "[true, true]".to_string(),
        "[false, false, true]".to_string(),
        "[false, true]".to_string(),
        "[false, false]".to_string(),
        "[false, false]".to_string(),
    ];
    assert_eq!(run(BOOL_STORES), want);
    if let Some(out) = run_asan_case(BOOL_STORES, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_boolean_array_store_is_inline() {
    let ir = build_ir(BOOL_STORES);
    assert!(ir.contains("bset_store"), "no inline store");
}

#[test]
fn test_boolean_array_store_out_of_range_faults() {
    for (index, message) in [("-1", "array index -1 out of bounds (len 2)"), ("2", "array index 2 out of bounds (len 2)")] {
        let err = run_expecting_fault(&format!(
            "val put = (xs: Boolean[], i: Int32): Null =>\n  xs[i] = true\nput([false, false], {index})\n"
        ));
        assert!(err.contains(message), "{err}");
    }
}

#[test]
fn test_boolean_array_store_into_a_read_only_copy_faults_under_asan() {
    let source = r#"val any = (v: AnyVal): AnyVal => v
val xs: (Boolean | String)[] = [true]
val a = any(xs)
if a is (Boolean)[] then
  val t: Boolean[] = a
  t[0] = false
"#;
    assert!(run_expecting_fault(source).contains("fromJson"));
}

#[test]
fn test_filled_tagged_lists_hold_a_reference_per_slot() {
    let src = "import { print } from \"std/io\"\n\
        import { arrayAllocateFilled, push } from \"std/array\"\n\
        import { toString } from \"std/string\"\n\
        val go = (n: Int32) =>\n\
        \x20 val flags = arrayAllocateFilled(n, false)\n\
        \x20 flags[0] = true\n\
        \x20 val words = arrayAllocateFilled(n, \"w${n}\")\n\
        \x20 words[1] = \"other\"\n\
        \x20 val lists = arrayAllocateFilled(n, [n])\n\
        \x20 push(lists[0], 9)\n\
        \x20 val mixed: (Int32 | String)[] = arrayAllocateFilled(n, \"m${n}\")\n\
        \x20 mixed[2] = 4\n\
        \x20 val nothing = arrayAllocateFilled(n, null)\n\
        \x20 print(\"${flags} ${words} ${lists} ${mixed} ${nothing}\")\n\
        \x20 print(arrayAllocateFilled(0, \"e${n}\").toString())\n\
        go(3)\n";
    let want = ["[true, false, false] [\"w3\", \"other\", \"w3\"] [[3, 9], [3, 9], [3, 9]] [\"m3\", \"m3\", 4] [null, null, null]", "[]"];
    assert_eq!(run(src), want);
    if let Some(checked) = run_asan_case(src, true, true) {
        assert_eq!(checked, want, "ASan + leak detector");
    }
}

// A `Boolean[]` viewed as `AnyVal` takes no other value, at any depth (#1249).
#[test]
fn test_storing_a_non_boolean_into_a_boolean_array_through_anyval_faults() {
    for (decl, write) in [
        ("val bs: Boolean[] = [true, false]", "a[0] = 1"),
        ("val bs: Boolean[] = [true, false]", "set(a, 0, 1)"),
        ("val bs: Boolean[] = [true, false]", "push(a, 1)"),
        ("val bs: Boolean[] = []", "if a is AnyVal[] then push(a, 1)"),
        ("val bs: Boolean[] | Null = [true]", "a[0] = \"s\""),
        ("val bs: Boolean[][] = [[true]]", "a[0][0] = 1"),
        ("val bs: Boolean[][] = [[true]]", "a[0].push(1)"),
        ("val bs: Boolean[][][] = [[[true]]]", "a[0][0][0] = 1"),
        ("val bs: Boolean[][] = []", "a.push([1])"),
        ("val bs: { String: Boolean[] } = { \"k\": [true] }", "a[\"k\"][0] = 1"),
        ("val bs: { \"on\": Boolean[] }[] = [{ \"on\": [true] }]", "a[0][\"on\"].push(1)"),
        ("val bs = arrayAllocateFilled(2, false)", "a[0] = 1"),
        ("val bs = sliding([true, false, true], 2)", "a[0][0] = 1"),
        ("val bs = chunk([true, false, true], 2)", "a[0].push(1)"),
    ] {
        let err = run_expecting_fault(&format!(
            "import {{ push, set, arrayAllocateFilled, chunk }} from \"std/array\"\nimport {{ sliding }} from \"std/iter\"\n{decl}\nval f = (a: AnyVal): Null =>\n  {write}\nf(bs)\n"
        ));
        assert!(err.contains("element type"), "{decl}; {write}: {err}");
    }
}

// A list stored into a `Boolean[][]` through `AnyVal` is one typed code reads.
#[test]
fn test_a_boolean_array_stored_through_anyval_is_read_back_under_asan() {
    let source = r#"import { print } from "std/io"
import { push, length } from "std/array"
import { for, map, filter } from "std/iter"
import { toString } from "std/string"

val f = (a: AnyVal): Null =>
  a[0] = [false, true]
  a.push([true])

val nest: Boolean[][] = [[true]]
f(nest)
val row = nest[0]
print("${row[0]} ${row[1]} ${row.length()} ${nest[1][0]}")
row[0] = true
row.push(false)
print(toString(nest))
print(toString(row.map(x => !x)))
print(toString(row.filter(x => x).length()))
"#;
    let want = vec!["false true 2 true", "[[true, true, false], [true]]", "[false, false, true]", "2"];
    assert_eq!(run(source), want);
    if let Some(out) = run_asan_case(source, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_sort_by_text_keys_orders_by_byte_and_keeps_equal_keys_in_place() {
    let source = r#"import { print } from "std/io"
import { range, for, map, take } from "std/iter"
import { toString, join } from "std/string"
import { sort, sortBy, length } from "std/array"

type R = { "k": String, "n": Int32 }
val words = ["person-10", "person-1", "", "é", "e", "z", "person-2", "person-", "Person-1", "person-100", "日本", "日", "e", "abcdefgh", "abcdefg", "abcdefghi", "abcdefgh"]
val rows: R[] = range(0, length(words)).map(i => { "k": words[i], "n": i })
val show = (xs: R[]): String => xs.map(r => "${ r["k"] }/${ r["n"] }").join(" ")
val byKey = rows.sortBy(r => r["k"])
val byCompare = rows.sort((a, b) =>
  if a["k"] < b["k"] then -1
  else if a["k"] > b["k"] then 1
  else 0)
print(show(byKey))
print(show(byKey) == show(byCompare))
print(show(rows.sortBy(r => r["k"]).take(3)) == show(byCompare.take(3)))
val many: R[] = range(0, 4000).map(i => { "k": "shared-prefix-${ (i * 7919) % 50 }", "n": i })
val sorted = many.sortBy(r => r["k"])
val expected = many.sort((a, b) =>
  if a["k"] < b["k"] then -1
  else if a["k"] > b["k"] then 1
  else a["n"] - b["n"])
print(show(sorted) == show(expected))
print(show(many.sortBy(r => r["k"]).take(5)))
"#;
    let want = [
        "/2 Person-1/8 abcdefg/14 abcdefgh/13 abcdefgh/16 abcdefghi/15 e/4 e/12 person-/7 person-1/1 person-10/0 person-100/9 person-2/6 z/5 é/3 日/11 日本/10",
        "true",
        "true",
        "true",
        "shared-prefix-0/0 shared-prefix-0/50 shared-prefix-0/100 shared-prefix-0/150 shared-prefix-0/200",
    ];
    assert_eq!(run(source), want);
    if let Some(out) = run_asan_case_full(source, None, true, true, true) {
        assert_eq!(out, want);
    }
}

/// An element read takes no reference of its own when nothing can write the list before the value is
/// last read; replacing the element, the list, the field or the variable holding it in between keeps it.
#[test]
fn test_element_read_outlives_a_replaced_list() {
    let src = r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { toString } from "std/string"
import { at, push, length } from "std/array"
import { entries, values } from "std/object"

type R = { "n": String }
val call = (f: () => Null): Null => f()
type Box = { "items": (String | R)[] }

val fresh = (p: String): (String | R)[] => range(0, 4).map(i => "${p}-item-${i}")
var held = fresh("var")
val size = (v: String | R | Null): Int32 => if v is String then length(v) else 0

val element = (i: Int32): String =>
  val xs = fresh("element")
  val v = xs.at(i)
  xs[i] = "replaced"
  return "${toString(v)} ${toString(xs.at(i))}"

val field = (i: Int32): String =>
  val box: Box = { "items": fresh("field") }
  val v = box["items"].at(i)
  box["items"] = fresh("other")
  return "${toString(v)} ${toString(box["items"].at(i))}"

val variable = (i: Int32): String =>
  val v = held.at(i)
  held = fresh("second")
  return "${toString(v)} ${toString(held.at(i))}"

val callback = (i: Int32): String =>
  var xs = fresh("callback")
  val v = xs.at(i)
  call(() =>
    xs = fresh("after")
    return null)
  return "${toString(v)} ${toString(xs.at(i))}"

val global = (i: Int32): String =>
  val v = held.at(i)
  call(() =>
    held = fresh("third")
    return null)
  return "${toString(v)} ${toString(held.at(i))}"

val temporary = (i: Int32): Int32 => size(fresh("temporary").at(i))

val looped = (): Int32 =>
  val xs = fresh("loop")
  var total = 0
  range(0, 8).for(i =>
    val v = xs.at(i % 4)
    total = total + (if v is String then length(v) else 0)
    xs[(i + 1) % 4] = "x${i}")
  return total

val records = (): String =>
  val xs: (String | R)[] = [{ "n": "one" }, { "n": "two" }]
  val v = xs.at(0)
  val kept = xs.at(1)
  xs[0] = "gone"
  push(xs, "more")
  return "${toString(v)} ${toString(kept)} ${toString(xs)}"

print(element(1))
print(field(2))
print(variable(3))
print(callback(0))
print(global(1))
print(toString(temporary(2)))
print(toString(looped()))
print(records())

val indexed = (i: Int32): String =>
  val xs = fresh("index")
  val v = xs[i]
  val kept = if v is String then v else "none"
  xs[i] = "r"
  val w = xs[i]
  return "${kept} ${toString(w)}"

val inline = (i: Int32): String =>
  val xs: R[] = range(0, 4).map(n => { "n": "rec${n}" })
  var total = ""
  range(0, 6).for(n =>
    val v = xs.at(n)
    total = "${total} ${if v is Null then "none" else v["n"]}")
  val last = xs.at(i)
  xs[i] = { "n": "new" }
  return "${total} ${toString(last)} ${toString(xs.at(i))}"

val maps = (): String =>
  val m: { String: String | R } = {}
  range(0, 4).for(i => m["k${i}"] = "value${i}")
  var out = ""
  m.entries().for(([k, v]) => out = "${out} ${k}=${toString(v)}")
  m.values().for(v =>
    m["k0"] = "changed"
    out = "${out} ${toString(v)}")
  return out

print(indexed(1))
print(inline(2))
print(maps())
"##;
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, [
            r#"element-item-1 replaced"#,
            r#"field-item-2 other-item-2"#,
            r#"var-item-3 second-item-3"#,
            r#"callback-item-0 after-item-0"#,
            r#"second-item-1 third-item-1"#,
            r#"16"#,
            r#"25"#,
            r#"{"n": "one"} {"n": "two"} ["gone", {"n": "two"}, "more"]"#,
            r#"index-item-1 r"#,
            r#" rec0 rec1 rec2 rec3 none none {"n": "rec2"} {"n": "new"}"#,
            r#" k0=value0 k1=value1 k2=value2 k3=value3 value0 value1 value2 value3"#,
        ]);
    }
}

#[test]
fn test_element_read_held_across_no_write_takes_no_reference() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { at, length } from "std/array"
val f = (xs: String[], i: Int32): Int32 =>
  val v = xs.at(i)
  return if v is Null then 0 else length(v)
val g = (xs: (String | Int32)[], i: Int32): Boolean =>
  val v = xs[i]
  return v is Int32
print("${f(["ab"], 0)} ${g(["ab", 1], 1)}")
"#,
    );
    for (name, reader) in [("f", "@lin_array_at_borrow"), ("g", "@lin_array_borrow_value")] {
        let body = ir_function(&ir, name);
        assert!(body.contains(reader), "{name} takes a reference:\n{body}");
    }
}

// A row's pointer read from its slot may be held across writes to flat elements, and no further.
#[test]
fn a_row_read_from_a_list_of_lists_is_reread_when_a_write_can_change_it() {
    let source = r#"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, at, slice, length } from "std/array"
import { parse } from "std/yaml"
val grid = (n: Int32): Float64[][] => range(0, n).map(i => range(0, n).map(j => 1.0 * (i * 10 + j)))

val replaced = (n: Int32): Float64 =>
  val m = grid(n)
  val out = [0.0]
  range(0, n).for(i =>
    range(0, n).for(j =>
      out[0] = out[0] + m[i][j]
      if j == 1 then m[i] = range(0, n).map(k => 100.0 * (i + 1) + k)
      out[0] = out[0] + m[i][j] * 0.5
    )
  )
  return out[0]

val twoNames = (n: Int32): Float64[][] =>
  val row = range(0, n).map(j => 1.0 * j)
  val m: Float64[][] = [row, row, range(0, n).map(j => 0.0)]
  range(0, n).for(j =>
    m[0][j] = m[0][j] + m[1][j] + 1.0
    m[2][j] = m[1][j] * 2.0
  )
  return m

val grownOuter = (n: Int32): Float64 =>
  val m = grid(n)
  val out = [0.0]
  range(0, n).for(j =>
    m.push(range(0, n).map(k => 1.0 * (j + k)))
    m[1][j] = m[1][j] + m[n + j][j]
    out[0] = out[0] + m[1][j]
  )
  return out[0]

val grownRow = (n: Int32): Float64 =>
  val m = grid(n)
  val out = [0.0]
  range(0, 40).for(j =>
    m[1].push(1.0 * j)
    m[1][0] = m[1][0] + m[1][n + j]
    out[0] = out[0] + m[1][0] + m[1][j]
  )
  return out[0]

val flags = (n: Int32): Boolean[][] =>
  val m: Boolean[][] = range(0, n).map(i => range(0, n).map(j => false))
  range(0, n).for(i => range(0, n).for(j =>
    m[i][j] = (i + j) % 3 == 0
    if j > 0 then m[i][j - 1] = m[i][j] == m[0][j]
  ))
  return m

val words = (n: Int32): String =>
  val m: String[][] = range(0, n).map(i => range(0, n).map(j => "${i}${j}"))
  val seen: Float64[] = range(0, n).map(i => 0.0)
  var out = ""
  range(0, n).for(j =>
    seen[j] = seen[j] + 1.0
    out = "${out}${m[1][j]},"
    m[1] = range(0, n).map(k => "r${j}${k}")
  )
  return "${out}${seen}"

val emptied = (): String =>
  val none: Float64[][] = []
  val sliced: Float64[][] = [[1.0]].slice(1, 1)
  val out = [0.0]
  val seen: String[] = []
  range(0, 3).for(k =>
    seen.push("${none.at(0)} ${sliced.at(0)}")
    none.for(row => out[0] = out[0] + row[0])
    range(0, sliced.length()).for(j => out[0] = out[0] + sliced[0][j])
    range(0, none.length()).for(j => out[0] = out[0] + none[k][j])
  )
  return "${seen} ${out}"

val scaleRows = <T>(rows: T[][], next: (T, T) => T): T[][] =>
  range(0, rows.length()).for(i =>
    range(0, rows[i].length()).for(j => rows[i][j] = next(rows[i][j], rows[0][j]))
  )
  return rows

val viaAny = (): String =>
  val whole: AnyVal = [[1.5, 2.5], [3.5, 4.5]]
  val parsed: AnyVal = parse("[[1.5, 2.5], [3.5, 4.5]]")
  val ints: AnyVal = [[1.0, 2.0], [3, 4]]
  var out = ""
  [whole, parsed, ints].for(a =>
    if a is Float64[][] then
      out = "${out}${scaleRows(a, (x, first) => x * 2.0 + first)} ${a};"
    else
      out = "${out}no;"
  )
  return out

val pushedThroughAny = (): String =>
  val m: Float64[][] = [[1.0, 2.0], [3.0, 4.0]]
  val view: AnyVal = m[1]
  val out: String[] = []
  range(0, 3).for(k =>
    m[1][0] = m[1][0] + m[0][0]
    if view is AnyVal[] then view.push(k + 10)
    m[1][1] = m[1][1] + m[1][2 + k]
    out.push("${m[1]} ${view}")
  )
  return "${out}"

print("${replaced(6)}")
print("${twoNames(5)}")
print("${grownOuter(5)}")
print("${grownRow(4)}")
print("${flags(5)}")
print(words(4))
print(emptied())
print("${scaleRows(grid(3), (x, first) => x * 2.0 + first)}")
print("${scaleRows([[1, 2], [3, 4]], (x, first) => x * 3 + first)}")
print(viaAny())
print(pushedThroughAny())
"#;
    let want = vec![
        "14160.0",
        "[[1.0, 3.0, 5.0, 7.0, 9.0], [1.0, 3.0, 5.0, 7.0, 9.0], [2.0, 6.0, 10.0, 14.0, 18.0]]",
        "80.0",
        "11736.0",
        "[[true, true, true, true, false], [false, true, false, true, false], [true, false, false, false, true], [false, false, true, true, false], [false, true, false, true, false]]",
        "10,r01,r12,r23,[1.0, 1.0, 1.0, 1.0]",
        r#"["null null", "null null", "null null"] [0.0]"#,
        "[[0.0, 3.0, 6.0], [20.0, 25.0, 30.0], [40.0, 45.0, 50.0]]",
        "[[4, 8], [13, 20]]",
        "[[4.5, 7.5], [11.5, 16.5]] [[4.5, 7.5], [11.5, 16.5]];[[4.5, 7.5], [11.5, 16.5]] [[4.5, 7.5], [11.5, 16.5]];no;",
        r#"["[4.0, 14.0, 10.0] [4.0, 14.0, 10.0]", "[5.0, 25.0, 10.0, 11.0] [5.0, 25.0, 10.0, 11.0]", "[6.0, 37.0, 10.0, 11.0, 12.0] [6.0, 37.0, 10.0, 11.0, 12.0]"]"#,
    ];
    assert_eq!(run(source), want);
    assert!(build_ir(source).contains("linarray_slot"), "a row read carries the slot tag");
    if let Some(out) = run_asan_case(source, true, true) {
        assert_eq!(out, want);
    }
}

/// #1282: a nested literal is checked against a recursive list type through the type's name.
#[test]
fn test_a_nested_literal_fills_a_recursive_list_type() {
    let out = run(r#"import { print } from "std/io"
import { push } from "std/array"
type L = (L | Int32)[]
type J = J[] | Int32 | { String: J }
val root: L = [1, [2, [3, []]], []]
val x = root[1]
if x != null then
  if x is L then push(x, [9])
val json: J = [[1], { "a": [[2]] }]
print("${root} ${json}")
"#);
    assert_eq!(out, vec![r#"[1, [2, [3, []], [9]], []] [[1], {"a": [[2]]}]"#]);
}

// #1298: a tuple stored under a list type was the same array, so a push grew the tuple, and one of records was
// read with the list's packed element layout and corrupted memory.
#[test]
fn test_a_tuple_stored_under_a_list_type_is_a_new_list() {
    let out = run(r#"import { print } from "std/io"
import { push } from "std/array"
type A = { "n": Int32, "s": String }
type P = { "t": [A, A] }
type Q = { "t": A[] }
val texts: [String, String] = ["a", "b"]
val bound: String[] = texts
bound[0] = "z"
bound.push("c")
var later: String[] = []
later = texts
later.push("d")
val inField: { "t": String[] } = { "t": texts }
inField["t"].push("e")
val returned = (): String[] => texts
val got = returned()
got.push("f")
val maybe: String[] | Null = texts
if maybe != null then maybe.push("g")
print("${bound} ${later} ${inField} ${got} ${maybe} ${texts}")
val records: [A, A] = [{ "n": 1, "s": "one" }, { "n": 2, "s": "two" }]
val list: A[] = records
list[0]["n"] = 9
list.push({ "n": 3, "s": "three" })
print(list)
print(records)
val p: P = { "t": records }
val q: Q = p
q["t"].push({ "n": 4, "s": "four" })
print(q)
print(p)
"#);
    let records = "[{\"n\": 9, \"s\": \"one\"}, {\"n\": 2, \"s\": \"two\"}]";
    assert_eq!(out, [
        "[\"z\", \"b\", \"c\"] [\"a\", \"b\", \"d\"] {\"t\": [\"a\", \"b\", \"e\"]} [\"a\", \"b\", \"f\"] [\"a\", \"b\", \"g\"] [\"a\", \"b\"]".to_string(),
        "[{\"n\": 9, \"s\": \"one\"}, {\"n\": 2, \"s\": \"two\"}, {\"n\": 3, \"s\": \"three\"}]".to_string(),
        records.to_string(),
        "{\"t\": [{\"n\": 9, \"s\": \"one\"}, {\"n\": 2, \"s\": \"two\"}, {\"n\": 4, \"s\": \"four\"}]}".to_string(),
        format!("{{\"t\": {records}}}"),
    ]);
}

#[test]
fn test_a_tuple_written_into_a_list_slot_is_a_new_list() {
    let out = run(r#"import { print } from "std/io"
import { push, set, append } from "std/array"
type R = { "n": Int32, "s": String }
type H = { "xs": R[] | Null }
val t: [R, R] = [{ "n": 1, "s": "one" }, { "n": 2, "s": "two" }]
val w: [String, String] = ["a", "b"]
val num: [Int32, Int32] = [1, 2]
val pairs: [[String, String], [String, String]] = [w, w]
val grow = (l: R[] | Null) =>
  if l != null then l.push({ "n": 3, "s": "three" })

val mm: { String: R[] } = {}
var key = "k"
mm[key] = t
grow(mm["k"])
val xs: R[][] = [[]]
xs[0] = t
xs[0].push({ "n": 3, "s": "three" })
val h: H = { "xs": null }
h["xs"] = t
grow(h["xs"])
val l: String[][] = [[]]
l[0] = w
l.push(w)
l.push(w)
l.set(1, w)
l[0].push("c")
l[1].push("d")
val more = l.append(w)
more[3].push("e")
val mi: { String: Int32[] } = {}
mi["a"] = num
val b = mi["a"]
if b != null then b.push(3)
val mp: { String: [String, String][] } = {}
mp["a"] = pairs
val c = mp["a"]
if c != null then c.push(w)
val opt: R[] | Null = t
if opt != null then opt.push({ "n": 4, "s": "four" })
val both: R[] | String = t
if both is R[] then both.push({ "n": 5, "s": "five" })
print("${mm}")
print("${xs}")
print("${h}")
print("${l} ${more}")
print("${mi} ${mp}")
print("${opt}")
print("${both}")
print("${t}")
print("${w} ${num} ${pairs}")
"#);
    assert_eq!(out, [
        "{\"k\": [{\"n\": 1, \"s\": \"one\"}, {\"n\": 2, \"s\": \"two\"}, {\"n\": 3, \"s\": \"three\"}]}",
        "[[{\"n\": 1, \"s\": \"one\"}, {\"n\": 2, \"s\": \"two\"}, {\"n\": 3, \"s\": \"three\"}]]",
        "{\"xs\": [{\"n\": 1, \"s\": \"one\"}, {\"n\": 2, \"s\": \"two\"}, {\"n\": 3, \"s\": \"three\"}]}",
        "[[\"a\", \"b\", \"c\"], [\"a\", \"b\", \"d\"], [\"a\", \"b\"]] [[\"a\", \"b\", \"c\"], [\"a\", \"b\", \"d\"], [\"a\", \"b\"], [\"a\", \"b\", \"e\"]]",
        "{\"a\": [1, 2, 3]} {\"a\": [[\"a\", \"b\"], [\"a\", \"b\"], [\"a\", \"b\"]]}",
        "[{\"n\": 1, \"s\": \"one\"}, {\"n\": 2, \"s\": \"two\"}, {\"n\": 4, \"s\": \"four\"}]",
        "[{\"n\": 1, \"s\": \"one\"}, {\"n\": 2, \"s\": \"two\"}, {\"n\": 5, \"s\": \"five\"}]",
        "[{\"n\": 1, \"s\": \"one\"}, {\"n\": 2, \"s\": \"two\"}]",
        "[\"a\", \"b\"] [1, 2] [[\"a\", \"b\"], [\"a\", \"b\"]]",
    ]);
}

#[test]
fn test_a_tuple_stored_in_a_union_takes_the_member_that_accepts_it() {
    let out = run(r#"import { print } from "std/io"
import { push } from "std/array"
type Pair = [String, String]
type R = { "n": Int32, "s": String }
val t: Pair = ["a", "b"]
val x: Pair | String[] = t
if x is Pair then x[0] = "c"
print("${t} ${x}")
var v: String[] | Int32[] = []
v = t
match v
  is String[] => v.push("d")
  else => null
val y: String[] | Int32[] = t
match y
  is String[] => y.push("e")
  else => null
print("${t} ${v} ${y}")
type H = { "p": Pair | String[], "l": Int32[] | String[] }
val h: H = { "p": t, "l": t }
val hp = h["p"]
if hp is Pair then hp[1] = "f"
val hl = h["l"]
match hl
  is String[] => hl.push("g")
  else => null
print("${t} ${h}")
val ret = (): Int32[] | String[] => t
val r = ret()
match r
  is String[] => r.push("h")
  else => null
print("${t} ${r}")
val rs: [R, R] = [{ "n": 1, "s": "one" }, { "n": 2, "s": "two" }]
val both: String[] | R[] = rs
match both
  is R[] => both.push({ "n": 3, "s": "three" })
  else => null
val m: { String: Int32[] | R[] } = {}
m["a"] = rs
val ma = m["a"]
match ma
  is R[] => ma.push({ "n": 4, "s": "four" })
  else => null
print("${both} ${m}")
val l: (Int32[] | R[])[] = []
l.push(rs)
val l0 = l[0]
match l0
  is R[] => l0.push({ "n": 5, "s": "five" })
  else => null
print("${l} ${rs}")
"#);
    assert_eq!(out, [
        r#"["c", "b"] ["c", "b"]"#,
        r#"["c", "b"] ["c", "b", "d"] ["c", "b", "e"]"#,
        r#"["c", "f"] {"p": ["c", "f"], "l": ["c", "b", "g"]}"#,
        r#"["c", "f"] ["c", "f", "h"]"#,
        r#"[{"n": 1, "s": "one"}, {"n": 2, "s": "two"}, {"n": 3, "s": "three"}] {"a": [{"n": 1, "s": "one"}, {"n": 2, "s": "two"}, {"n": 4, "s": "four"}]}"#,
        r#"[[{"n": 1, "s": "one"}, {"n": 2, "s": "two"}, {"n": 5, "s": "five"}]] [{"n": 1, "s": "one"}, {"n": 2, "s": "two"}]"#,
    ]);
}

#[test]
fn test_a_tuple_returned_as_a_list_is_a_new_list() {
    let out = run(r#"import { print } from "std/io"
import { push } from "std/array"
import { toString } from "std/string"
type E = { "id": Int32 }
val g: [E] = [{ "id": 1 }]
val global = (): E[] => g
global()[0] = { "id": 9 }
print(toString(g))

val run = (): Null =>
  val t: [E] = [{ "id": 1 }]
  val ti: [Int32, Int32] = [1, 2]
  val ts: [String] = ["a"]
  val f = (): E[] => t
  val fi = (): Int32[] => ti
  val fs = (): String[] => ts
  f()[0] = { "id": 9 }
  fi()[0] = 9
  fs()[0] = "z"
  val multi = (): E[] =>
    print("in multi")
    return t
  multi()[0] = { "id": 8 }
  val arm = (b: Boolean): E[] => if b then t else []
  arm(true)[0] = { "id": 7 }
  val marm = (n: Int32): String[] =>
    match n
      is 1 => ts
      else => []
  marm(1)[0] = "y"
  val early = (b: Boolean): E[] | Null =>
    if b then return t
    return null
  val got = early(true)
  if got != null then got[0] = { "id": 6 }
  val l: E[][] = []
  l.push(t)
  l[0][0] = { "id": 5 }
  print("${toString(t)} ${ti} ${ts}")
  return null

run()
"#);
    assert_eq!(out, [
        r#"[{"id": 1}]"#,
        r#"in multi"#,
        r#"[{"id": 1}] [1, 2] ["a"]"#,
    ]);
}

// #1311: a flat list reached through `AnyVal` takes a whole in-range float, as any other integer slot
// does, and every number of another width.
#[test]
fn test_a_flat_list_written_through_anyval_converts_numbers_to_its_element_type() {
    let out = run_rc_strict(r#"import { print } from "std/io"
import { push } from "std/array"
val ns: Int32[] = [1, 2]
val us: UInt8[] = [1]
val ls: UInt64[] = [1u64]
val ws: UInt32[] = [1u32]
val ds: Float64[] = [1.5]
val bs: Boolean[] = [true]
val put = (x: AnyVal, v: AnyVal): Null =>
  x[0] = v
  push(x, v)
  return null
put(ns, 9.0)
put(us, 255.0)
put(ls, 4000000000000000000.0)
put(ws, 8u16)
put(ds, 5i64)
put(bs, false)
print("${ns} ${us} ${ls} ${ws} ${ds} ${bs}")
"#);
    assert_eq!(out, vec!["[9, 2, 9] [255, 255] [4000000000000000000, 4000000000000000000] [8, 8] [5.0, 5.0] [false, false]"]);
    for (value, message) in [("2.5", "Int8 cannot hold 2.5"), ("200.0", "Int8 cannot hold 200.0")] {
        for write in ["l[0] = v", "push(l, v)"] {
            let err = run_expect_err(&format!(
                "import {{ print }} from \"std/io\"\nimport {{ push }} from \"std/array\"\nval xs: Int8[] = [1]\nval l: AnyVal = xs\nval v: AnyVal = {value}\n{write}\nprint(xs)\n"
            ));
            assert!(err.contains(message), "{write}: {err}");
        }
    }
}

#[test]
fn test_a_tuple_of_mixed_types_is_stored_under_a_wider_list_as_a_copy() {
    let out = run(r#"import { print } from "std/io"
import { push, set } from "std/array"
val p: [String, Int32] = ["a", 1]
val xs: (String | Int32)[] = p
xs.push("c")
xs.push(2)
val q: [Int32, Int32] = [1, 2]
val ys: (Int32 | String)[] = q
ys.push("x")
val zs: Int64[] = q
zs[0] = 9000000000
var later: (String | Int32)[] = []
later = p
later.push("d")
val inField: { "t": (String | Int32)[] } = { "t": p }
inField["t"].push("e")
val returned = (): (String | Int32)[] => p
val got = returned()
got.push("f")
val ret2 = (b: Boolean): (String | Int32)[] =>
  if b then return p
  return []
val tail = (b: Boolean): (String | Int32)[] => if b then p else []
val tm = tail(true)
tm.push("t")
val maybe: (String | Int32)[] | Null = p
if maybe != null then maybe.push("g")
val arm: (String | Int32)[] = if true then p else []
val nested: (String | Int32)[][] = [p, p]
type A = { "n": Int32 }
type B = { "s": String }
val r: [A, B] = [{ "n": 1 }, { "s": "s" }]
val rs: (A | B)[] = r
rs.push({ "n": 2 })
var st: { "t": (String | Int32)[] } = { "t": [] }
st["t"] = p
val fs: Float64[] = q
val two: Boolean[] | (String | Int32)[] = p
val mm: { String: (String | Int32)[] } = {}
mm["a"] = p
print("${xs} ${ys} ${zs} ${later} ${inField} ${got} ${ret2(true)} ${tm} ${maybe}")
print("${arm} ${nested} ${rs} ${st} ${fs} ${two} ${mm} ${p} ${q} ${r}")
"#);
    assert_eq!(out, [
        r#"["a", 1, "c", 2] [1, 2, "x"] [9000000000, 2] ["a", 1, "d"] {"t": ["a", 1, "e"]} ["a", 1, "f"] ["a", 1] ["a", 1, "t"] ["a", 1, "g"]"#,
        r#"["a", 1] [["a", 1], ["a", 1]] [{"n": 1}, {"s": "s"}, {"n": 2}] {"t": ["a", 1]} [1.0, 2.0] ["a", 1] {"a": ["a", 1]} ["a", 1] [1, 2] [{"n": 1}, {"s": "s"}]"#,
    ]);
}

#[test]
fn test_a_list_of_tuples_is_not_a_wider_list_of_lists() {
    let (ok, msg) = check_source(r#"val m: [[String, Int32]] = [["a", 1]]
val l: (String | Int32)[][] = m
"#);
    assert!(!ok && msg.contains("(String | Int32)[][]"), "{msg}");
}

#[test]
fn test_steps_over_windows_of_a_number_list_in_either_storage() {
    let json_path = scratch("window_storage.json");
    let src = r#"import { print } from "std/io"
import { writeFile, readJson } from "std/fs"
import { toString } from "std/string"
import { map, for, reduce, some, sliding, range } from "std/iter"
import { chunk, sum } from "std/array"
type Row = Float64[]
val run = (xs: Float64[]): Null =>
  var t = 0.0
  xs.sliding(2).for(w => t = t + w[0] * 10.0 + w[1])
  print(t)
  print(xs.chunk(2).map(w => sum(w)))
  print(xs.sliding(2).map(w => sum(w)).sum())
  print(xs.sliding(2).map(w => w[1]).map(x => x * 2.0))
  print(xs.sliding(3).reduce(0.0, (a, w) => a + sum(w)))
  print(xs.sliding(3).some(w => w[0] == 2.5))
  return null
writeFile("JSONPATH", "{\"row\": [1.5, 2.5, 3.5, 4.5]}")
val doc: AnyVal = readJson("JSONPATH")
val raw: AnyVal = doc["row"]
match raw
  is Row => run(raw)
  else => print("no row")
run(range(0, 4).map(i => 1.5))
run([])
"#
    .replace("JSONPATH", json_path.to_str().unwrap());
    let expected = "85.5\n[4.0, 8.0]\n18.0\n[5.0, 7.0, 9.0]\n18.0\ntrue\n\
                    49.5\n[3.0, 3.0]\n9.0\n[3.0, 3.0, 3.0]\n9.0\nfalse\n\
                    0.0\n[]\n0.0\n[]\n0.0\nfalse";
    let want: Vec<&str> = expected.split('\n').collect();
    assert_eq!(run_rc_strict(&src), want);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, want);
    }
}

// #1298: a tuple given to a list parameter was the same array, so a callee could grow it.
#[test]
fn test_a_tuple_passed_to_a_function_that_adds_to_the_list_does_not_compile() {
    for (callee, name) in [
        ("val f = (xs: String[]): Null => push(xs, \"z\")", "f"),
        ("val g = (xs: String[]): Null => push(xs, \"z\")\nval f = (xs: String[]): Null => g(xs)", "f"),
        ("val f = (xs: String[]): Null =>\n  val ys = xs\n  if length(ys) > 9 then push(ys, \"z\")", "f"),
        ("val f = <T>(xs: T[]): Null => push(xs, xs[0])", "f"),
        ("val f = push", "f"),
    ] {
        let (ok, msg) = check_source(&format!(
            "import {{ push, length }} from \"std/array\"\n{callee}\nval main = (): Null =>\n  val t: [String, String] = [\"a\", \"b\"]\n  {name}(t{})\n",
            if callee == "val f = push" { ", \"z\"" } else { "" }
        ));
        assert!(!ok && msg.contains("whose length is fixed") && msg.contains("val list: String[] = t"), "{callee}: {msg}");
    }
}

#[test]
fn test_a_write_into_the_copy_of_a_number_tuple_does_not_compile() {
    for call in ["f(n)", "set(n, 0, 9)"] {
        let (ok, msg) = check_source(&format!(
            "import {{ set }} from \"std/array\"\nval f = (xs: Int32[]): Null => xs[0] = 9\nval main = (): Null =>\n  val n: [Int32, Int32] = [1, 2]\n  {call}\n"
        ));
        assert!(!ok && msg.contains("the write would not reach `n`"), "{call}: {msg}");
    }
}

#[test]
fn test_a_tuple_passed_to_a_list_parameter_is_copied_when_kept_and_written_through_otherwise() {
    let out = run(r#"import { print } from "std/io"
import { set, length, sort } from "std/array"
var held: String[] = []
val keep = (xs: String[]): Null => held = xs
val back = (xs: String[]): String[] => xs
val boxed = (xs: String[]): { "l": String[] } => { "l": xs }
val closes = (xs: String[]): () => String => () => xs[0]
val write = (xs: String[]): Null => set(xs, 0, "w")
val writeKeep = (xs: String[]): String[] =>
  xs[1] = "k"
  return xs
val read = (xs: Int32[]): Int32 => xs[0] + length(xs)
val rows = (xs: { "n": Int32 }[]): Null => xs[0]["n"] = 5

val main = (): Null =>
  val t: [String, String] = ["a", "b"]
  keep(t)
  val b = back(t)
  val o = boxed(t)
  val c = closes(t)
  t[0] = "changed"
  print("${held} ${b} ${o} ${c()} ${t}")
  write(t)
  val same = writeKeep(t)
  print("${t} ${same}")
  val n: [Int32, Int32] = [1, 2]
  print("${read(n)} ${sort(n, (p, q) => q - p)} ${n}")
  val r: [{ "n": Int32 }, { "n": Int32 }] = [{ "n": 1 }, { "n": 2 }]
  rows(r)
  print("${r}")

main()
"#);
    assert_eq!(
        out,
        vec![r#"["a", "b"] ["a", "b"] {"l": ["a", "b"]} a ["changed", "b"]"#, r#"["w", "k"] ["w", "k"]"#, "3 [2, 1] [1, 2]", r#"[{"n": 5}, {"n": 2}]"#]
    );
}

#[test]
fn test_a_function_value_that_grows_a_tuple_faults() {
    for (ty, value, extra) in [("String", r#"["a", "b"]"#, r#""z""#), ("Int32", "[1, 2]", "3"), ("Float64", "[1.0, 2.0]", "3.0")] {
        let src = format!(
            "import {{ print }} from \"std/io\"\nimport {{ push, set }} from \"std/array\"\nimport {{ async, await }} from \"std/async\"\nval grow = (xs: {ty}[]): Null => push(xs, {extra})\nval write = (xs: {ty}[]): Null => set(xs, 0, {extra})\nval apply = (f: ({ty}[]) => Null, xs: {ty}[]): Null => f(xs)\nval main = (): Null =>\n  val t: [{ty}, {ty}] = {value}\n  apply(write, t)\n  val r = await(async(() => apply(grow, t)))\n  if r is Error then print(\"refused\")\n  apply(grow, t)\n\nmain()\n"
        );
        let stderr = run_expecting_fault(&src);
        assert!(stderr.contains("cannot grow a tuple"), "{ty}: {stderr}");
    }
}

const LIST_REMOVE_INSERT_SRC: &str = r##"import { print } from "std/io"
import { range, for, map, filter, reduce, some, find, drop } from "std/iter"
import { toString } from "std/string"
import { length, push, pop, removeAt, insertAt, arrayAllocateFilled } from "std/array"
import { async, await, frozen } from "std/async"

type R = { "n": Int32, "s": String }
type P = { "n": Int32, "f": Float64 }
type S = { "type": "a", "s": String } | { "type": "b", "n": Int32[] }
type U = String | Int32 | Int32[]

val exercise = <T>(make: (Int32) => T): String =>
  var xs: T[] = []
  range(0, 8).for(i => push(xs, make(i)))
  val held = xs
  val a = xs.pop()
  val b = xs.removeAt(0)
  val c = xs.removeAt(2)
  val d = xs.removeAt(-2)
  val none = xs.removeAt(99)
  val out = "${toString(a)} ${toString(b)} ${toString(c)} ${toString(d)} ${toString(none)}"
  xs.insertAt(0, make(10))
  xs.insertAt(2, make(11))
  xs.insertAt(length(xs), make(12))
  xs.insertAt(-1, make(13))
  xs.insertAt(0, xs[3])
  xs.insertAt(2, xs[0])
  range(0, 3).for(i => xs = xs.drop(1))
  xs.insertAt(0, make(14))
  xs.insertAt(0, make(15))
  val e = xs.removeAt(0)
  val f = xs.removeAt(1)
  val g = xs.pop()
  range(0, 40).for(i => push(xs, make(20 + i)))
  range(0, 42).for(i => xs.removeAt(0))
  xs.insertAt(0, make(16))
  var drained = ""
  range(0, 8).for(i => drained = "${drained}${toString(xs.pop())};")
  return "${out} ${toString(e)} ${toString(f)} ${toString(g)} ${drained} ${toString(xs)} ${toString(held)}"

val word = (i: Int32): String => "w${i}"
val number = (i: Int32): Float64 => i * 1.5
val whole = (i: Int32): Int32 => i
val flag = (i: Int32): Boolean => i % 3 == 0
val record = (i: Int32): R => { "n": i, "s": "r${i}" }
val point = (i: Int32): P => { "n": i, "f": i * 0.5 }
val sum = (i: Int32): S => if i % 2 == 0 then { "type": "a", "s": "w${i}" } else { "type": "b", "n": [i] }
val union = (i: Int32): U => if i % 3 == 0 then "u${i}" else if i % 3 == 1 then i else [i]
val nested = (i: Int32): String[] => ["n${i}"]
val nullable = (i: Int32): String | Null => if i % 2 == 0 then "v${i}" else null
val loose = (i: Int32): AnyVal => if i % 2 == 0 then "x${i}" else { "k": i }

val drained = (): Null =>
  val xs: Int32[] = []
  range(0, 100).for(i => push(xs, i))
  var total = 0
  var i = 0
  range(0, 200).for(n =>
    if i < length(xs) then
      total = total + xs[i] + (if xs.pop() is Int32 then 1 else 0)
      i = i + 1
  )
  print("${total} ${i} ${length(xs)}")
  return null

val elided = (): Null =>
  val fixed = arrayAllocateFilled(6, 7)
  fixed.pop()
  fixed.removeAt(0)
  var total = 0
  range(0, length(fixed)).for(i => total = total + fixed[i])
  print("${total} ${length(fixed)}")
  return null

val shared: String[] = frozen(["f", "g"])

val main = (): Null =>
  print(exercise(word))
  print(exercise(number))
  print(exercise(whole))
  print(exercise(flag))
  print(exercise(record))
  print(exercise(point))
  print(exercise(sum))
  print(exercise(union))
  print(exercise(nested))
  print(exercise(nullable))
  print(exercise(loose))
  drained()
  elided()
  val job = async(() =>
    val mine: R[] = [record(1), record(2), record(3)]
    mine.insertAt(1, record(4))
    val last = mine.pop()
    return "${toString(last)} ${toString(mine)}")
  val r = job.await()
  print(if r is Error then "error" else r)
  return null

main()
"##;

const LIST_REMOVE_INSERT_OUT: &str = r##"w7 w0 w3 w5 null w15 w1 w12 w59;w58;w57;w56;w16;null;null;null; [] ["w2", "w10", "w2", "w1", "w11", "w2", "w4", "w6", "w13", "w12"]
10.5 0.0 4.5 7.5 null 22.5 1.5 18.0 88.5;87.0;85.5;84.0;24.0;null;null;null; [] [3.0, 15.0, 3.0, 1.5, 16.5, 3.0, 6.0, 9.0, 19.5, 18.0]
7 0 3 5 null 15 1 12 59;58;57;56;16;null;null;null; [] [2, 10, 2, 1, 11, 2, 4, 6, 13, 12]
false true true false null true false true false;false;true;false;false;null;null;null; [] [false, false, false, false, false, false, false, true, false, true]
{"n": 7, "s": "r7"} {"n": 0, "s": "r0"} {"n": 3, "s": "r3"} {"n": 5, "s": "r5"} null {"n": 15, "s": "r15"} {"n": 1, "s": "r1"} {"n": 12, "s": "r12"} {"n": 59, "s": "r59"};{"n": 58, "s": "r58"};{"n": 57, "s": "r57"};{"n": 56, "s": "r56"};{"n": 16, "s": "r16"};null;null;null; [] [{"n": 2, "s": "r2"}, {"n": 10, "s": "r10"}, {"n": 2, "s": "r2"}, {"n": 1, "s": "r1"}, {"n": 11, "s": "r11"}, {"n": 2, "s": "r2"}, {"n": 4, "s": "r4"}, {"n": 6, "s": "r6"}, {"n": 13, "s": "r13"}, {"n": 12, "s": "r12"}]
{"n": 7, "f": 3.5} {"n": 0, "f": 0.0} {"n": 3, "f": 1.5} {"n": 5, "f": 2.5} null {"n": 15, "f": 7.5} {"n": 1, "f": 0.5} {"n": 12, "f": 6.0} {"n": 59, "f": 29.5};{"n": 58, "f": 29.0};{"n": 57, "f": 28.5};{"n": 56, "f": 28.0};{"n": 16, "f": 8.0};null;null;null; [] [{"n": 2, "f": 1.0}, {"n": 10, "f": 5.0}, {"n": 2, "f": 1.0}, {"n": 1, "f": 0.5}, {"n": 11, "f": 5.5}, {"n": 2, "f": 1.0}, {"n": 4, "f": 2.0}, {"n": 6, "f": 3.0}, {"n": 13, "f": 6.5}, {"n": 12, "f": 6.0}]
{"type": "b", "n": [7]} {"type": "a", "s": "w0"} {"type": "b", "n": [3]} {"type": "b", "n": [5]} null {"type": "b", "n": [15]} {"type": "b", "n": [1]} {"type": "a", "s": "w12"} {"type": "b", "n": [59]};{"type": "a", "s": "w58"};{"type": "b", "n": [57]};{"type": "a", "s": "w56"};{"type": "a", "s": "w16"};null;null;null; [] [{"type": "a", "s": "w2"}, {"type": "a", "s": "w10"}, {"type": "a", "s": "w2"}, {"type": "b", "n": [1]}, {"type": "b", "n": [11]}, {"type": "a", "s": "w2"}, {"type": "a", "s": "w4"}, {"type": "a", "s": "w6"}, {"type": "b", "n": [13]}, {"type": "a", "s": "w12"}]
7 u0 u3 [5] null u15 1 u12 [59];58;u57;[56];16;null;null;null; [] [[2], 10, [2], 1, [11], [2], 4, "u6", 13, "u12"]
["n7"] ["n0"] ["n3"] ["n5"] null ["n15"] ["n1"] ["n12"] ["n59"];["n58"];["n57"];["n56"];["n16"];null;null;null; [] [["n2"], ["n10"], ["n2"], ["n1"], ["n11"], ["n2"], ["n4"], ["n6"], ["n13"], ["n12"]]
null v0 null null null null null v12 null;v58;null;v56;v16;null;null;null; [] ["v2", "v10", "v2", null, null, "v2", "v4", "v6", null, "v12"]
{"k": 7} x0 {"k": 3} {"k": 5} null {"k": 15} {"k": 1} x12 {"k": 59};x58;{"k": 57};x56;x16;null;null;null; [] ["x2", "x10", "x2", {"k": 1}, {"k": 11}, "x2", "x4", "x6", {"k": 13}, "x12"]
1275 50 50
28 4
{"n": 3, "s": "r3"} [{"n": 1, "s": "r1"}, {"n": 4, "s": "r4"}, {"n": 2, "s": "r2"}]"##;

/// `pop`, `removeAt` and `insertAt` over every element representation, with and without free slots in
/// front of the elements.
#[test]
fn test_pop_remove_at_and_insert_at_over_every_element_kind() {
    let expected: Vec<&str> = LIST_REMOVE_INSERT_OUT.lines().collect();
    assert_eq!(run_rc_exact(LIST_REMOVE_INSERT_SRC), expected);
    if let Some(out) = run_asan_case(LIST_REMOVE_INSERT_SRC, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_a_list_shortened_by_the_callback_walking_it_is_not_read_past_its_end() {
    let mut src = String::from(
        "import { print } from \"std/io\"\nimport { range, for, map, filter, reduce, some, find, flatMap, takeWhile, zipWith } from \"std/iter\"\nimport { toString } from \"std/string\"\nimport { length, push, pop, sort, partition, minBy } from \"std/array\"\nimport { async, await } from \"std/async\"\n\nval eight = (): String[] =>\n  val xs: String[] = []\n  range(0, 8).for(i => push(xs, \"w${i}\"))\n  return xs\n\n",
    );
    let walks = [
        "a.for(x =>\n      a.pop()\n      return null)",
        "a.map(x =>\n      a.pop()\n      return x)",
        "a.filter(x =>\n      a.pop()\n      return true)",
        "a.reduce(0, (n, x) =>\n      a.pop()\n      return n)",
        "a.some(x =>\n      a.pop()\n      return false)",
        "a.find(x =>\n      a.pop()\n      return false)",
        "a.flatMap(x =>\n      a.pop()\n      return [x, x])",
        "a.takeWhile(x =>\n      a.pop()\n      return true)",
        "a.partition(x =>\n      a.pop()\n      return true)",
        "a.minBy(x =>\n      a.pop()\n      return 1)",
        "a.zipWith(a, (x, y) =>\n      a.pop()\n      return x)",
    ];
    for (i, walk) in walks.iter().enumerate() {
        src += &format!("val walk{i} = (): Null =>\n  val r = await(async(() =>\n    val a = eight()\n    {walk}\n    return 0))\n  print(if r is Error then r[\"message\"] else \"stopped\")\n  return null\n\n");
    }
    src += "val main = (): Null =>\n";
    for i in 0..walks.len() {
        src += &format!("  walk{i}()\n");
    }
    src += "  return null\n\nmain()\n";
    let expected = vec!["Runtime error: array index 4 out of bounds (len 4)"; walks.len()];
    assert_eq!(run(&src), expected);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_insert_at_outside_the_list_faults() {
    for (at, len) in [(2, 1), (-3, 1)] {
        let src = format!(
            "import {{ insertAt }} from \"std/array\"\nval main = (): Null =>\n  val xs = [\"a\"]\n  xs.insertAt({at}, \"b\")\n  return null\n\nmain()\n"
        );
        let stderr = run_expecting_fault(&src);
        assert!(stderr.contains(&format!("array index {at} out of bounds (len {len})")), "{stderr}");
    }
}

#[test]
fn test_removing_from_and_inserting_into_a_tuple_is_refused() {
    let err = run_expect_err(
        "import { pop, removeAt, insertAt } from \"std/array\"\nval main = (): Null =>\n  val t: [String, String] = [\"a\", \"b\"]\n  t.pop()\n  t.removeAt(0)\n  t.insertAt(0, \"c\")\n  return null\n\nmain()\n",
    );
    for message in ["'pop' removes from", "'removeAt' removes from", "'insertAt' adds to"] {
        assert!(err.contains(message), "{message}: {err}");
    }
}

/// A list resized through another name has no trusted length: indexing a second list up to the new
/// length, or the resized one at an index it has lost, faults.
#[test]
fn test_a_list_resized_through_another_name_keeps_its_bounds_checks() {
    let grows = [
        "  push(a, 1)",
        "  grow(a)",
        "  val r = { \"xs\": a }\n  push(r[\"xs\"], 1)",
        "  val c = a\n  push(c, 1)",
        "  val v: AnyVal = a\n  if v is Int32[] then push(v, 1)",
        "  val f = () => push(a, 1)\n  val ig = f()",
        "  val rows = [a]\n  push(rows[0], 1)",
    ];
    for grow in grows {
        let src = format!(
            "import {{ print }} from \"std/io\"\nimport {{ range, for }} from \"std/iter\"\nimport {{ push, length, arrayAllocateFilled }} from \"std/array\"\nimport {{ toString }} from \"std/string\"\nval grow = (xs: Int32[]): Null => push(xs, 1)\nval main = (): Null =>\n  val a = arrayAllocateFilled(3, 1)\n  val b = arrayAllocateFilled(3, 2)\n{grow}\n  var total = 0\n  range(0, length(a)).for(i => total = total + b[i])\n  print(toString(total))\n  return null\n\nmain()\n"
        );
        let stderr = run_expecting_fault(&src);
        assert!(stderr.contains("array index 3 out of bounds (len 3)"), "{grow}: {stderr}");
    }
    let written = "import { range, for } from \"std/iter\"\nimport { push, length, arrayAllocateFilled } from \"std/array\"\nval a = arrayAllocateFilled(3, 1)\nval b = arrayAllocateFilled(3, 2)\nval main = (): Null =>\n  push(a, 1)\n  range(0, length(a)).for(i => b[i] = 7)\n  return null\n\nmain()\n";
    let stderr = run_expecting_fault(written);
    assert!(stderr.contains("array index 3 out of bounds (len 3)"), "{stderr}");

    let proj = TempProject::new("bounds_resize", &[(
        "lib.lin",
        "import { pop } from \"std/array\"\nexport val shorten = (xs: Int32[]): Null =>\n  val ig = xs.pop()\n  return null\n",
    )]);
    let shrinks = ["  val ig = a.pop()", "  val c = a\n  val ig = c.removeAt(0)", "  shorten(a)", "  val v: AnyVal = a\n  if v is Int32[] then shorten(v)"];
    for shrink in shrinks {
        let src = format!(
            "import {{ print }} from \"std/io\"\nimport {{ pop, removeAt, arrayAllocateFilled }} from \"std/array\"\nimport {{ toString }} from \"std/string\"\nimport {{ shorten }} from \"{}\"\nval main = (): Null =>\n  val a = arrayAllocateFilled(3, 1)\n{shrink}\n  print(toString(a[2]))\n  return null\n\nmain()\n",
            proj.path("lib")
        );
        let stderr = run_expecting_fault(&src);
        assert!(stderr.contains("array index 2 out of bounds (len 2)"), "{shrink}: {stderr}");
    }
}

/// Popping one list leaves reads of other lists without their bounds checks.
#[test]
fn test_resizing_one_list_keeps_the_elision_of_others() {
    let proven = |extra: &str| -> u64 {
        let src = format!(
            "import {{ print }} from \"std/io\"\nimport {{ push, pop, set }} from \"std/array\"\nimport {{ toString }} from \"std/string\"\nval x: Float64[] = [1.0, 2.0, 3.0, 4.0, 5.0]\nval vx: Float64[] = [0.0, 0.0, 0.0, 0.0, 0.0]\nval pairs = (i: Int32, j: Int32): Float64 =>\n  if i >= 4 then\n    return 0.0\n  else if j >= 5 then\n    return pairs(i + 1, i + 2)\n  else\n    val dx = x[i] - x[j]\n    vx.set(i, vx[i] - dx)\n    vx.set(j, vx[j] + dx)\n    return dx + pairs(i, j + 1)\n\nval main = (): Null =>\n  val total = pairs(0, 1)\n{extra}  print(toString(total + vx[0]))\n  return null\n\nmain()\n"
        );
        let ws = workspace_root();
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let src_path = ws.join(format!("target/lin_test_{id}.lin"));
        let bin_path = ws.join(format!("target/lin_test_{id}"));
        fs::write(&src_path, src).unwrap();
        let out = lin_cmd()
            .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
            .env("LIN_DEBUG_BOUNDS", "1")
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin binary");
        let _ = fs::remove_file(&src_path);
        let _ = fs::remove_file(&bin_path);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stderr)
            .lines()
            .filter_map(|l| l.strip_prefix("[bounds_elide] total proven_inbounds: "))
            .map(|n| n.parse::<u64>().unwrap())
            .sum()
    };
    let alone = proven("");
    assert!(alone > 0, "the reads of the module tables should be proven in bounds");
    let beside = proven("  val stack: Int32[] = []\n  push(stack, 1)\n  val ig = stack.pop()\n");
    assert!(beside >= alone, "{alone} alone, {beside} beside a popped list");
}

const SORT_BY_COLUMNS: &str = r#"import { print } from "std/io"
import { toString, join } from "std/string"
import { sortBy, push, length } from "std/array"
import { range, map, for, take } from "std/iter"

type P = { "id": Int32, "name": String, "age": Int32, "big": Int64, "score": Float64, "done": Boolean, "maybe": Int32 | Null }

val inf = 1.0e308 * 10.0
val nan = inf - inf
val scores: Float64[] = [nan, -0.0, 0.0, inf, -inf, 1.5]
val names = ["", "a", "ab", "abcdefgh", "abcdefghi", "é"]
val ages: Int32[] = [-2147483648, 2147483647, 0, -1, 5]

val make = (n: Int32): P[] =>
  return range(0, n).map((i): P =>
    val big: Int64 = i % 3
    val maybe: Int32 | Null = if i % 4 == 0 then null else i % 3
    return { "id": i, "name": names[(i * 5) % 6], "age": ages[(i * 3) % 5], "big": big + 9007199254740992, "score": scores[(i * 7) % 6], "done": i % 2 == 0, "maybe": maybe })

val show = (xs: P[]): String => xs.map(p => toString(p["id"])).join(",")

val byName = (p: P) => [p["name"], -p["age"]]
val byDone = (p: P) => [!p["done"], p["age"]]
val byFresh = (p: P) => ["n${toString(p["age"] % 3)}", p["name"]]
val byMixed = (p: P) => [p["big"], p["score"]]
val byScore = (p: P) => [-p["score"], p["id"] % 3]
val byMaybe = (p: P) => [p["maybe"], p["name"]]

val check = (n: Int32) =>
  val xs = make(n)
  print("${show(xs.sortBy(p => [p["name"], -p["age"]]))} ${show(xs.sortBy(byName))}")
  print("${show(xs.sortBy(p => [!p["done"], p["age"]]))} ${show(xs.sortBy(byDone))}")
  print("${show(xs.sortBy(p => ["n${toString(p["age"] % 3)}", p["name"]]))} ${show(xs.sortBy(byFresh))}")
  print("${show(xs.sortBy(p => [p["big"], p["score"]]))} ${show(xs.sortBy(byMixed))}")
  print("${show(xs.sortBy(p => [-p["score"], p["id"] % 3]))} ${show(xs.sortBy(byScore))}")
  print("${show(xs.sortBy(p => [p["maybe"], p["name"]]))} ${show(xs.sortBy(byMaybe))}")
  print("${show(xs.sortBy(p => [p["name"], -p["age"]]).take(2))} ${show(xs.sortBy(byName).take(2))}")

check(0)
check(1)
check(30)

var calls: Int32 = 0
val writes = make(8)
val order = writes.sortBy(p =>
  calls = calls + 1
  print("key ${toString(p["id"])}")
  val before = p["name"]
  p["name"] = "w${toString(7 - p["id"])}"
  writes[(p["id"] + 1) % 8] = writes[p["id"]]
  return [before, p["name"]])
print("${toString(calls)} ${show(order)} ${show(writes)}")
"#;

/// A `sortBy` whose key function ends in a list literal keeps each part in a list of its own, with the
/// order, calls and writes of sorting by the lists.
#[test]
fn test_sort_by_a_list_key_orders_column_by_column() {
    let out = run(SORT_BY_COLUMNS);
    for line in &out[..21] {
        let (columns, lists) = line.split_once(' ').expect("two results");
        assert_eq!(columns, lists);
    }
    assert_eq!(out[7], "0 0");
    assert_eq!(out[21], "key 0");
    if let Some(asan) = run_asan_case_full(SORT_BY_COLUMNS, None, true, true, true) {
        assert_eq!(asan, out);
    }
    let ir = build_ir(SORT_BY_COLUMNS);
    assert!(ir.contains("call ptr @lin_sort_columns("), "the key lists were built:\n{}", ir_function(&ir, "check"));
}

/// A call whose result is not read skips building it, and `pop`/`removeAt` move the element out: the
/// list, the side effects and the element count are as if the value had been built and dropped.
fn unread_removals_prog(n: u32) -> String {
    format!(
        r##"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ toString }} from "std/string"
import {{ length, push, pop, removeAt, at }} from "std/array"

type R = {{ "n": Int32, "s": String }}
type U = String | Int32 | Int32[]

val shorten = <T>(make: (Int32) => T): String =>
  val xs: T[] = []
  range(0, 8).for(i => push(xs, make(i)))
  xs.pop()
  xs.removeAt(0)
  xs.removeAt(-2)
  xs.removeAt(99)
  xs.removeAt(-99)
  val kept = xs.pop()
  range(0, 9).for(i => xs.pop())
  return "${{toString(kept)}} ${{toString(xs)}}"

var seen = 0

val peek = (xs: String[]): String | Null =>
  seen = seen + 1
  return xs.at(0)

val word = (i: Int32): String => "w${{i}}"

val once = (): String =>
  val xs = [word(1), word(2)]
  peek(xs)
  val first = peek(xs)
  peek(xs)
  return "${{toString(first)}} ${{seen}} ${{shorten(word)}} ${{shorten((i: Int32): R => {{ "n": i, "s": "r${{i}}" }})}} ${{shorten((i: Int32): U => if i % 2 == 0 then "u${{i}}" else [i])}} ${{shorten((i: Int32): Int32 | Null => i)}}"

var out = ""
range(0, {n}).for(i => out = once())
print(out)
"##
    )
}

#[test]
fn test_unread_and_moved_out_list_removals() {
    let out = run_rc_exact(&unread_removals_prog(1));
    assert_eq!(out, [r#"w1 3 w6 [] {"n": 6, "s": "r6"} [] u6 [] 6 []"#]);
    assert_no_per_call_leak(unread_removals_prog, "unread_removals");
    let _ = run_asan_case(&unread_removals_prog(20), true, true);
}

#[test]
fn test_an_unread_pop_of_a_read_only_copy_still_faults() {
    let src = "import { pop } from \"std/array\"\nval t: [String, String] = [\"a\", \"b\"]\nval f = (xs: String[]): Null =>\n  xs.pop()\n  return null\nval x: AnyVal = t\nmatch x\n  is String[] => f(x)\n  else => null\n";
    let stderr = run_expecting_fault(src);
    assert!(stderr.contains("cannot write to this copy"), "{stderr}");
}

const ELEMENT_LOOPS: &str = r#"import { arrayAllocateFilled, length } from "std/array"
import { print } from "std/io"
import { for, range } from "std/iter"

val fill = (dst: Int32[], value: Int32): Int32[] =>
  range(0, length(dst)).for(i => dst[i] = value)
  return dst

val copy = (dst: Int32[], src: Int32[]): Int32[] =>
  range(0, length(dst)).for(i => dst[i] = src[i])
  return dst

val add = (dst: Int32[], a: Int32[], b: Int32[]): Int32[] =>
  range(0, length(dst)).for(i => dst[i] = a[i] + b[i])
  return dst

// Each element written is read by the next turn, so the loop may not be vectorised over the overlap.
val carry = (dst: Int32[], src: Int32[]): Int32[] =>
  range(1, length(dst)).for(i => dst[i] = src[i - 1])
  return dst

val total = (xs: Int32[]): Int32 =>
  var sum = 0
  range(0, length(xs)).for(i => sum = sum + xs[i] * (i + 1))
  return sum

val fills: ((Int32[], Int32) => Int32[])[] = [fill]
val copies: ((Int32[], Int32[]) => Int32[])[] = [copy, carry]
val adds: ((Int32[], Int32[], Int32[]) => Int32[])[] = [add]
val a: Int32[] = arrayAllocateFilled(100, 3)
val b: Int32[] = arrayAllocateFilled(100, 4)
val d: Int32[] = arrayAllocateFilled(100, 0)
print(total(fills[0](d, 7)))
print(total(copies[0](d, a)))
print(total(adds[0](d, a, b)))
d[0] = 9
print(total(copies[1](d, d)))
"#;

#[test]
fn element_loops_over_number_lists_store_consecutively() {
    assert_eq!(run(ELEMENT_LOOPS), vec!["35350", "15150", "35350", "45450"]);
    if !cfg!(target_arch = "x86_64") {
        return;
    }
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src = ws.join(format!("target/lin_test_stores_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_stores_{id}"));
    let ll = ws.join(format!("target/lin_test_stores_{id}.ll"));
    fs::write(&src, ELEMENT_LOOPS).unwrap();
    let out = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env_remove("LIN_NO_OPT")
        .env_remove("LIN_SANITIZE")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let ir = fs::read_to_string(&ll).unwrap_or_default();
    for path in [&src, &bin, &ll] {
        let _ = fs::remove_file(path);
    }
    assert!(out.status.success(), "build failed:\n{}", String::from_utf8_lossy(&out.stderr));
    assert!(!ir.contains("@llvm.masked.scatter") && !ir.contains("@llvm.masked.gather"), "indexed vector access:\n{ir}");
    for name in ["fill", "copy", "add"] {
        let mut body = ir_function(&ir, &format!("__cls_wrapb_{name}")).to_string();
        // Its two copies of the loop may be too big to be inlined into the wrapper.
        if body.contains(&format!("@{name}(")) {
            body.push_str(&ir_function(&ir, name));
        }
        assert!(body.lines().any(|l| l.trim_start().starts_with("store <")), "`{name}` is not vectorised:\n{body}");
    }
}

#[test]
fn a_short_list_in_an_element_loop_faults_at_its_own_index() {
    for (dst, a, b, message) in [
        (3, 10, 10, "Runtime error: array index 3 out of bounds (len 3)"),
        (10, 4, 10, "Runtime error: array index 4 out of bounds (len 4)"),
        (10, 10, 5, "Runtime error: array index 5 out of bounds (len 5)"),
    ] {
        let src = format!(
            r#"import {{ arrayAllocateFilled }} from "std/array"
import {{ print }} from "std/io"
import {{ for, range }} from "std/iter"

val d: Int32[] = arrayAllocateFilled({dst}, 0)
val add = (a: Int32[], b: Int32[]): Null =>
  range(0, 10).for(i => d[i] = a[i] + b[i])

add(arrayAllocateFilled({a}, 1), arrayAllocateFilled({b}, 1))
"#
        );
        let stderr = run_expecting_fault(&src);
        assert!(stderr.contains(message), "{stderr}");
    }
}

#[test]
fn a_list_that_grows_between_two_indexes_is_read_from_where_it_moved() {
    let out = run(r#"import { push, length } from "std/array"
import { print } from "std/io"
import { for, range } from "std/iter"

val grow = (a: Int32[], b: Int32[]): Int32 =>
  var sum = 0
  range(0, 1000).for(i =>
    val first = a[0]
    push(b, i)
    sum = sum + first + b[length(b) - 1]
  )
  return sum

print(grow([1], [0]))
"#);
    assert_eq!(out, vec!["500500"]);
}

#[test]
fn test_lower_bound_over_a_number_list_does_not_box_its_elements() {
    let source = r#"import { print } from "std/io"
import { lowerBound, insertAt } from "std/array"
import { range, for } from "std/iter"

val xs: Int32[] = []
range(0, 50).for(i =>
  val item = i * 37 % 101
  xs.insertAt(xs.lowerBound(item, (a, b) => a - b), item)
)
print("${xs[0]} ${xs[25]} ${xs[49]}")
"#;
    assert_eq!(run(source), ["0 50 100"]);
    let ir = build_ir(source);
    assert!(!ir.contains("call ptr @lin_array_get_tagged"), "a probe boxes the element");
}

const SORT_COPIES: &str = r#"import { print } from "std/io"
import { toString, join } from "std/string"
import { range, map } from "std/iter"
import { length, sort } from "std/array"
import { toFloat64 } from "std/number"

val show = (n: Int32) =>
  val ints = range(0, n).map(i => (i * 7) % 5 - 2)
  val wide: Int64[] = ints.map((i): Int64 =>
    val w: Int64 = i
    return w * 5000000000)
  val floats = ints.map(i => toFloat64(i) / 2.0)
  val bytes: UInt8[] = [200, 3, 90]
  val words = ints.map(i => "w${i}")
  val up = ints.sort((a, b) => a - b)
  val down = ints.sort((a, b) => b - a)
  val by = ints.sort((a, b) => if a % 2 != b % 2 then a % 2 - b % 2 else a - b)
  print("${toString(up)} ${toString(down)} ${toString(by)} ${toString(ints)}")
  print(toString(wide.sort((a, b) => if a < b then -1 else if a > b then 1 else 0)))
  print(toString(wide))
  print(toString(floats.sort((a, b) => if a < b then -1 else if a > b then 1 else 0)))
  print(toString(floats))
  print("${toString(bytes.sort((a, b) => if a < b then -1 else 1))} ${toString(bytes)}")
  print("${words.sort((a, b) => if a == b then 0 else if a < b then -1 else 1).join(",")} ${words.join(",")}")

show(0)
show(1)
show(6)
val literal: Int32[] = [3, 1, 2]
print("${toString(literal.sort((a, b) => a - b))} ${toString([9, 8].sort((a, b) => a - b))} ${toString(literal)}")
"#;

/// A scalar `sort` takes its two working lists from the input in bulk and leaves the input alone.
#[test]
fn test_sort_of_a_scalar_list_leaves_the_input() {
    let out = run(SORT_COPIES);
    assert_eq!(out[0], "[] [] [] []");
    assert_eq!(out[7], "[-2] [-2] [-2] [-2]");
    assert_eq!(out[14], "[-2, -2, -1, 0, 1, 2] [2, 1, 0, -1, -2, -2] [-1, -2, -2, 0, 2, 1] [-2, 0, 2, -1, 1, -2]");
    assert_eq!(out[15], "[-10000000000, -10000000000, -5000000000, 0, 5000000000, 10000000000]");
    assert_eq!(out[16], "[-10000000000, 0, 10000000000, -5000000000, 5000000000, -10000000000]");
    assert_eq!(out[17], "[-1.0, -1.0, -0.5, 0.0, 0.5, 1.0]");
    assert_eq!(out[18], "[-1.0, 0.0, 1.0, -0.5, 0.5, -1.0]");
    assert_eq!(out[19], "[3, 90, 200] [200, 3, 90]");
    assert_eq!(out[21], "[1, 2, 3] [8, 9] [3, 1, 2]");
    if let Some(asan) = run_asan_case_full(SORT_COPIES, None, true, true, true) {
        assert_eq!(asan, out);
    }
    let ir = build_ir(SORT_COPIES);
    let body = ir_function(&ir, "show");
    assert!(body.contains("@lin_array_slice_as("), "the input was copied element by element:\n{body}");
}

const SLICE_PASSED_ON: &str = r#"import { print } from "std/io"
import { slice, length, push, set } from "std/array"
import { range, map, reduce, for, take, drop, some, find } from "std/iter"
type Ride = { "kind": "ride", "from": String }
type Walk = { "kind": "walk", "minutes": Int32 }
type Leg = Ride | Walk

val walking = (legs: Leg[]): Int32 =>
  legs.reduce(0, (total: Int32, leg: Leg) =>
    match leg
      is Walk => total + leg["minutes"]
      else => total
  )
val twice = (ls: Leg[]): Int32 => walking(ls) + ls.length()
val after = (legs: Leg[], i: Int32): Int32 => walking(legs.slice(i + 1, legs.length()))
val before = (legs: Leg[], i: Int32): Int32 => 0 + twice(legs.slice(0, i))
val named = (legs: Leg[], i: Int32): Int32 =>
  val part = legs.drop(i)
  return 0 + walking(part)
val deeper = (xs: Int32[]): Int32 => if xs.length() == 0 then 0 else xs[0] + deeper(xs.drop(1))
val looped = (xs: Int32[], acc: Int32): Int32 =>
  if xs.length() == 0 then return acc
  return looped(xs.drop(1), acc + xs[0])

var held: Int32[][] = []
val keeps = (ls: Int32[]): Int32 =>
  held.push(ls)
  return ls.length()
val hands = (ls: Int32[]): Int32[] => ls
val captures = (ls: Int32[]): (() => Int32) => () => ls[0]
val writes = (ls: Int32[]): Int32 =>
  set(ls, 0, 99)
  return ls[0]

val leg = (i: Int32): Leg => if i % 3 == 0 then { "kind": "ride", "from": "s${i}" } else { "kind": "walk", "minutes": i }
val legs: Leg[] = range(0, 9).map(i => leg(i))
range(-10, 11).for(i => print("${i} ${after(legs, i)} ${before(legs, i)} ${named(legs, i)}"))
val numbers = range(0, 50).map(i => i)
print("${deeper(numbers)} ${looped(numbers, 0)}")
val kept = 0 + keeps(numbers.slice(1, 3))
val handed = hands(numbers.slice(3, 5))
val first = captures(numbers.slice(5, 7))
val written = 0 + writes(numbers.slice(7, 9))
numbers[1] = -1
numbers[3] = -1
numbers[5] = -1
print("${kept} ${held} ${handed} ${first()} ${written} ${numbers[7]}")
"#;

/// A slice given to a function that keeps no hold of it is a view; one the function returns, stores,
/// captures or writes is still a copy.
#[test]
fn test_a_slice_passed_to_a_function_that_only_reads_it() {
    let program = SLICE_PASSED_ON;
    let walks = |from: i64, to: i64| (from..to).filter(|i| i % 3 != 0).sum::<i64>();
    let at = |i: i64| (if i < 0 { i + 9 } else { i }).clamp(0, 9);
    let mut want: Vec<String> = (-10..11)
        .map(|i| {
            let part = at(i);
            format!("{i} {} {} {}", walks(at(i + 1), 9), walks(0, part) + part, walks(i.clamp(0, 9), 9))
        })
        .collect();
    want.push("1225 1225".to_string());
    want.push("2 [[1, 2]] [3, 4] 5 99 7".to_string());
    assert_eq!(run_rc_strict(program), want);
    run_asan_case(program, true, true);
    let ir = build_ir(program);
    let views = ir.lines().filter(|l| l.contains("call ") && l.contains("@lin_list_view(")).count();
    assert_eq!(views, 3, "views of after, before and named");
}

const SORT_BORROWS: &str = r#"import { print } from "std/io"
import { toString, join } from "std/string"
import { sort, push, pop, length } from "std/array"
import { range, map } from "std/iter"
import { frozen } from "std/async"

type P = { "id": Int32, "age": Int32, "name": String }

val make = (): P[] => range(0, 6).map((i): P => { "id": i, "age": (i * 5) % 3, "name": "n${toString((i * 5) % 6)}" })
val show = (xs: P[]): String => xs.map(p => "${toString(p["id"])}:${p["name"]}").join(",")

val kept: P[] = []
val main = (): Null =>
  val xs = make()
  print(show(xs.sort((a, b) => a["age"] - b["age"])))
  print(show(frozen(make()).sort((a, b) => if a["name"] < b["name"] then -1 else 1)))
  val s = xs.sort((a, b) =>
    if a["id"] == 3 || b["id"] == 3 then
      kept.push(a)
    xs[0] = { "id": 9, "age": 9, "name": "new" }
    xs[b["id"] % 6] = b
    a["name"] = "${a["name"]}!"
    return b["age"] - a["age"])
  print(show(s))
  print(show(kept))
  print(show(xs))
  val emptied = make()
  val t = emptied.sort((a, b) =>
    emptied.pop()
    return a["age"] - b["age"])
  print("${show(t)} ${toString(length(emptied))}")

main()
"#;

const SORT_BORROWS_OUT: [&str; 6] = [
    "0:n0,3:n3,2:n4,5:n1,1:n5,4:n2",
    "0:n0,5:n1,4:n2,3:n3,2:n4,1:n5",
    "1:n5!!,4:n2!,2:n4!!!,5:n1,0:n0!!!!,3:n3",
    "2:n4!!!,0:n0!!!!",
    "9:new,1:n5!!,2:n4!!!,3:n3,4:n2!,5:n1",
    "0:n0,3:n3,2:n4,5:n1,1:n5,4:n2 0",
];

/// A record `sort` reads its snapshot's records without counting them: the comparator may write to them,
/// replace them in the list and keep them.
#[test]
fn test_sort_of_records_borrows_from_its_snapshot() {
    let out = run(SORT_BORROWS);
    assert_eq!(out, SORT_BORROWS_OUT);
    if let Some(asan) = run_asan_case_full(SORT_BORROWS, None, true, true, true) {
        assert_eq!(asan, out);
    }
    let ir = build_ir(SORT_BORROWS);
    let body = ir_function(&ir, "main");
    assert!(!body.contains("sarr_isfe"), "the comparator tests the storage at each read:\n{body}");
}

const SEARCH_EXITS: &str = r#"import { print } from "std/io"
import { toString, join } from "std/string"
import { some, every, range, map } from "std/iter"
import { push, pop, length } from "std/array"

type P = { "name": String, "n": Int32 }

val isLong = (s: String) => length([s]) == 1 && s != "w0"

val main = (): Null =>
  val words = range(0, 5).map(i => "w${toString(i)}")
  val records: P[] = words.map((w): P => { "name": w, "n": 1 })
  val any: AnyVal = words
  val seen: String[] = []
  val see = (s: String) => seen.push(s)
  val first = words.some((w): Boolean =>
    see(w)
    return w == "w2")
  print("${toString(first)} ${seen.join(",")}")
  val all = words.every((w): Boolean =>
    see(w)
    return w != "w1")
  print("${toString(all)} ${seen.join(",")}")
  print("${toString(words.some(w => w == "no"))} ${toString(words.every(w => w != "no"))}")
  print("${toString(records.some(p => p["name"] == "w3"))} ${toString(records.every(p => p["n"] == 1))} ${toString(records.every(p => p["name"] == "w0"))}")
  print("${toString(words.some(isLong))} ${toString(words.every(isLong))}")
  match any
    is String[] => print("${toString(any.some(w => w == "w4"))} ${toString(any.every(w => w != "w0"))}")
    else => print("no")
  val empty: String[] = []
  print("${toString(empty.some(w => w == "a"))} ${toString(empty.every(w => w == "a"))}")
  val shrinking = range(0, 4).map(i => "s${toString(i)}")
  val found = shrinking.some((w): Boolean =>
    if w == "s0" then
      shrinking.pop()
    return w == "s2")
  print(toString(found))

main()
"#;

/// `some` and `every` leave their loop as soon as the predicate decides, with the same calls and answers.
#[test]
fn test_search_loops_leave_at_the_first_answer() {
    let expected = [
        "true w0,w1,w2",
        "false w0,w1,w2,w0,w1",
        "false true",
        "true true false",
        "true false",
        "true false",
        "false true",
        "true",
    ];
    assert_eq!(run(SEARCH_EXITS), expected);
    if let Some(asan) = run_asan_case_full(SEARCH_EXITS, None, true, true, true) {
        assert_eq!(asan, expected);
    }
    let ir = build_ir(SEARCH_EXITS);
    for name in ["some", "every"] {
        let leaves = ir.lines().any(|l| {
            l.contains("br i1") && l.contains(&format!("{name}_exit")) && l.contains(&format!("{name}_latch"))
        });
        assert!(leaves, "`{name}` carries its answer round the loop:\n{ir}");
    }
}

/// A list literal with spread lists is allocated with room for every part, so appending one never
/// has to grow it, whatever its elements are stored as.
#[test]
fn test_a_spread_literal_is_allocated_with_room_for_every_part() {
    let src = r#"import { print } from "std/io"
import { range, map } from "std/iter"
import { length } from "std/array"
type P = { "n": Int32 }
val ints = (xs: Int32[], ys: Int32[]): Int32[] => [...xs, 7, ...ys]
val words = (xs: String[]): String[] => [...xs, "z"]
val records = (xs: P[]): P[] => [{ "n": 0 }, ...xs]
val mixed = (xs: (P | String)[]): (P | String)[] => [...xs, "z", ...xs]
val xs = range(0, 6).map(i => i)
print(ints(xs, xs))
print(ints([], []))
print(words(xs.map(i => "w${i}")))
print(records(xs.map(i => { "n": i + 1 })))
val m: (P | String)[] = [{ "n": 1 }, "a", "b"]
print(mixed(m).length())
"#;
    let ir = build_ir(src);
    for name in ["ints", "words", "records", "mixed"] {
        let body: String = ir
            .split("\ndefine ")
            .find(|f| f.lines().next().is_some_and(|l| l.contains(&format!("@{name}("))))
            .unwrap_or_else(|| panic!("no function {name}"))
            .into();
        assert!(body.contains("spread_room"), "{name} allocates without counting its spreads:\n{body}");
    }
    assert_eq!(
        run(src),
        [
            "[0, 1, 2, 3, 4, 5, 7, 0, 1, 2, 3, 4, 5]",
            "[7]",
            r#"["w0", "w1", "w2", "w3", "w4", "w5", "z"]"#,
            r#"[{"n": 0}, {"n": 1}, {"n": 2}, {"n": 3}, {"n": 4}, {"n": 5}, {"n": 6}]"#,
            "7"
        ]
    );
}

/// The lists a spread source holds still take their element type, so a write through `AnyVal` is
/// checked, though the records and scalars beside them are passed over.
#[test]
fn test_a_list_inside_a_spread_union_list_keeps_its_element_type() {
    let fault = run_expecting_fault(r#"import { print } from "std/io"
import { push } from "std/array"
val join = (xs: (String[] | Int32)[]): (String[] | Int32)[] => [...xs, 9]
val any = (v: AnyVal): AnyVal => v
val inner: String[] = ["s"]
val held: (String[] | Int32)[] = [1, inner, 2]
val all = join(held)
print(all)
push(any(inner), 3)
"#);
    assert!(fault.contains("element type"), "{fault}");
}

/// Storing a record in a list slot gives the slot its own reference and releases the record it held:
/// swaps, a slot written with what it already holds, a record still held elsewhere, and a list another
/// thread has been given.
#[test]
fn test_record_stores_into_a_list_keep_each_record_alive_exactly_as_long() {
    let src = r#"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push } from "std/array"
import { async, await } from "std/async"
type R = { "n": Int32, "name": String }
val make = (n: Int32): R => { "n": n, "name": "r${n}" }
val swap = (xs: R[], i: Int32, j: Int32) =>
  val t = xs[i]
  xs[i] = xs[j]
  xs[j] = t
val show = (xs: R[]): String => "${xs.map(r => r["name"])}"
val go = () =>
  val xs: R[] = range(0, 4).map(i => make(i))
  val held = xs[1]
  range(0, 3).for(i => swap(xs, i, i + 1))
  xs[2] = xs[2]
  print(show(xs))
  xs[0] = make(7)
  xs[1] = make(8)
  print("${show(xs)} ${held["name"]}")
  val job = async(() => show(xs))
  print("${await(job)}")
  xs[3] = make(9)
  print(show(xs))
go()
"#;
    let expected = vec![
        r#"["r1", "r2", "r3", "r0"]"#,
        r#"["r7", "r8", "r3", "r0"] r1"#,
        r#"["r7", "r8", "r3", "r0"]"#,
        r#"["r7", "r8", "r3", "r9"]"#,
    ];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
}

const STATIC_LIST_HEAD: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, while } from "std/iter"
import { push, length, contains, sort } from "std/array"
"#;

fn holds_static_list(source: &str) -> bool {
    let ir = build_ir(source);
    ir.contains("@__imm_list") || ir.contains("@__imm_arr_2_")
}

#[test]
fn test_list_literals_of_lists_and_strings_that_are_only_read_are_static_data() {
    let cases: [(&str, &str); 6] = [
        (
            r#"val f = (x: Int32): Int32 =>
  var total = 0
  [[1, 0], [-1, 0], [0, 1], [0, -1]].for(d =>
    total = total + x + d[0] * 3 + d[1]
  )
  return total
print(toString([f(1), f(2)]))"#,
            "[4, 8]",
        ),
        (
            r#"val known = (word: String): Boolean => ["GET", "PUT"].contains(word)
print(toString([known("PUT"), known("POST"), known("GET")]))"#,
            "[true, false, true]",
        ),
        (
            r#"val pick = (out: String[], i: Int32): Null =>
  val words = ["zero", "one", "two"]
  out.push(words[i])
val out: String[] = []
range(0, 3).for(i => pick(out, i))
out.push("three")
print(toString(out))"#,
            r#"["zero", "one", "two", "three"]"#,
        ),
        (
            r#"val last = (rows: Int32[][], i: Int32): Int32 => rows[i][rows[i].length() - 1]
val f = (i: Int32): Int32 =>
  val rows = [[1], [2, 3], []]
  return last(rows, i) + rows.length()
print(toString([f(0), f(1)]))"#,
            "[4, 6]",
        ),
        (
            r#"val f = (i: Int32): Int32 =>
  val deep = [[[1, 2], [3]], [[4]]]
  return deep[i][0][0] + deep[0][1].length()
print(toString([f(0), f(1)]))"#,
            "[2, 5]",
        ),
        (
            r#"val f = (flag: Boolean): String =>
  val names = if flag then ["a", "b"] else ["c"]
  return names[names.length() - 1]
print("${f(true)}${f(false)}")"#,
            "bc",
        ),
    ];
    for (body, expected) in cases {
        let source = format!("{STATIC_LIST_HEAD}{body}\n");
        assert_eq!(run(&source), vec![expected], "{body}");
        assert!(holds_static_list(&source), "not static: {body}");
    }
}

#[test]
fn test_list_literals_that_may_be_written_are_built_on_every_evaluation() {
    let cases: [(&str, &str); 12] = [
        (
            r#"val f = (n: Int32): Null =>
  [[1], [2]].for(d =>
    d.push(n)
    print(toString(d))
  )
f(7)
f(8)"#,
            "[1, 7]|[2, 7]|[1, 8]|[2, 8]",
        ),
        (
            r#"val f = (): Null =>
  [[1], [2]].for(d =>
    d[0] = d[0] + 10
    print(toString(d))
  )
f()
f()"#,
            "[11]|[12]|[11]|[12]",
        ),
        (
            r#"val f = (n: Int32): Null =>
  val [a, b] = [[1], [2]]
  a.push(n)
  print(toString([a, b]))
f(7)
f(8)"#,
            "[[1, 7], [2]]|[[1, 8], [2]]",
        ),
        (
            r#"val make = (): String[][] => [["a"], ["b"]]
val first = make()
first[0].push("c")
print(toString([first, make()]))"#,
            r#"[[["a", "c"], ["b"]], [["a"], ["b"]]]"#,
        ),
        (
            r#"val head = (): Int32[] =>
  val rows = [[1], [2]]
  return rows[0]
val first = head()
first.push(3)
print(toString([first, head()]))"#,
            "[[1, 3], [1]]",
        ),
        (
            r#"val f = (): Null =>
  var kept: Int32[] = []
  [[1], [2]].for(d =>
    kept = d
  )
  kept.push(3)
  print(toString(kept))
f()
f()"#,
            "[2, 3]|[2, 3]",
        ),
        (
            r#"val f = (): Null =>
  val rows = [[1], [2]]
  val grow = (): Null =>
    rows[0].push(3)
  grow()
  print(toString(rows))
f()
f()"#,
            "[[1, 3], [2]]|[[1, 3], [2]]",
        ),
        (
            r#"val f = (): Null =>
  val box: Int32[][] = []
  [[1], [2]].for(d => box.push(d))
  box[0].push(9)
  print(toString(box))
f()
f()"#,
            "[[1, 9], [2]]|[[1, 9], [2]]",
        ),
        (
            r#"val visit = (g: (Int32[]) => Null): Null =>
  [[1], [2]].for(d => g(d))
val grow = (d: Int32[]): Null =>
  d.push(5)
  print(toString(d))
visit(grow)
visit(grow)"#,
            "[1, 5]|[2, 5]|[1, 5]|[2, 5]",
        ),
        (
            r#"val grow = (rows: Int32[][], n: Int32): Null =>
  if n > 0 then
    rows[0].push(n)
    grow(rows, n - 1)
val f = (): Null =>
  val rows = [[0]]
  grow(rows, 2)
  print(toString(rows))
f()
f()"#,
            "[[0, 2, 1]]|[[0, 2, 1]]",
        ),
        (
            r#"val f = (s: String): Null =>
  val words = ["b", "a"]
  words.push(s)
  words[0] = "c"
  print(toString(words))
f("x")
f("y")"#,
            r#"["c", "a", "x"]|["c", "a", "y"]"#,
        ),
        (
            r#"val f = (): Null =>
  val words = ["b", "a"]
  val sorted = words.sort((x, y) => if x < y then -1 else 1)
  print(toString([words, sorted]))
f()
f()"#,
            r#"[["b", "a"], ["a", "b"]]|[["b", "a"], ["a", "b"]]"#,
        ),
    ];
    for (body, expected) in cases {
        let source = format!("{STATIC_LIST_HEAD}{body}\n");
        assert_eq!(run(&source).join("|"), expected, "{body}");
        assert!(!holds_static_list(&source), "static: {body}");
    }
}

#[test]
fn test_static_lists_are_read_by_other_threads() {
    let out = run(r#"import { print } from "std/io"
import { async, await } from "std/async"
import { range, map, reduce } from "std/iter"
import { toString } from "std/string"
val sum = (from: Int32): Int32 =>
  val rows = [[1, 2], [3, 4]]
  return range(from, from + 1000).reduce(0, (acc, i) => acc + rows[i % 2][(i / 2) % 2])
val jobs = range(0, 4).map(i => async(() => sum(i)))
print(toString(jobs.map(await)))
"#);
    assert_eq!(out, vec!["[2500, 2500, 2500, 2500]"]);
}

const PART_IMPORTS: &str = r#"import { print } from "std/io"
import { range, map, filter, for, reduce, some, every, find, findMap, take, drop } from "std/iter"
import { push, length, sort, slice } from "std/array"
"#;

fn part_views(src: &str) -> usize {
    build_ir(src).matches("call ptr @lin_list_view(").count()
}

/// A list nothing else can reach cannot be written by a function the callback calls, whatever it is,
/// so a part of it is read where it is.
#[test]
fn test_a_part_of_a_list_nothing_else_holds_is_not_copied() {
    let src = format!(
        r#"{PART_IMPORTS}val best = (rules: ((Int32, Int32) => Boolean)[], xs: Int32[]): Null =>
  val sorted = xs.sort((a, b) => a - b)
  print(sorted.filter((a, i) => !sorted.drop(i + 1).some(b => rules.every(r => r(a, b)))))
  print(sorted.filter((a, i) => sorted.take(i).every(b => rules.every(r => r(b, a)))))
  print(range(0, sorted.length()).map(i => sorted.slice(i, i + 3).reduce(0, (t, b) => if rules.every(r => r(i, b)) then t + b else t)))
  print(range(0, 3).map(i => sorted.drop(i).find(b => rules.every(r => r(i, b)))))
  print(range(0, 3).map(i => sorted.drop(i).findMap(b => if rules.every(r => r(i, b)) then b * 2 else null)))
  range(0, 2).for(i => sorted.slice(-2).for(b => print(rules.every(r => r(i, b)))))
  print(range(0, 2).map(i => sorted.drop(i).map(b => if rules.every(r => r(i, b)) then b else 0)))
  print(range(0, 2).map(i => sorted.drop(i).filter(b => rules.every(r => r(i, b)))))

best([(a, b) => a < b, (a, b) => b % 2 == 0], [5, 2, 8, 1, 4])
"#
    );
    let expected = [
        "[8]",
        "[1, 2, 4, 8]",
        "[6, 6, 12, 8, 8]",
        "[2, 2, 4]",
        "[4, 4, 8]",
        "false",
        "true",
        "false",
        "true",
        "[[0, 2, 4, 0, 8], [2, 4, 0, 8]]",
        "[[2, 4, 8], [2, 4, 8]]",
    ];
    assert!(part_views(&src) >= 8, "a part is copied: {} views", part_views(&src));
    assert_eq!(run(&src), expected);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, expected);
    }
}

/// Where something else can reach the list, the callback may write it, and the part is a copy made
/// before the loop began.
#[test]
fn test_a_part_of_a_list_something_else_holds_is_copied() {
    let cases = [
        ("written by its name", "  val xs = range(0, 4).map(i => i)\n  val grow = (b: Int32): Boolean =>\n    xs.push(b + 10)\n    return false\n  print(xs.drop(1).some(grow))\n  print(xs)\n"),
        ("a second name", "  val xs = range(0, 4).map(i => i)\n  val other = xs\n  print(xs.drop(1).every(b =>\n    other.push(b + 10)\n    return true\n  ))\n  print(xs)\n"),
        ("passed on", "  val xs = range(0, 4).map(i => i)\n  hold(xs)\n  print(xs.drop(1).every(b => poke(b)))\n  print(xs)\n"),
        ("stored", "  val xs = range(0, 4).map(i => i)\n  val box = { \"list\": xs }\n  print(xs.drop(1).every(b =>\n    box[\"list\"].push(b + 10)\n    return true\n  ))\n  print(xs)\n"),
        ("captured by a writer", "  val xs = range(0, 4).map(i => i)\n  val w = (b: Int32): Boolean =>\n    xs.push(b + 10)\n    return true\n  val rules = [w]\n  print(xs.drop(1).every(b => rules[0](b)))\n  print(xs)\n"),
        ("a var the callback assigns", "  var xs = range(0, 4).map(i => i)\n  val w = (b: Int32): Boolean =>\n    xs = [b]\n    return true\n  val rules = [w]\n  print(xs.drop(1).every(b => rules[0](b)))\n  print(xs)\n"),
        ("a default argument", "  val xs = range(0, 4).map(i => i)\n  val w = (b: Int32, into: Int32[] = xs): Boolean =>\n    into.push(b + 10)\n    return true\n  print(xs.drop(1).every(b => w(b)))\n  print(xs)\n"),
        ("a parameter", "  print(walk(range(0, 4).map(i => i)))\n"),
        ("a top-level list", "  print(kept.drop(1).every(b => poke(b)))\n  print(kept)\n"),
    ];
    for (name, body) in cases {
        let src = format!(
            r#"{PART_IMPORTS}var held: Int32[] = []
val kept = range(0, 4).map(i => i)
val hold = (xs: Int32[]): Null =>
  held = xs
  return null
val poke = (b: Int32): Boolean =>
  if held.length() > 0 && held.length() < 9 then held.push(b + 10)
  if kept.length() < 9 then kept.push(b + 20)
  return true
val walk = (xs: Int32[]): Boolean =>
  held = xs
  val all = xs.drop(1).every(b => poke(b))
  print(xs)
  return all
val go = (): Null =>
{body}
go()
"#
        );
        assert_eq!(part_views(&src), 0, "{name}");
        let out = run(&src);
        assert!(out.iter().all(|line| !line.contains("20, 30")), "{name}: {out:?}");
        if let Some(asan) = run_asan_case(&src, true, true) {
            assert_eq!(asan, out, "{name}");
        }
    }
}

/// A variable replaced while a part of its list is walked leaves the elements where they were.
#[test]
fn test_a_part_outlives_the_variable_that_held_its_list() {
    let src = format!(
        r#"{PART_IMPORTS}val go = (): Null =>
  var xs = range(0, 6).map(i => "s${{i}}")
  print(xs.drop(2).every(b =>
    xs = []
    print(b)
    return true
  ))
  print(xs)
  xs = range(0, 6).map(i => "t${{i}}")
  val tail = xs.drop(4)
  xs = []
  print(tail)

go()
"#
    );
    let expected = ["s2", "s3", "s4", "s5", "true", "[]", r#"["t4", "t5"]"#];
    assert_eq!(run(&src), expected);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, expected);
    }
}

/// A write to a record through an element of the list reads back the same from a part of it.
#[test]
fn test_a_record_written_through_a_part_of_a_private_list_is_the_lists_own() {
    let src = format!(
        r#"{PART_IMPORTS}type P = {{ "n": Int32 }}
val go = (touch: (P) => Null): Null =>
  val xs = range(0, 4).map(i => {{ "n": i }})
  xs.drop(1).for(p => touch(p))
  print(xs.drop(2).map(p =>
    touch(xs[3])
    return p["n"]
  ))
  print(xs)

go(p =>
  p["n"] = p["n"] + 100
  return null
)
"#
    );
    let out = run(&src);
    assert_eq!(out, [r#"[102, 303]"#, r#"[{"n": 0}, {"n": 101}, {"n": 102}, {"n": 303}]"#]);
    if let Some(asan) = run_asan_case(&src, true, true) {
        assert_eq!(asan, out);
    }
}

fn literal_of(rows: usize, row: impl Fn(usize) -> String) -> String {
    format!("[{}]", (0..rows).map(row).collect::<Vec<_>>().join(", "))
}

#[test]
fn test_large_written_literals_are_fresh_copies_of_static_data() {
    let ints = literal_of(40, |i| format!("[{i}, {}]", i + 1));
    let strings = literal_of(40, |i| format!("[\"a{i}\", \"b{i}\"]"));
    let flat = literal_of(70, |i| i.to_string());
    let deep = literal_of(12, |i| format!("[[{i}.5, 2.0], [], [3.0, 4.0]]"));
    let cases = [
        (
            format!(
                r#"val f = (n: Int32): Null =>
  val rows = {ints}
  rows[1].push(n)
  rows[0][0] = n
  rows.push([n])
  print(toString([rows[0], rows[1], rows[39], rows[40], [rows.length()]]))
f(7)
f(8)"#
            ),
            "[[7, 1], [1, 2, 7], [39, 40], [7], [41]]|[[8, 1], [1, 2, 8], [39, 40], [8], [41]]",
        ),
        (
            format!(
                r#"val rows = {strings}
rows[39][0] = "x${{rows[39][0]}}"
rows[0].push("y")
print(toString([rows[0], rows[39], ["${{rows.length()}}"]]))"#
            ),
            r#"[["a0", "b0", "y"], ["xa39", "b39"], ["40"]]"#,
        ),
        (
            format!(
                r#"val f = (n: Int32): Null =>
  val xs = {flat}
  xs.push(n)
  xs[0] = n
  print(toString([xs[0], xs[69], xs[70], xs.length()]))
f(7)
f(8)"#
            ),
            "[7, 69, 7, 71]|[8, 69, 8, 71]",
        ),
        (
            format!(
                r#"val f = (): Null =>
  val cube = {deep}
  cube[11][0].push(1.0)
  cube[11][1].push(2.0)
  print(toString([cube[0], cube[11]]))
f()
f()"#
            ),
            "[[[0.5, 2.0], [], [3.0, 4.0]], [[11.5, 2.0, 1.0], [2.0], [3.0, 4.0]]]|\
             [[[0.5, 2.0], [], [3.0, 4.0]], [[11.5, 2.0, 1.0], [2.0], [3.0, 4.0]]]",
        ),
    ];
    for (body, expected) in &cases {
        let source = format!("{STATIC_LIST_HEAD}{body}\n");
        assert_eq!(run(&source).join("|"), *expected, "{body}");
        assert!(build_ir(&source).contains("@lin_array_copy_static"), "not copied: {body}");
    }
}

#[test]
fn test_an_inner_list_held_elsewhere_stays_shared_with_a_large_literal() {
    let rest = literal_of(70, |i| format!("[{i}]"));
    let source = format!(
        r#"{STATIC_LIST_HEAD}val f = (): Null =>
  val first = [1]
  val rows = [first, first]
  val more = {rest}
  rows[0].push(2)
  more[0].push(3)
  print(toString([first, rows[1], more[0]]))
f()
f()
"#
    );
    assert_eq!(run(&source).join("|"), "[[1, 2], [1, 2], [0, 3]]|[[1, 2], [1, 2], [0, 3]]");
}

#[test]
fn test_long_literals_of_records_are_built_in_parts_and_stay_fresh() {
    let records = literal_of(700, |i| format!("{{ \"id\": {i}, \"tags\": [\"t{i}\"] }}"));
    let source = format!(
        r#"{STATIC_LIST_HEAD}val f = (n: Int32): Null =>
  val rows = {records}
  rows[0]["id"] = n
  rows[699]["tags"].push("more")
  rows.push(rows[1])
  rows[1]["id"] = -n
  print(toString([rows[0], rows[699], rows[700]]))
  print(toString(rows.length()))
f(7)
f(8)
"#
    );
    assert!(build_ir(&source).contains("__literal_part"), "not split");
    assert_eq!(
        run(&source),
        vec![
            r#"[{"id": 7, "tags": ["t0"]}, {"id": 699, "tags": ["t699", "more"]}, {"id": -7, "tags": ["t1"]}]"#,
            "701",
            r#"[{"id": 8, "tags": ["t0"]}, {"id": 699, "tags": ["t699", "more"]}, {"id": -8, "tags": ["t1"]}]"#,
            "701",
        ]
    );
}

#[test]
fn test_values_computed_inside_a_long_literal_run_once_in_order() {
    let rows = literal_of(600, |i| {
        if i % 100 == 0 {
            format!("[tick({i}), {i}, if seen.length() > 3 then \"late\" else \"early\"]")
        } else {
            format!("[{i}, {i}, \"c{i}\"]")
        }
    });
    let source = format!(
        r#"{STATIC_LIST_HEAD}val seen: Int32[] = []
val tick = (i: Int32): Int32 =>
  seen.push(i)
  return seen.length()
val rows = {rows}
print(toString(seen))
print(toString([rows[0], rows[1], rows[500], rows[599]]))
print(toString(rows.length()))
"#
    );
    assert!(build_ir(&source).contains("__literal_part"), "not split");
    assert_eq!(
        run(&source),
        vec![
            "[0, 100, 200, 300, 400, 500]",
            r#"[[1, 0, "early"], [1, 1, "c1"], [6, 500, "late"], [599, 599, "c599"]]"#,
            "600",
        ]
    );
}

#[test]
fn test_long_literals_of_mixed_map_and_union_values_keep_their_form() {
    let mixed = literal_of(800, |i| format!("[\"a{i}\", {i}, null]"));
    let maps = literal_of(600, |i| format!("{{ \"id\": {i}, \"by\": {{ \"k{i}\": {i}, \"z\": 1 }} }}"));
    let shapes = literal_of(700, |i| {
        if i % 2 == 1 {
            format!("{{ \"kind\": \"c\", \"r\": {i} }}")
        } else {
            format!("{{ \"kind\": \"s\", \"side\": {i}, \"tag\": \"t{i}\" }}")
        }
    });
    let wide = literal_of(2500, |i| i.to_string());
    let source = format!(
        r#"{STATIC_LIST_HEAD}type Shape = {{ "kind": "c", "r": Int32 }} | {{ "kind": "s", "side": Int32, "tag": String }}
type Row = {{ "id": Int32, "by": {{ String: Int32 }} }}
val mixed = {mixed}
val maps: Row[] = {maps}
val shapes: Shape[] = {shapes}
val nested = [[1], {wide}, [2], {wide}]
val loose: AnyVal = [nested, [true, false]]
val pick = (s: Shape): Int32 => match s
  is {{ "kind": "c" }} => s["r"] ?? -1
  else => s["side"] ?? -1
maps[5]["by"]["new"] = 2
mixed[799].push(1)
print(toString([mixed[0], mixed[799]]))
print(toString([maps[5], maps[599]]))
print(toString([pick(shapes[1]), pick(shapes[698])]))
print(toString(shapes[699]))
print(toString([nested[0], nested[2], [nested[1][2499], nested[3].length()]]))
"#
    );
    assert!(build_ir(&source).contains("__literal_part"), "not split");
    assert_eq!(
        run(&source),
        vec![
            r#"[["a0", 0, null], ["a799", 799, null, 1]]"#,
            r#"[{"id": 5, "by": {"k5": 5, "z": 1, "new": 2}}, {"id": 599, "by": {"k599": 599, "z": 1}}]"#,
            "[1, 698]",
            r#"{"kind": "c", "r": 699}"#,
            "[[1], [2], [2499, 2500]]",
        ]
    );
}

#[test]
fn test_long_literals_in_two_modules() {
    let rows = |from: usize| literal_of(700, |i| format!("{{ \"id\": {}, \"ok\": true }}", i + from));
    let dir = scratch("long_literal_modules");
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("other.lin"), format!("export val table = {}\n", rows(1000))).unwrap();
    let main = format!(
        "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\nimport {{ table }} from \"other\"\nval rows = {}\nprint(toString([rows[699], table[699]]))\n",
        rows(0)
    );
    std::fs::write(dir.join("main.lin"), main).unwrap();
    let out = dir.join("main");
    let build = lin_cmd().arg("build").arg(dir.join("main.lin")).arg("-o").arg(&out).output().unwrap();
    assert!(build.status.success(), "{}", String::from_utf8_lossy(&build.stderr));
    let ran = Command::new(&out).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ran.stdout).trim(), r#"[{"id": 699, "ok": true}, {"id": 1699, "ok": true}]"#);
}

/// `[x, ...xs]` and `prepend` on a list that dies write in front of its elements. Everything here
/// prints what copying the list would: aliases, parts that read the list, records and boxed
/// elements, a cut applied before the store, and folds.
#[test]
fn test_front_spread_and_prepend_keep_what_others_can_see() {
    let src = r#"import { print } from "std/io"
import { range, for, reduce, take, drop } from "std/iter"
import { length, push, prepend, append, slice } from "std/array"

type R = { "n": Int32 }

var h: Int32[] = []
range(0, 10).for(i => h = [i, ...h].take(4))
print("${h}")
var ws: String[] = []
range(0, 3).for(i => ws = ["a${i}", "b${i}", ...ws])
print("${ws}")
var rs: R[] = []
range(0, 4).for(i => rs = [{ "n": i }, ...rs])
val kept = rs
rs = [{ "n": 9 }, ...rs]
print("${rs} ${kept}")
var self: Int32[] = [1, 2, 3]
self = [self[2], length(self), ...self]
self = [self.reduce(0, (a, x) => a + x), ...self]
print("${self}")
var nested: AnyVal[] = [1, "x"]
nested = [nested, ...nested]
nested = nested.prepend(nested)
print("${nested}")
var q: Int32[] = [1, 2, 3, 4, 5]
q = q.drop(2)
q = [7, ...q]
q = [8, ...q]
q = q.prepend(9)
print("${q}")
val path = range(0, 4).reduce([], (p: String[], i) => ["n${i}", ...p])
val path2 = range(0, 4).reduce([], (p: String[], i) => p.prepend("m${i}"))
print("${path} ${path2}")
val walk = (p: Int32[], i: Int32): Int32[] =>
  if i == 0 then return p
  return walk([i, ...p], i - 1)
val start: Int32[] = [100]
print("${walk(start, 3)} ${start}")

val outer = (): Null =>
  var xs: Int32[] = [1, 2]
  val see = (): Int32[] => xs
  val before = xs
  xs = [0, ...xs]
  print("${xs} ${before} ${see()}")
  val again = xs
  xs = xs.prepend(-1)
  print("${xs} ${again}")
  var ys: AnyVal[] = [1, "a"]
  ys = [null, ...ys]
  ys = [2.5, ...ys]
  print("${ys}")
  var records: R[] = []
  range(0, 3).for(i => records = prepend(records, { "n": i }))
  val last = records[0]
  records = records.prepend(records[0])
  last["n"] = 9
  print("${records}")
outer()

var cut: Int32[] = [1, 2, 3]
cut = [0, ...cut].take(cut.length())
print("${cut}")
cut = [...cut, 9].drop(cut[1])
print("${cut}")
cut = [...cut, 5, 6].slice(cut.length() - 1)
print("${cut}")
var words: String[] = []
range(0, 6).for(i => words = [...words, "w${i}"].drop(1).append("x${i}").take(3))
print("${words}")
"#;
    let expected = [
        "[9, 8, 7, 6]",
        r#"["a2", "b2", "a1", "b1", "a0", "b0"]"#,
        r#"[{"n": 9}, {"n": 3}, {"n": 2}, {"n": 1}, {"n": 0}] [{"n": 3}, {"n": 2}, {"n": 1}, {"n": 0}]"#,
        "[12, 3, 3, 1, 2, 3]",
        r#"[[[1, "x"], 1, "x"], [1, "x"], 1, "x"]"#,
        "[9, 8, 7, 3, 4, 5]",
        r#"["n3", "n2", "n1", "n0"] ["m3", "m2", "m1", "m0"]"#,
        "[1, 2, 3, 100] [100]",
        "[0, 1, 2] [1, 2] [0, 1, 2]",
        "[-1, 0, 1, 2] [0, 1, 2]",
        r#"[2.5, null, 1, "a"]"#,
        r#"[{"n": 9}, {"n": 9}, {"n": 1}, {"n": 0}]"#,
        "[0, 1, 2]",
        "[1, 2, 9]",
        "[9, 5, 6]",
        r#"["w3", "w4", "w5"]"#,
    ];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
}

/// A list built at its front, one item at a time, is not copied at each step.
#[test]
fn test_front_spread_and_prepend_of_a_dying_list_allocate_no_list() {
    let src = r#"import { print } from "std/io"
import { range, for, take } from "std/iter"
import { length, prepend } from "std/array"

var a: Int32[] = []
var b: Int32[] = []
var last: Int32[] = []
range(0, 2000).for(i =>
  a = [i, ...a]
  b = b.prepend(i)
  last = [i, ...last].take(10))
print("${a[0]} ${b[0]} ${length(a)} ${length(b)} ${last}")
"#;
    let expected = "1999 1999 2000 2000 [1999, 1998, 1997, 1996, 1995, 1994, 1993, 1992, 1991, 1990]";
    assert_eq!(run(src), vec![expected]);
    let Some((live, total)) = leak_counts_with_leak_runtime_env(src, "front_spread", &[]) else {
        eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)");
        return;
    };
    assert!(total < 200, "a list per step: {total} allocations");
    assert!(live < 20, "{live} allocations live");
}

/// Two elements changing places through a temporary exchange their slots, whatever the list holds
/// and wherever the three statements stand.
#[test]
fn test_swapping_two_list_elements_through_a_temporary() {
    let src = r#"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { async, await } from "std/async"

type R = { "id": Int32, "name": String }
type Circle = { "kind": "circle", "r": Int32 }
type Square = { "kind": "square", "side": Int32 }
type Shape = Circle | Square

val swap = <T>(xs: T[], i: Int32, j: Int32): Null =>
  val t = xs[i]
  xs[i] = xs[j]
  xs[j] = t

val swapTwo = <T>(xs: T[], i: Int32, j: Int32): Null =>
  val a = xs[i]
  val b = xs[j]
  xs[i] = b
  xs[j] = a

val reverseInPlace = <T>(xs: T[]): Null =>
  var lo = 0
  var hi = xs.length() - 1
  range(0, xs.length() / 2).for(_ =>
    val t = xs[lo]
    xs[lo] = xs[hi]
    xs[hi] = t
    lo = lo + 1
    hi = hi - 1
  )

val records = (): R[] =>
  val xs: R[] = []
  range(0, 6).for(i => xs.push({ "id": i, "name": "n${i}" }))
  return xs

val recs = records()
val held = recs[1]
swap(recs, 1, 4)
swap(recs, 2, 2)
swapTwo(recs, 0, 5)
held["name"] = "changed"
print("${recs}")
reverseInPlace(recs)
print("${recs}")

val ints = [1, 2, 3, 4, 5]
reverseInPlace(ints)
print("${ints}")
val floats = [1.5, 2.5, 3.5]
swap(floats, 0, 2)
val words = ["a", "b", "c"]
swapTwo(words, 0, 1)
val flags = [true, false, false]
swap(flags, 0, 2)
val bytes: UInt8[] = [1, 2, 3]
swap(bytes, 1, 2)
print("${floats} ${words} ${flags} ${bytes}")
val shapes: Shape[] = [{ "kind": "circle", "r": 1 }, { "kind": "square", "side": 2 }]
swap(shapes, 0, 1)
val mixed: (Int32 | String | Null)[] = [1, "two", null]
swap(mixed, 0, 1)
swap(mixed, 1, 2)
val nested = [[1], [2, 3]]
swap(nested, 0, 1)
print("${shapes} ${mixed} ${nested}")
val literals: R[] = [{ "id": 7, "name": "g" }, { "id": 8, "name": "h" }]
swap(literals, 0, 1)
print("${literals}")

val local = (): String =>
  val xs = ["x", "y", "z"]
  val heap = (k: Int32): Null =>
    val t = xs[2 * k]
    xs[2 * k] = xs[2 * k + 1]
    xs[2 * k + 1] = t
  heap(0)
  val t = xs[0]
  xs[0] = xs[2]
  xs[2] = t
  return "${xs} ${t}"
print(local())

val kept = records()
val first = kept[0]
val report = (r: Error | Null): String => if r is Error then r["message"] else "swapped"
val tryAt = (i: Int32, j: Int32): String =>
  val a = async(() =>
    val xs = records()
    swap(xs, i, j)
    return "${xs[0]["id"]}"
  )
  return match await(a)
    is Error => "fault"
    else => "${await(a)}"
print("${tryAt(0, 5)} ${tryAt(0, 6)} ${tryAt(9, 0)} ${tryAt(0 - 1, 0)} ${tryAt(0, 0 - 1)}")

swap(kept, 0, 1)
print("${first["id"]} ${kept[1]["id"]}")

var total = 0
range(0, 3000).for(n =>
  val xs = records()
  swap(xs, n % 6, (n + 1) % 6)
  swapTwo(xs, n % 6, (n * 5) % 6)
  total = total + xs[n % 6]["id"])
print("${total}")
"#;
    let expected = [
        r#"[{"id": 5, "name": "n5"}, {"id": 4, "name": "n4"}, {"id": 2, "name": "n2"}, {"id": 3, "name": "n3"}, {"id": 1, "name": "changed"}, {"id": 0, "name": "n0"}]"#,
        r#"[{"id": 0, "name": "n0"}, {"id": 1, "name": "changed"}, {"id": 3, "name": "n3"}, {"id": 2, "name": "n2"}, {"id": 4, "name": "n4"}, {"id": 5, "name": "n5"}]"#,
        r#"[5, 4, 3, 2, 1]"#,
        r#"[3.5, 2.5, 1.5] ["b", "a", "c"] [false, false, true] [1, 3, 2]"#,
        r#"[{"kind": "square", "side": 2}, {"kind": "circle", "r": 1}] ["two", null, 1] [[2, 3], [1]]"#,
        r#"[{"id": 8, "name": "h"}, {"id": 7, "name": "g"}]"#,
        r#"["z", "x", "y"] y"#,
        r#"5 fault fault fault fault"#,
        r#"0 0"#,
        r#"8500"#,
    ];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
    assert!(build_ir(src).contains("@lin_list_swap("), "the elements are copied");
}

const POP_SCALARS: &str = r#"
import { print } from "std/io"
import { pop, push, length } from "std/array"
import { range, for, map, while } from "std/iter"
import { fromJson } from "std/json"

type Ints = Int32[]

val drain = (xs: Int32[]): String =>
  var out = ""
  while(() =>
    val x = xs.pop()
    if x == null then return false
    out = "${out}${x} "
    return true
  )
  return "${out}| ${xs.length()} ${xs.pop()}"

var global: Int32[] = [1, 2, 3]

print(drain([1, 2, 3]))
print(drain([]))
print(drain(range(0, 5).map(i => i * 2)))
val floats = [1.5, 2.5]
print("${floats.pop()} ${floats}")
val bytes: UInt8[] = [200, 201]
print("${bytes.pop()} ${bytes}")
val longs: Int64[] = [10000000000]
print("${longs.pop()} ${longs} ${longs.pop()}")
val flags = [true, false]
print("${flags.pop()} ${flags}")
val decoded = Ints.fromJson([4, 5, 6])
if decoded is Ints then print("${decoded.pop()} ${decoded}")
print("${global.pop()} ${global}")
val alias = global
alias.pop()
print("${global} ${alias}")
global.push(9)
print("${global.pop()} ${alias}")
val one = [7]
one.pop()
one.push(8)
print("${one}")
"#;

// A scalar list is popped in place; an empty one gives Null and aliases see the shorter list.
#[test]
fn test_pop_of_scalar_lists() {
    assert_eq!(run(POP_SCALARS), vec![r#"3 2 1 | 0 null"#, r#"| 0 null"#, r#"8 6 4 2 0 | 0 null"#, r#"2.5 [1.5]"#, r#"201 [200]"#, r#"10000000000 [] null"#, r#"false [true]"#, r#"6 [4, 5]"#, r#"3 [1, 2]"#, r#"[1] [1]"#, r#"9 [1]"#, r#"[8]"#]);
    let ir = build_ir(POP_SCALARS);
    assert!(ir.contains("pop_store"), "no pop was inlined");
}

// An element borrowed out of a list takes its own reference only where it is kept, and keeps it from
// the read wherever something between may drop it from the list.
const BORROWED_KEPT: &str = r#"
import { print } from "std/io"
import { range, for, map, reduce, zipWith, some, while } from "std/iter"
import { push, pop, set, length, removeAt } from "std/array"
import { lengthBytes, join } from "std/string"

type R = { "id": Int32, "name": String }
val strs = (n: Int32): String[] => range(0, n).map(i => "s${i}")
val recs = (n: Int32): R[] => range(0, n).map(i => { "id": i, "name": "n${i}" })

// the source is overwritten through an alias held in a container the function made
val viaInner = (): String =>
  val out: String[][] = []
  out.push(strs(3))
  val inner = out[0]
  var seen = ""
  inner.for(x =>
    out[0] = strs(1)
    seen = "${seen}${x};"
  )
  return seen

val viaBox = (): String =>
  val box: { String: R[] } = {}
  box["k"] = recs(3)
  var seen = ""
  (box["k"] ?? []).for(r =>
    box["k"] = recs(1)
    seen = "${seen}${r["name"]};"
  )
  return seen

// the list is replaced while its element is in hand
val viaVar = (): String =>
  var xs = strs(3)
  var seen = ""
  xs.for(x =>
    xs = strs(1)
    seen = "${seen}${x};"
  )
  return seen

val viaSet = (xs: String[]): String =>
  var seen = ""
  xs.for(x =>
    xs[0] = "z${x}"
    xs[1] = "w"
    seen = "${seen}${x};"
  )
  return seen

val viaSetRec = (xs: R[]): String =>
  var seen = ""
  range(0, xs.length()).for(i =>
    val r = xs[i]
    xs[i] = { "id": 0, "name": "gone" }
    seen = "${seen}${r["name"]};"
  )
  return seen

val viaPop = (xs: String[]): String =>
  var seen = ""
  range(0, xs.length()).for(i =>
    if i < xs.length() then
      val x = xs[i]
      xs.removeAt(i)
      seen = "${seen}${x};"
  )
  return seen

val appendSelf = (): String =>
  val xs = strs(2)
  xs.for(x => if xs.length() < 6 then xs.push(x))
  return xs.join(",")

val keepers = (xs: String[], rs: R[]): String =>
  val a: String[] = []
  val b: R[] = []
  val by: { String: R } = {}
  var last = ""
  var lastR: R = { "id": -1, "name": "" }
  xs.for(x => if x.lengthBytes() > 1 && x != "s2" then a.push(x))
  xs.for(x => if x == "s1" then last = x)
  rs.for(r =>
    if r["id"] % 2 == 0 then
      b.push(r)
      by[r["name"]] = r
      lastR = r
  )
  return "${a.join(",")} ${last} ${b.length()} ${by["n2"]["id"] ?? -1} ${lastR["name"]}"

val wraps = (rs: R[]): Int32 =>
  val o: { "k": R }[] = []
  val l: R[][] = []
  rs.for(r => if r["id"] > 1 then o.push({ "k": r }))
  rs.for(r => if r["id"] > 1 then l.push([r, r]))
  return o.length() + l.length()

print(viaInner())
print(viaBox())
print(viaVar())
print(viaSet(strs(3)))
print(viaSetRec(recs(3)))
print(viaPop(strs(4)))
print(appendSelf())
print(keepers(strs(4), recs(5)))
print(wraps(recs(4)))
"#;

#[test]
fn test_borrowed_element_kept_on_some_paths() {
    let want = vec!["s0;s1;s2;", "n0;n1;n2;", "s0;s1;s2;", "s0;w;s2;", "n0;n1;n2;", "s0;s2;", "s0,s1,s0,s1", "s0,s1,s3 s1 3 2 n4", "4"];
    assert_eq!(run_rc_exact(BORROWED_KEPT), want);
    if let Some(got) = run_asan_case(BORROWED_KEPT, true, true) {
        assert_eq!(got, want);
    }
}

// Threads: a writer replacing a shared list's elements under `withLock` beside readers, then a thunk
// reading its own copy of a list the parent goes on pushing to.
const BORROWED_UNDER_LOCK: &str = r#"
import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { async, await, shared, withLock } from "std/async"
import { lengthBytes } from "std/string"

val box = shared(range(0, 200).map(i => "item${i}"))

val write = (): Int32 =>
  range(0, 300).for(round =>
    box.withLock(items =>
      range(0, 200).for(i => items[i] = "item${i}")
      return 0
    )
  )
  return 1

val read = (): Int32 =>
  var total = 0
  range(0, 300).for(round =>
    total = total + box.withLock(items =>
      var n = 0
      val kept: String[] = []
      items.for(it =>
        n = n + it.lengthBytes()
        if it == "item7" then kept.push(it)
      )
      return n + kept.length()
    )
  )
  return total

val w = async(write)
val rs = range(0, 3).map(i => async(read))
rs.for(p => print(await(p)))
print(await(w))

val mine = range(0, 500).map(i => "m${i}")
val task = async(() =>
  var t = 0
  range(0, 100).for(r => mine.for(x => t = t + x.lengthBytes()))
  return t
)
print(await(task))
"#;

const BORROWED_SHARED: &str = r#"
import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { async, await } from "std/async"
import { lengthBytes } from "std/string"

val items: String[] = range(0, 2000).map(i => "item${i}")

val read = (): Int32 =>
  var total = 0
  val kept: String[] = []
  range(0, 50).for(round =>
    items.for(it =>
      total = total + it.lengthBytes()
      if round == 0 && it == "item7" then kept.push(it)
    )
  )
  return total + kept.length()

val rs = range(0, 4).map(i => async(read))
rs.for(p => print(await(p)))
"#;

const BORROWED_CAPTURED_PUSHED: &str = r#"
import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { async, await } from "std/async"
import { lengthBytes } from "std/string"

val run = (): Int32 =>
  val mine = range(0, 500).map(i => "m${i}")
  val task = async(() =>
    var t = 0
    val kept: String[] = []
    range(0, 100).for(r =>
      mine.for(x =>
        t = t + x.lengthBytes()
        if r == 0 && x == "m7" then kept.push(x)
      )
    )
    return t + kept.length()
  )
  range(0, 5000).for(i => mine.push("late${i}"))
  val got = await(task)
  print(mine.length())
  return if got is Error then -1 else got

print(run())
"#;

#[test]
fn test_borrowed_element_with_threads() {
    for (src, want) in [
        (BORROWED_UNDER_LOCK, vec!["387300", "387300", "387300", "1", "189000"]),
        (BORROWED_SHARED, vec!["744501", "744501", "744501", "744501"]),
        (BORROWED_CAPTURED_PUSHED, vec!["5500", "189001"]),
    ] {
        assert_eq!(run_rc_exact(src), want);
        if let Some(got) = run_asan_case(src, true, true) {
            assert_eq!(got, want);
        }
    }
}

const BORROWED_READ_ONLY: &str = r#"
import { print } from "std/io"
import { range, map, for, reduce } from "std/iter"
import { push, length } from "std/array"
import { lengthBytes, byteAt } from "std/string"

val total = (xs: String[]): Int32 => xs.reduce(0, (a, x) => a + x.lengthBytes() * 7 + x.byteAt(0))

val pick = (xs: String[]): Int32 =>
  val out: String[] = []
  var n = 0
  xs.for(x =>
    n = n + x.lengthBytes()
    if x == "s1" then out.push(x)
  )
  return n + out.length()

val xs = range(0, 10).map(i => "s${i}")
print("${total(xs)} ${pick(xs)}")
"#;

#[test]
fn test_read_only_list_element_takes_no_reference() {
    assert_eq!(run(BORROWED_READ_ONLY), vec!["1290 21"]);
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_borrow_{}.lin", id));
    let bin = ws.join(format!("target/lin_test_borrow_{}", id));
    std::fs::write(&src, BORROWED_READ_ONLY).unwrap();
    for name in ["total", "pick"] {
        let out = lin_cmd()
            .env("LIN_DUMP_FINAL_IR", name)
            .env("LIN_BUILD_CACHE", "0")
            .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .output()
            .unwrap();
        let ir = String::from_utf8_lossy(&out.stderr);
        assert!(ir.contains("Index {"), "no element read in {name}: {ir}");
        assert!(!ir.contains("Retain {"), "{name} retains an element it only borrows:\n{ir}");
    }
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&bin);
}

/// Whether `function` of `source` retains anything in its final IR.
fn function_retains(source: &str, function: &str) -> bool {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_retains_{}.lin", id));
    let bin = ws.join(format!("target/lin_test_retains_{}", id));
    std::fs::write(&src, source).unwrap();
    let out = lin_cmd()
        .env("LIN_DUMP_FINAL_IR", function)
        .env("LIN_BUILD_CACHE", "0")
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&bin);
    let ir = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && ir.contains("Index {"), "no element read in {function}: {ir}");
    ir.contains("Retain {")
}

// With threads about, an element is borrowed past a push only while no list anywhere loses one.
#[test]
fn test_threads_and_a_list_that_loses_elements() {
    let program = |other: &str| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ range, map, for }} from "std/iter"
import {{ push, pop, length, removeAt, set }} from "std/array"
import {{ async, await }} from "std/async"

val choose = (xs: String[]): Int32 =>
  val out: String[] = []
  xs.for(x => if x == "s1" then out.push(x))
  return out.length()

val other = (ys: String[]): Null =>
  {other}
  return null

val ys = range(0, 3).map(i => "y${{i}}")
other(ys)
val task = async(() => choose(range(0, 10).map(i => "s${{i}}")))
print(await(task))
"#
        )
    };
    assert!(!function_retains(&program(r#"ys.push("more")"#), "choose"), "a push alone should keep the borrow");
    for lose in ["ys.pop()", "ys.removeAt(0)", r#"ys.set(0, "z")"#, r#"ys[0] = "z""#] {
        assert!(function_retains(&program(lose), "choose"), "`{lose}` should keep the retain");
    }
}

/// Where the optimiser cannot take the clamp out of the loop (the list may change between two accesses),
/// the test is of the sign-extended index against the length itself (`reloaded_bounds`).
#[test]
fn test_reloaded_length_is_compared_with_a_sign_extended_index() {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_idx_reload_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_idx_reload_{id}"));
    let ll_path = ws.join(format!("target/lin_test_idx_reload_{id}.ll"));
    fs::write(
        &src,
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"
import { push } from "std/array"

type Net = { "stops": Int32[], "seen": Int32[] }

val walk = (net: Net, order: Int32[]): Int32 =>
  var total = 0
  order.for(i =>
    net["seen"].push(i)
    total = total + net["stops"][order[i]]
  )
  return total

print(toString(walk({ "stops": [1, 2, 3], "seen": [] }, [2, 0, 1])))
"#,
    )
    .unwrap();
    let out = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    let ll = fs::read_to_string(&ll_path).unwrap_or_default();
    let ran = Command::new(&bin).output().expect("failed to run");
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&bin);
    let _ = fs::remove_file(&ll_path);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(ll.contains("%idx_in_len"), "no bound was rewritten:\n{ll}");
    assert_eq!(String::from_utf8_lossy(&ran.stdout).trim(), "6");
}

/// The unrolled compares of a sudoku check share one clamp. Where no loop computes it again it is kept; in a
/// loop that computes it on every turn, each compare takes the sign-extended index instead.
#[test]
fn test_shared_clamp_is_rewritten_only_where_a_loop_recomputes_it() {
    let once = r#"import { print } from "std/io"
import { toString } from "std/string"
import { while, range, map } from "std/iter"

val allowed = (grid: Int32[], cell: Int32, digit: Int32): Boolean =>
  val row = cell / 9
  val col = cell % 9
  var i = 0
  var ok = true
  while(() =>
    if !(ok && i < 9) then return false
    val box = (row / 3 * 3 + i / 3) * 9 + col / 3 * 3 + i % 3
    if grid[row * 9 + i] == digit || grid[i * 9 + col] == digit || grid[box] == digit then ok = false
    i = i + 1
    return true
  )
  return ok

val count = (grid: Int32[], cell: Int32): Int32 =>
  if cell >= 81 then return 0
  val here = if allowed(grid, cell, cell % 9 + 1) then 1 else 0
  return here + count(grid, cell + 1)

print(toString(count(range(0, 81).map(i => i % 9), 0)))
"#;
    let every_turn = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, every, some, find } from "std/iter"

val allowed = (grid: Int32[], cell: Int32, digit: Int32): Boolean =>
  val row = cell / 9
  val col = cell % 9
  return range(0, 9).every(i =>
    val box = (row / 3 * 3 + i / 3) * 9 + col / 3 * 3 + i % 3
    return grid[row * 9 + i] != digit && grid[i * 9 + col] != digit && grid[box] != digit
  )

val solve = (grid: Int32[], from: Int32): Boolean =>
  val cell = range(from, 81).find(i => grid[i] == 0)
  if cell == null then return true
  return range(1, 10).some(digit =>
    if !grid.allowed(cell, digit) then return false
    grid[cell] = digit
    if grid.solve(cell + 1) then return true
    grid[cell] = 0
    return false
  )

val grid = range(0, 81).map(i => if i % 7 == 0 then 0 else (i / 9 * 3 + i / 27 + i % 9) % 9 + 1)
print(toString(solve(grid, 0)))
"#;
    let ws = workspace_root();
    for (program, rewritten, printed) in [(once, false, "9"), (every_turn, true, "true")] {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let src = ws.join(format!("target/lin_test_idx_shared_{id}.lin"));
        let bin = ws.join(format!("target/lin_test_idx_shared_{id}"));
        let ll_path = ws.join(format!("target/lin_test_idx_shared_{id}.ll"));
        fs::write(&src, program).unwrap();
        let out = lin_cmd()
            .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .env("LIN_EMIT_IR", "1")
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin");
        let ll = fs::read_to_string(&ll_path).unwrap_or_default();
        let ran = Command::new(&bin).output().expect("failed to run");
        let _ = fs::remove_file(&src);
        let _ = fs::remove_file(&bin);
        let _ = fs::remove_file(&ll_path);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(ll.contains("@llvm.umin.i64"), "no shared clamp:\n{ll}");
        assert_eq!(ll.contains("%idx_in_len"), rewritten, "{program}\n{ll}");
        assert_eq!(String::from_utf8_lossy(&ran.stdout).trim(), printed);
    }
}

/// A function no loop is in computes the clamp once a call. Rewriting up to three compares of it costs no
/// more instructions than the clamp did; more of them go on sharing it.
#[test]
fn test_clamp_outside_loops_is_kept_only_where_enough_compares_share_it() {
    let few = r#"import { print } from "std/io"
import { toString } from "std/string"
import { parseInt32 } from "std/number"

type Net = { "stops": Int32[] }

val stop = (net: Net, i: Int32): Int32 => net["stops"][i]

print(toString(stop({ "stops": [1, 2, 3] }, parseInt32("2"))))
"#;
    let many = r#"import { print } from "std/io"
import { toString } from "std/string"
import { parseInt32 } from "std/number"

type Net = { "stops": Int32[] }

val stop = (net: Net, i: Int32): Int32 =>
  if i == 0 then return 0
  val xs = net["stops"]
  val before = stop(net, i - 1) * 0
  return xs[i] + xs[i - 1] + xs[i + 1] + xs[i + 2] + xs[i + 3] + xs[i + 4] + before

print(toString(stop({ "stops": [1, 2, 3, 4, 5, 6, 7, 8] }, parseInt32("2"))))
"#;
    let ws = workspace_root();
    for (program, rewritten, printed) in [(few, true, "3"), (many, false, "27")] {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let src = ws.join(format!("target/lin_test_idx_once_{id}.lin"));
        let bin = ws.join(format!("target/lin_test_idx_once_{id}"));
        let ll_path = ws.join(format!("target/lin_test_idx_once_{id}.ll"));
        fs::write(&src, program).unwrap();
        let out = lin_cmd()
            .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .env("LIN_EMIT_IR", "1")
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin");
        let ll = fs::read_to_string(&ll_path).unwrap_or_default();
        let ran = Command::new(&bin).output().expect("failed to run");
        let _ = fs::remove_file(&src);
        let _ = fs::remove_file(&bin);
        let _ = fs::remove_file(&ll_path);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(ll.contains("%idx_in_len"), rewritten, "{program}\n{ll}");
        assert!(rewritten || ll.contains("@llvm.umin.i64"), "no shared clamp:\n{ll}");
        assert_eq!(String::from_utf8_lossy(&ran.stdout).trim(), printed);
    }
}

#[test]
fn test_index_edges_fault_with_the_index_as_written() {
    for (index, len, list) in [
        ("-1", 3, "[1, 2, 3]"),
        ("-2147483647 - 1", 3, "[1, 2, 3]"),
        ("3", 3, "[1, 2, 3]"),
        ("0", 0, "[]"),
        ("-1", 0, "[]"),
    ] {
        for (kind, value) in [("Int32[]", "7"), ("String[]", "\"s\"")] {
            let list = if kind == "String[]" { list.replace('1', "\"a\"").replace('2', "\"b\"").replace('3', "\"c\"") } else { list.to_string() };
            let read = format!(
                "import {{ print }} from \"std/io\"\nimport {{ push }} from \"std/array\"\nval at = (): Int32 => {index}\nval xs: {kind} = {list}\nprint(\"${{xs[at()]}}\")\n"
            );
            let write = format!(
                "val at = (): Int32 => {index}\nvar xs: {kind} = {list}\nxs[at()] = {value}\n"
            );
            let shown = if index.contains("2147483647") { "-2147483648" } else { index };
            let message = format!("array index {shown} out of bounds (len {len})");
            for src in [read, write] {
                let err = run_failing_binary(&src);
                assert!(err.contains(&message), "{src}\n{err}");
            }
        }
    }
}

#[test]
fn test_index_of_the_last_element_and_of_unsigned_types() {
    let out = run(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { range, map, for } from "std/iter"
val xs = range(0, 300).map(i => i * 2)
var ys = range(0, 300).map(i => i)
val last = (): Int32 => length(xs) - 1
val byte = (): UInt8 => 200u8
val small = (): Int8 => 100i8
val wide = (): UInt32 => 299u32
ys[last()] = 1
ys[byte()] = 2
ys[wide()] = ys[wide()] + 10
print(toString(xs[last()]))
print(toString(xs[byte()] + xs[small()] + xs[wide()]))
print(toString(ys[last()] + ys[byte()]))
"#,
    );
    assert_eq!(out, vec!["598", "1198", "13"]);
}


#[test]
fn test_negative_index_faults_where_the_length_is_reloaded() {
    for index in ["0 - 1", "0 - 2147483647 - 1", "3"] {
        let src = format!(
            r#"import {{ for }} from "std/iter"
import {{ push }} from "std/array"
type Net = {{ "stops": Int32[], "seen": Int32[] }}
val walk = (net: Net, order: Int32[]) =>
  order.for(i =>
    net["seen"].push(i)
    net["stops"][i] = net["stops"][i] + 1
  )
val bad = (): Int32 => {index}
walk({{ "stops": [1, 2, 3], "seen": [] }}, [0, 1, 2, bad()])
"#
        );
        let err = run_failing_binary(&src);
        assert!(err.contains(" out of bounds (len 3)"), "{index}: {err}");
    }
}

#[test]
fn test_iter_of_a_list_answers_as_the_copy_it_no_longer_makes() {
    let source = r##"
import { print } from "std/io"
import { iterOf, map, filter, reduce, for, while, find, some, every } from "std/iter"
import { length, push } from "std/array"
val named = (x: Int32): Int32 => x * 3
val src1: (Int32)[] = [1, 2, 3, 4]
val go1 = (xs: (Int32)[]): Null =>
  print(xs.iterOf().map(x => x + 10))
  print(xs.iterOf().filter(x => x > 2))
  print(xs.iterOf().reduce(0, (acc, x) => acc + x))
  print(xs.iterOf().find(x => x > 2))
  print(xs.iterOf().some(x => x > 2))
  print(xs.iterOf().every(x => x > 2))
  xs.iterOf().for(x => print(x))
  xs.iterOf().while(x =>
    print(x)
    return !(x > 2)
  )
  xs.iterOf().map((x, i) => i).for(print)
  val kept = xs.iterOf().filter(x => true)
  print("${length(kept)} ${kept}")
go1(src1)
val src2: (Int32)[] = []
val go2 = (xs: (Int32)[]): Null =>
  print(xs.iterOf().map(x => x + 10))
  print(xs.iterOf().filter(x => x > 2))
  print(xs.iterOf().reduce(0, (acc, x) => acc + x))
  print(xs.iterOf().find(x => x > 2))
  print(xs.iterOf().some(x => x > 2))
  print(xs.iterOf().every(x => x > 2))
  xs.iterOf().for(x => print(x))
  xs.iterOf().while(x =>
    print(x)
    return !(x > 2)
  )
  xs.iterOf().map((x, i) => i).for(print)
  val kept = xs.iterOf().filter(x => true)
  print("${length(kept)} ${kept}")
go2(src2)
val src3: (Float64)[] = [1.5, -0.0, 3.0]
val go3 = (xs: (Float64)[]): Null =>
  print(xs.iterOf().map(x => x * 2.0))
  print(xs.iterOf().filter(x => x > 1.0))
  print(xs.iterOf().reduce(0.0, (acc, x) => acc + x))
  print(xs.iterOf().find(x => x > 1.0))
  print(xs.iterOf().some(x => x > 1.0))
  print(xs.iterOf().every(x => x > 1.0))
  xs.iterOf().for(x => print(x))
  xs.iterOf().while(x =>
    print(x)
    return !(x > 1.0)
  )
  xs.iterOf().map((x, i) => i).for(print)
  val kept = xs.iterOf().filter(x => true)
  print("${length(kept)} ${kept}")
go3(src3)
val src4: (Float64)[] = []
val go4 = (xs: (Float64)[]): Null =>
  print(xs.iterOf().map(x => x * 2.0))
  print(xs.iterOf().filter(x => x > 1.0))
  print(xs.iterOf().reduce(0.0, (acc, x) => acc + x))
  print(xs.iterOf().find(x => x > 1.0))
  print(xs.iterOf().some(x => x > 1.0))
  print(xs.iterOf().every(x => x > 1.0))
  xs.iterOf().for(x => print(x))
  xs.iterOf().while(x =>
    print(x)
    return !(x > 1.0)
  )
  xs.iterOf().map((x, i) => i).for(print)
  val kept = xs.iterOf().filter(x => true)
  print("${length(kept)} ${kept}")
go4(src4)
val src5: (String)[] = ["a", "bb", "cc"]
val go5 = (xs: (String)[]): Null =>
  print(xs.iterOf().map(x => "${x}!"))
  print(xs.iterOf().filter(x => x != "a"))
  print(xs.iterOf().reduce("", (acc, x) => "${acc}${x}"))
  print(xs.iterOf().find(x => x != "a"))
  print(xs.iterOf().some(x => x != "a"))
  print(xs.iterOf().every(x => x != "a"))
  xs.iterOf().for(x => print(x))
  xs.iterOf().while(x =>
    print(x)
    return !(x != "a")
  )
  xs.iterOf().map((x, i) => i).for(print)
  val kept = xs.iterOf().filter(x => true)
  print("${length(kept)} ${kept}")
go5(src5)
val src6: (String)[] = []
val go6 = (xs: (String)[]): Null =>
  print(xs.iterOf().map(x => "${x}!"))
  print(xs.iterOf().filter(x => x != "a"))
  print(xs.iterOf().reduce("", (acc, x) => "${acc}${x}"))
  print(xs.iterOf().find(x => x != "a"))
  print(xs.iterOf().some(x => x != "a"))
  print(xs.iterOf().every(x => x != "a"))
  xs.iterOf().for(x => print(x))
  xs.iterOf().while(x =>
    print(x)
    return !(x != "a")
  )
  xs.iterOf().map((x, i) => i).for(print)
  val kept = xs.iterOf().filter(x => true)
  print("${length(kept)} ${kept}")
go6(src6)
val src7: (Boolean)[] = [true, false, true]
val go7 = (xs: (Boolean)[]): Null =>
  print(xs.iterOf().map(x => "${x}"))
  print(xs.iterOf().filter(x => x))
  print(xs.iterOf().reduce("", (acc, x) => "${acc}${x}"))
  print(xs.iterOf().find(x => x))
  print(xs.iterOf().some(x => x))
  print(xs.iterOf().every(x => x))
  xs.iterOf().for(x => print(x))
  xs.iterOf().while(x =>
    print(x)
    return !(x)
  )
  xs.iterOf().map((x, i) => i).for(print)
  val kept = xs.iterOf().filter(x => true)
  print("${length(kept)} ${kept}")
go7(src7)
val src8: (Boolean)[] = []
val go8 = (xs: (Boolean)[]): Null =>
  print(xs.iterOf().map(x => "${x}"))
  print(xs.iterOf().filter(x => x))
  print(xs.iterOf().reduce("", (acc, x) => "${acc}${x}"))
  print(xs.iterOf().find(x => x))
  print(xs.iterOf().some(x => x))
  print(xs.iterOf().every(x => x))
  xs.iterOf().for(x => print(x))
  xs.iterOf().while(x =>
    print(x)
    return !(x)
  )
  xs.iterOf().map((x, i) => i).for(print)
  val kept = xs.iterOf().filter(x => true)
  print("${length(kept)} ${kept}")
go8(src8)
val src9: ({ "n": Int32 })[] = [{ "n": 1 }, { "n": 2 }, { "n": 3 }]
val go9 = (xs: ({ "n": Int32 })[]): Null =>
  print(xs.iterOf().map(x => x["n"]))
  print(xs.iterOf().filter(x => x["n"] > 1))
  print(xs.iterOf().reduce(0, (acc, x) => acc + x["n"]))
  print(xs.iterOf().find(x => x["n"] > 1))
  print(xs.iterOf().some(x => x["n"] > 1))
  print(xs.iterOf().every(x => x["n"] > 1))
  xs.iterOf().for(x => print(x))
  xs.iterOf().while(x =>
    print(x)
    return !(x["n"] > 1)
  )
  xs.iterOf().map((x, i) => i).for(print)
  val kept = xs.iterOf().filter(x => true)
  print("${length(kept)} ${kept}")
go9(src9)
val src10: ({ "n": Int32 })[] = []
val go10 = (xs: ({ "n": Int32 })[]): Null =>
  print(xs.iterOf().map(x => x["n"]))
  print(xs.iterOf().filter(x => x["n"] > 1))
  print(xs.iterOf().reduce(0, (acc, x) => acc + x["n"]))
  print(xs.iterOf().find(x => x["n"] > 1))
  print(xs.iterOf().some(x => x["n"] > 1))
  print(xs.iterOf().every(x => x["n"] > 1))
  xs.iterOf().for(x => print(x))
  xs.iterOf().while(x =>
    print(x)
    return !(x["n"] > 1)
  )
  xs.iterOf().map((x, i) => i).for(print)
  val kept = xs.iterOf().filter(x => true)
  print("${length(kept)} ${kept}")
go10(src10)
val src11: (Int32 | String | Null | { "n": Int32 })[] = [1, "two", null, { "n": 3 }]
val go11 = (xs: (Int32 | String | Null | { "n": Int32 })[]): Null =>
  print(xs.iterOf().map(x => "${x}"))
  print(xs.iterOf().filter(x => x is String))
  print(xs.iterOf().reduce("", (acc, x) => "${acc}${x}"))
  print(xs.iterOf().find(x => x is String))
  print(xs.iterOf().some(x => x is String))
  print(xs.iterOf().every(x => x is String))
  xs.iterOf().for(x => print(x))
  xs.iterOf().while(x =>
    print(x)
    return !(x is String)
  )
  xs.iterOf().map((x, i) => i).for(print)
  val kept = xs.iterOf().filter(x => true)
  print("${length(kept)} ${kept}")
go11(src11)
val src12: (Int32 | String | Null | { "n": Int32 })[] = []
val go12 = (xs: (Int32 | String | Null | { "n": Int32 })[]): Null =>
  print(xs.iterOf().map(x => "${x}"))
  print(xs.iterOf().filter(x => x is String))
  print(xs.iterOf().reduce("", (acc, x) => "${acc}${x}"))
  print(xs.iterOf().find(x => x is String))
  print(xs.iterOf().some(x => x is String))
  print(xs.iterOf().every(x => x is String))
  xs.iterOf().for(x => print(x))
  xs.iterOf().while(x =>
    print(x)
    return !(x is String)
  )
  xs.iterOf().map((x, i) => i).for(print)
  val kept = xs.iterOf().filter(x => true)
  print("${length(kept)} ${kept}")
go12(src12)
val src13: (Int32[])[] = [[1], [2, 3], []]
val go13 = (xs: (Int32[])[]): Null =>
  print(xs.iterOf().map(x => length(x)))
  print(xs.iterOf().filter(x => length(x) > 1))
  print(xs.iterOf().reduce(0, (acc, x) => acc + length(x)))
  print(xs.iterOf().find(x => length(x) > 1))
  print(xs.iterOf().some(x => length(x) > 1))
  print(xs.iterOf().every(x => length(x) > 1))
  xs.iterOf().for(x => print(x))
  xs.iterOf().while(x =>
    print(x)
    return !(length(x) > 1)
  )
  xs.iterOf().map((x, i) => i).for(print)
  val kept = xs.iterOf().filter(x => true)
  print("${length(kept)} ${kept}")
go13(src13)
val src14: (Int32[])[] = []
val go14 = (xs: (Int32[])[]): Null =>
  print(xs.iterOf().map(x => length(x)))
  print(xs.iterOf().filter(x => length(x) > 1))
  print(xs.iterOf().reduce(0, (acc, x) => acc + length(x)))
  print(xs.iterOf().find(x => length(x) > 1))
  print(xs.iterOf().some(x => length(x) > 1))
  print(xs.iterOf().every(x => length(x) > 1))
  xs.iterOf().for(x => print(x))
  xs.iterOf().while(x =>
    print(x)
    return !(length(x) > 1)
  )
  xs.iterOf().map((x, i) => i).for(print)
  val kept = xs.iterOf().filter(x => true)
  print("${length(kept)} ${kept}")
go14(src14)
val n = [5, 6, 7]
print(n.iterOf().map(named))
var m = [1, 2, 3]
m.iterOf().for(x =>
  m = []
  print(x)
)
val grow = [1, 2, 3]
grow.iterOf().for(x =>
  push(grow, x)
  print(x)
)
print(grow)
print(n.iterOf().map(x => x - 1).reduce(0, (a, x) => a + x))
print(n.iterOf().filter(x => x > 5).map(x => x * 2).reduce(0, (a, x) => a + x))
print(n.iterOf().map(x => x - 1).filter(x => x > 2))
print(n.iterOf().filter(x => x > 5).map(x => x * 2).filter(x => x > 2))
print(n.iterOf().map(x => x - 1).find(x => x > 2))
print(n.iterOf().filter(x => x > 5).map(x => x * 2).find(x => x > 2))
print(n.iterOf().map(x => x - 1).some(x => x > 2))
print(n.iterOf().filter(x => x > 5).map(x => x * 2).some(x => x > 2))
val walk = [1, 2, 3]
print(walk.iterOf().map(x => x * 2).reduce(0, (a, x) =>
  push(walk, x)
  return a + x
))
print(walk)
val inner = [1, 2, 3]
print(inner.iterOf().map(x =>
  push(inner, x)
  return x
).filter(x => x > 0))
print(inner)
"##;
    let want = [
        r#"[11, 12, 13, 14]"#,
        r#"[3, 4]"#,
        r#"10"#,
        r#"3"#,
        r#"true"#,
        r#"false"#,
        r#"1"#,
        r#"2"#,
        r#"3"#,
        r#"4"#,
        r#"1"#,
        r#"2"#,
        r#"3"#,
        r#"0"#,
        r#"1"#,
        r#"2"#,
        r#"3"#,
        r#"4 [1, 2, 3, 4]"#,
        r#"[]"#,
        r#"[]"#,
        r#"0"#,
        r#"null"#,
        r#"false"#,
        r#"true"#,
        r#"0 []"#,
        r#"[3.0, -0.0, 6.0]"#,
        r#"[1.5, 3.0]"#,
        r#"4.5"#,
        r#"1.5"#,
        r#"true"#,
        r#"false"#,
        r#"1.5"#,
        r#"-0.0"#,
        r#"3.0"#,
        r#"1.5"#,
        r#"0"#,
        r#"1"#,
        r#"2"#,
        r#"3 [1.5, -0.0, 3.0]"#,
        r#"[]"#,
        r#"[]"#,
        r#"0.0"#,
        r#"null"#,
        r#"false"#,
        r#"true"#,
        r#"0 []"#,
        r#"["a!", "bb!", "cc!"]"#,
        r#"["bb", "cc"]"#,
        r#"abbcc"#,
        r#"bb"#,
        r#"true"#,
        r#"false"#,
        r#"a"#,
        r#"bb"#,
        r#"cc"#,
        r#"a"#,
        r#"bb"#,
        r#"0"#,
        r#"1"#,
        r#"2"#,
        r#"3 ["a", "bb", "cc"]"#,
        r#"[]"#,
        r#"[]"#,
        r#"null"#,
        r#"false"#,
        r#"true"#,
        r#"0 []"#,
        r#"["true", "false", "true"]"#,
        r#"[true, true]"#,
        r#"truefalsetrue"#,
        r#"true"#,
        r#"true"#,
        r#"false"#,
        r#"true"#,
        r#"false"#,
        r#"true"#,
        r#"true"#,
        r#"0"#,
        r#"1"#,
        r#"2"#,
        r#"3 [true, false, true]"#,
        r#"[]"#,
        r#"[]"#,
        r#"null"#,
        r#"false"#,
        r#"true"#,
        r#"0 []"#,
        r#"[1, 2, 3]"#,
        r#"[{"n": 2}, {"n": 3}]"#,
        r#"6"#,
        r#"{"n": 2}"#,
        r#"true"#,
        r#"false"#,
        r#"{"n": 1}"#,
        r#"{"n": 2}"#,
        r#"{"n": 3}"#,
        r#"{"n": 1}"#,
        r#"{"n": 2}"#,
        r#"0"#,
        r#"1"#,
        r#"2"#,
        r#"3 [{"n": 1}, {"n": 2}, {"n": 3}]"#,
        r#"[]"#,
        r#"[]"#,
        r#"0"#,
        r#"null"#,
        r#"false"#,
        r#"true"#,
        r#"0 []"#,
        r#"["1", "two", "null", "{"n": 3}"]"#,
        r#"["two"]"#,
        r#"1twonull{"n": 3}"#,
        r#"two"#,
        r#"true"#,
        r#"false"#,
        r#"1"#,
        r#"two"#,
        r#"null"#,
        r#"{"n": 3}"#,
        r#"1"#,
        r#"two"#,
        r#"0"#,
        r#"1"#,
        r#"2"#,
        r#"3"#,
        r#"4 [1, "two", null, {"n": 3}]"#,
        r#"[]"#,
        r#"[]"#,
        r#"null"#,
        r#"false"#,
        r#"true"#,
        r#"0 []"#,
        r#"[1, 2, 0]"#,
        r#"[[2, 3]]"#,
        r#"3"#,
        r#"[2, 3]"#,
        r#"true"#,
        r#"false"#,
        r#"[1]"#,
        r#"[2, 3]"#,
        r#"[]"#,
        r#"[1]"#,
        r#"[2, 3]"#,
        r#"0"#,
        r#"1"#,
        r#"2"#,
        r#"3 [[1], [2, 3], []]"#,
        r#"[]"#,
        r#"[]"#,
        r#"0"#,
        r#"null"#,
        r#"false"#,
        r#"true"#,
        r#"0 []"#,
        r#"[15, 18, 21]"#,
        r#"1"#,
        r#"2"#,
        r#"3"#,
        r#"1"#,
        r#"2"#,
        r#"3"#,
        r#"[1, 2, 3, 1, 2, 3]"#,
        r#"15"#,
        r#"26"#,
        r#"[4, 5, 6]"#,
        r#"[12, 14]"#,
        r#"4"#,
        r#"12"#,
        r#"true"#,
        r#"true"#,
        r#"12"#,
        r#"[1, 2, 3, 2, 4, 6]"#,
        r#"[1, 2, 3]"#,
        r#"[1, 2, 3, 1, 2, 3]"#,
    ];
    assert_eq!(run_env(source, &[("LIN_VERIFY_RC", "exact")]), want);
}

#[test]
fn test_a_store_into_a_captured_var_takes_no_count_on_the_container() {
    let ir = build_ir(r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { arrayAllocateFilled } from "std/array"
val fill = (n: Int32): Int32 =>
  var cur: Int32[] = arrayAllocateFilled(n, 0)
  range(0, n).for(j => cur[j] = j)
  val r = cur[n - 1]
  cur = arrayAllocateFilled(1, 0)
  return r + cur[0]
print("${fill(10)}")
"#);
    assert!(ir.contains("%ir_cellget") && !ir.contains("@lin_array_release(ptr %ir_cellget"), "{ir}");
}

#[test]
fn test_a_store_into_a_captured_var_while_it_is_replaced() {
    let out = run(r#"import { print } from "std/io"
import { range, for } from "std/iter"
var rows: String[] = ["a", "b"]
var other: String[] = ["c", "d"]
var table: { String: String } = {}
val swap = (): String =>
  val t = rows
  rows = other
  other = t
  return "s${rows[0]}"
var local: String[] = ["x", "y"]
range(0, 4).for(i =>
  rows[i % 2] = swap()
  local[i % 2] = "${local[(i + 1) % 2]}${i}"
  table["k${i % 2}"] = local[i % 2]
  if i == 2 then local = ["p", "q"]
  local[0] = local[1]
)
print("${rows} ${other} ${local} ${table}")
"#);
    assert_eq!(out, vec![r#"["a", "sa"] ["ssc", "d"] ["q3", "q3"] {"k0": "y12", "k1": "q3"}"#]);
}

// A store into a tagged list is inline where the list is a plain one (`tagged_array_set`).
const TAGGED_STORES: &str = r#"import { print } from "std/io"
import { push, set, length } from "std/array"
import { range, for } from "std/iter"

val module: String[] = ["m", "n"]

val main = () =>
  range(0, 200).for(round =>
    var words: String[] = ["a${round}", "b", "c"]
    words[0] = words[0]
    words[1] = words[0]
    words[2] = "c${round}"
    words.set(1, "d${round}")
    var mixed: (String | Int32 | Null)[] = [1, "two${round}", null]
    mixed[0] = "s${round}"
    mixed[1] = null
    mixed[2] = 3
    mixed[0] = mixed[2]
    var lists: String[][] = [["x${round}"], []]
    lists[1] = lists[0]
    lists[0] = ["y${round}"]
    var self: AnyVal[] = [0, "s${round}"]
    self[1] = "t${round}"
    var seen: String[] = ["p${round}"]
    val view: AnyVal = seen
    seen[0] = "q${round}"
    module[0] = "m${round}"
    if round == 199 then
      print("${words} ${mixed} ${lists} ${self} ${seen} ${view} ${module}")
  )

main()
"#;

#[test]
fn test_tagged_list_stores() {
    let out = run(TAGGED_STORES);
    assert_eq!(
        out,
        vec![r#"["a199", "d199", "c199"] [3, null, 3] [["y199"], ["x199"]] [0, "t199"] ["q199"] ["q199"] ["m199", "n"]"#]
    );
    if let Some(live) = live_allocs_with_leak_runtime(TAGGED_STORES, "tagged_stores") {
        let Some(base) = live_allocs_with_leak_runtime(&TAGGED_STORES.replace("range(0, 200)", "range(199, 200)"), "tagged_stores_once") else { return };
        assert_eq!(live, base, "a stored or replaced element was not released");
    }
}

/// The store releases the old string itself: literal, frozen, shared-between-threads and cursor-indexed
/// strings, and a string the list holds twice.
const STRING_STORES: &str = r#"import { print } from "std/io"
import { async, await, frozen } from "std/async"
import { range, for } from "std/iter"
import { at, repeat } from "std/string"

val shared: String[] = ["g${1}", "g${2}"]
val constant = frozen(["f${1}", "f${2}"])

val round = (n: Int32) =>
  val long = "é${n}".repeat(100)
  var xs: String[] = [long, "literal", constant[0], shared[0]]
  val ch = xs[0].at(150)
  xs[0] = "a${n}"
  xs[1] = "b${n}"
  xs[1] = "literal"
  xs[2] = constant[1]
  xs[3] = shared[1]
  xs[3] = "c${n}"
  val kept = "k${n}"
  var twice: String[] = [kept, kept]
  twice[0] = "d${n}"
  val alias = twice
  alias[1] = alias[0]
  return "${ch} ${xs} ${twice} ${kept}"

val main = () =>
  val other = async(() => round(1000))
  var last = ""
  range(0, 200).for(n =>
    last = round(n)
    var own: String[] = [shared[0], shared[1]]
    own[0] = own[1]
    own[1] = "e${n}"
  )
  print(last)
  print("${await(other)}")
  print("${shared} ${constant}")

main()
"#;

#[test]
fn test_string_list_stores_release_the_old_string() {
    let want = vec![
        r#"9 ["a199", "literal", "f2", "c199"] ["d199", "d199"] k199"#,
        r#"é ["a1000", "literal", "f2", "c1000"] ["d1000", "d1000"] k1000"#,
        r#"["g1", "g2"] ["f1", "f2"]"#,
    ];
    assert_eq!(run_rc_exact(STRING_STORES), want);
    if let Some(out) = run_asan_case(STRING_STORES, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_tagged_list_store_faults() {
    for (index, message) in [("1", "array index 1 out of bounds (len 1)"), ("0 - 1", "array index -1 out of bounds (len 1)")] {
        let src = format!(
            "val at = (): Int32 => {index}\nval main = () =>\n  var xs: String[] = [\"a\"]\n  xs[at()] = \"z\"\n\nmain()\n"
        );
        let err = run_expecting_fault(&src);
        assert!(err.contains(message), "{src}\n{err}");
    }
}

/// The address of a record element is taken once per pass for reads in an inner loop; anything that
/// can move the record (growing the list, assigning its slot, a call into unknown code) rules it out.
#[test]
fn test_element_read_in_an_inner_loop_follows_its_list() {
    let out = run_rc_strict(
        r##"
import { print } from "std/io"
import { range, for, map, some, find } from "std/iter"
import { push, pop, insertAt, removeAt, length } from "std/array"
import { async, await } from "std/async"

type Item = { "a": Int32, "name": String }
type Holder = { "items": Item[] }

val make = (n: Int32): Item[] => range(0, n).map(i => { "a": i + 1, "name": "n${i}" })
val fresh = (a: Int32): Item => { "a": a, "name": "new${a}" }

val grow = (xs: Item[]): Null => range(0, 50).for(i => xs.push(fresh(100)))
val swapFirst = (xs: Item[], i: Int32): Null => xs[i] = fresh(1000)

// reads only
val plain = make(4)
var total = 0
var names = ""
plain.for(p => range(0, 3).for(k =>
  total = total + p["a"]
  names = "${names}${p["name"]}"
))
print("plain ${total} ${names.length()}")

// push through another name
val xs = make(3)
val other = xs
var t1 = 0
xs.for((p, i) => range(0, 2).for(k =>
  t1 = t1 + p["a"]
  if i == 0 && k == 0 then grow(other)
  t1 = t1 + p["a"]
))
print("alias push ${t1} ${xs.length()}")

val ys = make(3)
val alias = ys
var t2 = 0
ys.for((p, i) => range(0, 2).for(k =>
  if ys.length() < 40 then alias.insertAt(0, fresh(7))
  t2 = t2 + p["a"]
))
print("alias insertAt ${t2} ${ys.length()}")

// a captured var
var cur = make(3)
var t3 = 0
cur.for((p, i) => range(0, 2).for(k =>
  t3 = t3 + p["a"]
  cur.push(fresh(5))
  t3 = t3 + p["a"]
))
print("var push ${t3} ${cur.length()}")

var gone: Item[] | Null = make(3)
var t4 = 0
match gone
  is Null => print("none")
  else => gone.for(p => range(0, 2).for(k =>
    gone = null
    val filler = make(8)
    t4 = t4 + p["a"] + filler.length()
  ))
print("var dropped ${t4}")

val held: Holder = { "items": make(3) }
var t5 = 0
held["items"].for(p => range(0, 2).for(k =>
  held["items"] = make(1)
  val filler = make(8)
  t5 = t5 + p["a"] + p["name"].length() + filler.length()
))
print("field replaced ${t5}")

// a call into a function that is not known
val calls = [grow]
val zs = make(3)
var t6 = 0
zs.for((p, i) => range(0, 2).for(k =>
  t6 = t6 + p["a"]
  if i == 0 && k == 0 then calls[0](zs)
  t6 = t6 + p["a"] + p["name"].length()
))
print("unknown call ${t6} ${zs.length()}")

val viaParam = (items: Item[], f: (Item[]) => Null): Int32 =>
  var sum = 0
  items.for((p, i) => range(0, 2).for(k =>
    if i == 0 && k == 0 then f(items)
    sum = sum + p["a"] + p["name"].length()
  ))
  return sum
print("param call ${viaParam(make(3), grow)}")

// a worker
val ws = make(3)
var t7 = 0
ws.for(p => range(0, 2).for(k =>
  val got = await(async(() => 5))
  match got
    is Error => print("err")
    else => t7 = t7 + p["a"] + got
))
print("worker ${t7}")

// the element replaced in its list
val rs = make(3)
var t8 = 0
rs.for((p, i) => range(0, 3).for(k =>
  t8 = t8 + p["a"] + p["name"].length()
  rs[i] = fresh(k * 10)
  val filler = make(8)
  t8 = t8 + p["a"] + p["name"].length() + filler.length()
))
print("index set ${t8}")

val qs = make(3)
var t9 = 0
qs.for((p, i) => range(0, 2).for(k =>
  t9 = t9 + p["name"].length()
  swapFirst(qs, i)
  val filler = make(8)
  t9 = t9 + p["a"] + p["name"].length() + filler.length()
))
print("index set in a call ${t9}")

// fields written in place
val ms = make(3)
val same = ms
var t10 = 0
ms.for((p, i) => range(0, 3).for(k =>
  val q = same[i]
  q["name"] = "${q["name"]}+"
  q["a"] = q["a"] + 1
  t10 = t10 + p["a"] + p["name"].length()
))
print("field write ${t10}")

// three deep, early exit, a closure that escapes
val deep = make(3)
var t11 = 0
deep.for(p => range(0, 2).for(i => range(0, 2).for(j => range(0, 2).for(k =>
  t11 = t11 + p["a"] + p["name"].length()
))))
print("three deep ${t11}")

val hits = deep.map(p => range(0, 100).some(k => k == p["a"]))
print("early exit ${hits.length()} ${hits[0]} ${hits[2]}")
val firsts = deep.map(p => range(0, 10).find(k => k * 2 > p["a"]))
print("find ${firsts}")

val keep: (() => Int32)[] = []
deep.for(p => range(0, 2).for(k => keep.push(() => p["a"] + k)))
var t12 = 0
keep.for(f => t12 = t12 + f())
print("escaped ${t12}")

val empties = make(3)
var t13 = 0
empties.for(p => range(0, 0).for(k => t13 = t13 + p["a"]))
print("zero ${t13}")

// other element types
type Other = { "b": String }
val mixed: (Item | Other)[] = [fresh(1), { "b": "x" }]
var t14 = 0
mixed.for(p => range(0, 2).for(k =>
  match p
    is { "a": Int32 } => t14 = t14 + (p["a"] ?? 0)
    else => t14 = t14 + 10
))
print("union ${t14}")

type Loose = { "a": Int32 | Null, "tags": String[], "inner": Item }
val loose: Loose[] = [{ "a": null, "tags": ["p"], "inner": fresh(2) }, { "a": 3, "tags": [], "inner": fresh(4) }]
var t15 = 0
loose.for(p => range(0, 2).for(k => t15 = t15 + p["tags"].length() + p["inner"]["a"]))
print("boxed fields ${t15}")

val lists = [[1, 2], [3]]
var t16 = 0
lists.for(p => range(0, 2).for(k => t16 = t16 + p.length() + p[0]))
print("lists ${t16}")
"##,
    );
    assert_eq!(
        out,
        [
            "plain 30 24",
            "alias push 24 53",
            "alias insertAt 30 9",
            "var push 24 9",
            "var dropped 60",
            "field replaced 72",
            "unknown call 36 53",
            "param call 24",
            "worker 42",
            "index set 144",
            "index set in a call 84",
            "field write 72",
            "three deep 96",
            "early exit 3 true true",
            "find [1, 2, 2]",
            "escaped 15",
            "zero 0",
            "union 22",
            "boxed fields 14",
            "lists 14",
        ]
    );
}

#[test]
fn test_element_address_is_taken_only_where_the_record_cannot_move() {
    let taken = |body: &str| {
        build_ir(&format!(
            r##"
import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ push }} from "std/array"

type Item = {{ "a": Int32 }}

val f = (xs: Item[]): Int32 =>
  val other = xs
  var total = 0
  xs.for((p, i) => range(0, 3).for(k =>
    {body}
  ))
  return total

print("${{f([{{ "a": 1 }}])}}")
"##
        ))
        .contains("sarr_base")
    };
    assert!(taken(r#"total = total + p["a"]"#));
    assert!(taken(r#"other[i]["a"] = total + p["a"]"#));
    assert!(!taken(r#"if k > 5 then other.push({ "a": p["a"] })"#));
    assert!(!taken(r#"other[i] = { "a": p["a"] }"#));
}

/// `filter` over a large list reserves its result for the whole source and gives the room back when
/// it keeps little. Each result is read and pushed to afterwards, on every lowering of the predicate.
#[test]
fn test_filter_of_a_large_list_sizes_its_result() {
    let source = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, filter, map, reduce } from "std/iter"
import { push, length as size } from "std/array"
import { toInt64 } from "std/number"

type Row = { "id": Int32, "name": String }

val even = (x: Int32): Boolean => x % 2 == 0
val keep = (xs: Int32[], wanted: (Int32) => Boolean): Int32[] => filter(xs, wanted)
val show = (xs: Int32[]) =>
  push(xs, -1)
  push(xs, -2)
  print("${toString(size(xs))} ${toString(xs.reduce(toInt64(0), (a, x) => a + x))}")

val numbers = range(0, 300000).map(i => i)
show(filter(numbers, x => x >= 0))
show(filter(numbers, x => x % 10 == 0))
show(filter(numbers, x => x % 100000 == 0))
show(filter(numbers, x => x < 0))
show(filter(numbers, even))
show(keep(numbers, x => x > 299990))

val words = range(0, 300000).map(i => "w${toString(i)}")
val all = filter(words, w => size(w) > 0)
val few = filter(words, w => size(w) < 3)
push(few, "end")
print("${toString(size(all))} ${toString(all[299999])} ${toString(few)}")

val rows: Row[] = range(0, 300000).map(i => { "id": i, "name": "r" })
val picked = filter(rows, r => r["id"] % 100000 == 1)
push(picked, { "id": 7, "name": "x" })
print("${toString(picked)}")
"#;
    let text = run(source);
    assert_eq!(
        &text[..7],
        [
            "300002 44999849997",
            "30002 4499849997",
            "5 299997",
            "2 -3",
            "150002 22499849997",
            "11 2699952",
            "300000 w299999 [\"w0\", \"w1\", \"w2\", \"w3\", \"w4\", \"w5\", \"w6\", \"w7\", \"w8\", \"w9\", \"end\"]",
        ]
    );
    assert_eq!(text[7].matches("\"id\"").count(), 4, "{}", text[7]);
    assert!(build_ir(source).contains("@lin_array_reserve_filtered("), "a filter did not reserve");
}

/// A counted range is never a list, so `filter` over a long one must not ask for that much memory.
#[cfg(target_os = "linux")]
#[test]
fn test_filter_of_a_long_range_reserves_nothing() {
    let source = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, filter } from "std/iter"

print(toString(filter(range(0, 1000000000), x => x % 200000000 == 0)))
"#;
    assert_eq!(run_with_vmem_cap_kb(source, 2_000_000), ["[0, 200000000, 400000000, 600000000, 800000000]"]);
    assert!(!build_ir(source).contains("@lin_array_reserve_filtered("), "a filter of a range reserved");
}

#[test]
fn test_filter_of_a_large_list_whose_predicate_changes_it() {
    let grown = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, filter, map } from "std/iter"
import { push, length as size } from "std/array"

val grown = range(0, 300000).map(i => i)
val kept = filter(grown, x =>
  if x < 3 then push(grown, x)
  return x % 100000 == 0)
print("${toString(size(grown))} ${toString(kept)}")
"#);
    assert_eq!(grown, ["300003 [0, 100000, 200000]"]);
    let shrunk = run_expect_err(r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, filter, map } from "std/iter"
import { pop } from "std/array"

val shrunk = range(0, 300000).map(i => i)
print(toString(filter(shrunk, x =>
  if x == 0 then
    range(0, 100000).map(i => pop(shrunk))
  return x % 100000 == 0)))
"#);
    assert!(shrunk.contains("array index 200000 out of bounds (len 200000)"), "{shrunk}");
}

/// The predicate faults late in a large list: the reserved result goes with the frame.
#[test]
fn test_filter_of_a_large_list_whose_predicate_faults_in_async() {
    let program = |len: u32| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ range, filter, map }} from "std/iter"
import {{ async, await }} from "std/async"

val numbers = range(0, {len}).map(i => i)
val none: Int32[] = [0]
print(toString(await(async(() => filter(numbers, x => x < {len} - 1 || none[x] == 0)))))
"#
        )
    };
    let out = run(&program(300000));
    assert!(out[0].contains("out of bounds (len 1)"), "{out:?}");
    // A small source reserves nothing, so it says what the fault leaves behind without one.
    if let (Some(large), Some(small)) = (
        live_allocs_with_leak_runtime(&program(300000), "filter_fault_large"),
        live_allocs_with_leak_runtime(&program(1000), "filter_fault_small"),
    ) {
        assert_eq!(large, small);
    }
}


const CALLBACK_VIEW_IMPORTS: &str = r#"import { print } from "std/io"
import { range, map, filter, for, reduce, some, find, while } from "std/iter"
import { slice, push, pop, set, removeAt, insertAt, length, arrayAllocate, arrayAllocateFilled } from "std/array"
"#;

/// A slice given to a function that reads it inside callbacks, or counts into a list it
/// allocates, is not copied.
#[test]
fn test_a_slice_read_in_callbacks_is_not_copied() {
    let src = format!(
        r#"{CALLBACK_VIEW_IMPORTS}
val indexed = (xs: Int32[]): Int32 =>
  var total = 0
  range(0, length(xs)).for(i => total = total + xs[i])
  return total
val first = (xs: Int32[]): Int32 =>
  var total = 0
  xs.for(x => total = total + x * 10 + xs[0])
  return total
val looped = (xs: Int32[]): Int32 =>
  var i = 0
  var total = 0
  while(() =>
    if i >= length(xs) then return false
    total = total + xs[i]
    i = i + 1
    return true
  )
  return total
val counted = (xs: Int32[]): Int32 =>
  var seen: Int32[] = arrayAllocateFilled(10, 0)
  xs.for(x => seen[x % 10] = seen[x % 10] + 1)
  var spare: (Int32 | Null)[] = arrayAllocate(1)
  spare[0] = seen[1]
  val got = spare[0]
  return if got is Int32 then got else -1
val nested = (xs: Int32[]): Int32 =>
  range(0, 3).map(i => range(0, 3).reduce(0, (t, j) => t + xs[i] * xs[j])).reduce(0, (t, x) => t + x)
val passedOn = (xs: Int32[]): Int32 =>
  range(0, 2).map(i => indexed(xs) + i).reduce(0, (t, x) => t + x)

var data: Int32[] = [1, 2, 3, 4, 5, 6, 7, 8]
range(0, 2).for(k =>
  data[k] = data[k] + 10
  print(indexed(data.slice(k, k + 3)))
  print(first(data.slice(k, k + 3)))
  print(looped(data.slice(k, k + 3)))
  print(counted(data.slice(k, k + 3)))
  print(nested(data.slice(k, k + 3)))
  print(passedOn(data.slice(k, k + 3)))
)
"#
    );
    assert_eq!(part_views(&src), 6);
    let expected = ["16", "193", "16", "1", "256", "33", "19", "226", "19", "0", "361", "39"];
    assert_eq!(run_rc_exact(&src), expected);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, expected);
    }
}

/// `bodies` declares `test`, which hands slices of `source` to functions that would see a view of
/// it: none may be made, and the program prints what copies give.
fn assert_slices_copied(bodies: &str, expected: &[&str]) {
    let src = format!("{CALLBACK_VIEW_IMPORTS}{bodies}");
    assert_eq!(part_views(&src), 0, "a view was made:\n{src}");
    assert_eq!(run_rc_exact(&src), expected, "{src}");
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, expected, "{src}");
    }
}

#[test]
fn test_a_slice_is_copied_when_a_callback_writes_its_source() {
    assert_slices_copied(
        r#"var source: Int32[] = [1, 2, 3, 4]
val grows = (xs: Int32[]): Int32 =>
  var total = 0
  range(0, 40).for(i =>
    source.push(i)
    total = total + xs[0]
  )
  return total
val shrinks = (xs: Int32[]): Int32 =>
  range(0, 2).for(i => source.pop())
  return xs.reduce(0, (t, x) => t + x)
val overwrites = (xs: Int32[]): Int32 =>
  range(0, 1).for(i => source[0] = 50)
  return xs[0]
val removes = (xs: Int32[]): Int32 =>
  range(0, 1).for(i => source.removeAt(0))
  return xs[0]
val inserts = (xs: Int32[]): Int32 =>
  range(0, 1).for(i => source.insertAt(0, 7))
  return xs[0]
val alias = (xs: Int32[]): Int32 =>
  val other = source
  xs.for(x => other.set(1, 90))
  return xs[1]
val held = (xs: Int32[]): Int32 =>
  var holder: Int32[][] = arrayAllocateFilled(1, source)
  xs.for(x => holder[0][1] = 91)
  return xs[1]
val reassignedSlot = (xs: Int32[]): Int32 =>
  var mine: Int32[] = arrayAllocateFilled(4, 0)
  mine = source
  xs.for(x => mine[1] = 92)
  return xs[1]
val poke = () => source[1] = 93
val callee = (xs: Int32[]): Int32 =>
  xs.for(x => poke())
  return xs[1]
val handed = (xs: Int32[], f: () => Null): Int32 =>
  xs.for(x => f())
  return xs[1]

print(grows(source.slice(0, 2)))
print(shrinks(source.slice(0, 2)))
print(overwrites(source.slice(0, 2)))
print(removes(source.slice(0, 2)))
print(inserts(source.slice(0, 2)))
print(alias(source.slice(0, 2)))
print(held(source.slice(0, 2)))
print(reassignedSlot(source.slice(0, 2)))
print(callee(source.slice(0, 2)))
val bump = (): Null =>
  source[1] = 94
  return null
print(handed(source.slice(0, 2), bump))
print(source.slice(0, 3))
"#,
        &["40", "3", "1", "50", "2", "2", "90", "91", "92", "93", "[7, 94, 3]"],
    );
}

#[test]
fn test_a_slice_is_copied_when_a_callback_could_keep_it() {
    assert_slices_copied(
        r#"var source: Int32[] = [1, 2, 3, 4]
var kept: Int32[][] = []
var last: Int32[] = []
var readers: (() => Int32)[] = []
var box = { "list": last }
val returned = (xs: Int32[]): (() => Int32) => () => xs[0]
val stored = (xs: Int32[]): Null => readers.push(() => xs[0])
val storedInside = (xs: Int32[]): Null => range(0, 1).for(i => readers.push(() => xs[1]))
val pushed = (xs: Int32[]): Null => range(0, 1).for(i => kept.push(xs))
val assigned = (xs: Int32[]): Null => range(0, 1).for(i => last = xs)
val recorded = (xs: Int32[]): Null => range(0, 1).for(i => box["list"] = xs)
val wrapped = (xs: Int32[]): { "list": Int32[] } => range(0, 1).map(i => { "list": xs })[0]
val mapped = (xs: Int32[]): Int32[] => range(0, 1).map(i => xs)[0]
val bound = (xs: Int32[]): Int32[] =>
  var out: Int32[] = []
  range(0, 1).for(i =>
    val same = xs
    out = same
  )
  return out
val reduced = (xs: Int32[]): Int32[] => range(0, 1).reduce(xs, (t, i) => t)
val named = (xs: Int32[]): Null =>
  val read = (i: Int32): Null => readers.push(() => xs[0] + i)
  range(0, 1).for(read)

val first = returned(source.slice(0, 2))
stored(source.slice(0, 2))
storedInside(source.slice(0, 2))
pushed(source.slice(0, 2))
assigned(source.slice(0, 2))
recorded(source.slice(0, 2))
val w = wrapped(source.slice(0, 2))
val m = mapped(source.slice(0, 2))
val b = bound(source.slice(0, 2))
val r = reduced(source.slice(0, 2))
named(source.slice(0, 2))
source[0] = 80
source[1] = 81
range(0, 100).for(i => source.push(i))
print(first())
print(readers.map(f => f()))
print(kept)
print("${last} ${box["list"]} ${w["list"]} ${m} ${b} ${r}")
"#,
        &["1", "[1, 2, 1]", "[[1, 2]]", "[1, 2] [1, 2] [1, 2] [1, 2] [1, 2] [1, 2]"],
    );
}

#[test]
fn test_a_slice_is_copied_for_a_callback_run_later_or_elsewhere() {
    let text = scratch("view_stream_lines.txt");
    fs::write(&text, "a\nb\n").unwrap();
    assert_slices_copied(
        &format!(
            r#"import {{ readStream, lines, collect }} from "std/stream"
import {{ async, await }} from "std/async"
var source: Int32[] = [1, 2, 3, 4]
val later = (xs: Int32[]) => readStream("{}").lines().map(l => xs[0] + xs[1])
val threaded = (xs: Int32[]): Int32 =>
  val jobs = range(0, 2).map(i => async(() => xs[i]))
  return jobs.reduce(0, (t, j) =>
    val got = await(j)
    return if got is Int32 then t + got else t
  )

val pending = later(source.slice(0, 2))
print(threaded(source.slice(0, 2)))
source[0] = 80
source.push(5)
print(pending.collect())
"#,
            text.display()
        ),
        &["3", "[3, 3]"],
    );
}

#[test]
fn test_a_slice_given_to_another_module_that_keeps_or_writes_it_is_copied() {
    let out = run_entry_cycle(
        "slice_view_callback_import",
        r#"import { print } from "std/io"
import { push } from "std/array"
import { slice } from "std/array"
import { data, keeps, writes, reads, readers } from "./b"
val kept = keeps(data.slice(0, 2))
print(writes(data.slice(0, 2)))
print(reads(data.slice(0, 2)))
data.push(9)
print(kept)
print(readers[0]())
print(data)
"#,
        r#"import { range, map, for, reduce } from "std/iter"
import { push } from "std/array"
export val data = [1, 2, 3, 4]
export val readers: (() => Int32)[] = []
export val keeps = (xs: Int32[]): Int32[] =>
  range(0, 1).for(i => readers.push(() => xs[0]))
  return range(0, 1).map(i => xs)[0]
export val writes = (xs: Int32[]): Int32 =>
  range(0, 1).for(i => data[0] = 60)
  return xs[0]
export val reads = (xs: Int32[]): Int32 => range(0, 2).reduce(0, (t, i) => t + xs[i])
"#,
    );
    assert_eq!(out, "1\n62\n[1, 2]\n1\n[60, 2, 3, 4, 9]\n");
}

// A comparator that asks only for the natural order of strings or integers is sorted by the runtime,
// however it is written; the elements must come out as the comparator's own merge would give them.
const NATURAL_SORT: &str = r#"import { print } from "std/io"
import { sort } from "std/array"
import { map, for } from "std/iter"
import { toString, join } from "std/string"

val byName = (a: String, b: String): Int32 =>
  if a < b then return -1
  if a > b then return 1
  return 0

val words = ["pear", "Zoo", "apple", "né", "ne", "", "apple", "z", "éa"]
val show = (xs: String[]): String => xs.join(",")
print(show(words.sort((a, b) => if a < b then -1 else if a > b then 1 else 0)))
print(show(words.sort((a, b) => if a > b then 1 else -1)))
print(show(words.sort((a, b) => if b <= a then 1 else 0)))
print(show(words.sort((a, b) => if b < a then -1 else if a != b then 1 else 0)))
print(show(words.sort((a, b) => if a >= b then -1 else 1)))
print(show(words.sort(byName)))
val inside = (xs: String[]): String[] =>
  val backwards = (a: String, b: String): Int32 => if a < b then 1 else -1
  return xs.sort(backwards)
print(show(inside(words)))
print(show(words))

val small: Int8[] = [5, -128, 127, 0, 5, -1]
val large: UInt64[] = [18446744073709551615, 0, 9223372036854775808, 1]
val signed: Int64[] = [9223372036854775807, -9223372036854775808, 0]
val text = (n: Int64): String => n.toString()
print(small.sort((a, b) => if a < b then -1 else 1).map(toString).join(","))
print(large.sort((a, b) => if a > b then -1 else if a < b then 1 else 0))
print(signed.sort((a, b) => if a <= b then 0 else 1).map(text).join(","))

val floats: Float64[] = [3.0, 0.0 / 0.0, 1.0, 2.0]
print(floats.sort((a, b) => if a < b then -1 else if a > b then 1 else 0).map(toString).join(","))
"#;

#[test]
fn test_natural_order_comparators_sort_as_written() {
    let up = ",Zoo,apple,apple,ne,né,pear,z,éa";
    let down = "éa,z,pear,né,ne,apple,apple,Zoo,";
    let out = run(NATURAL_SORT);
    assert_eq!(out[..3], [up, up, up]);
    assert_eq!(out[3..5], [down, down]);
    assert_eq!(out[5..8], [up, down, "pear,Zoo,apple,né,ne,,apple,z,éa"]);
    assert_eq!(out[8..11], [
        "-128,-1,0,5,5,127",
        "[18446744073709551615, 9223372036854775808, 1, 0]",
        "-9223372036854775808,0,9223372036854775807",
    ]);
}

#[test]
fn test_natural_order_sorts_use_the_runtime() {
    let ir = build_ir(NATURAL_SORT);
    assert!(ir.contains("lin_sort_natural_strings"));
    assert!(ir.contains("lin_sort_natural_ints"));
    let other = build_ir(
        r#"import { print } from "std/io"
import { sort } from "std/array"
import { lengthBytes } from "std/string"
print(["bb", "a"].sort((a, b) => if a.lengthBytes() < b.lengthBytes() then -1 else 1))
print([2.0, 1.0].sort((a, b) => if a < b then -1 else 1))
print(["b", "a"].sort((a, b) => if a < b then -1 else if a > b then 1 else if a == b then 1 else 0))
"#,
    );
    assert!(!other.contains("lin_sort_natural_ints"));
}

// Float lists sorted by a natural-order comparator, and number lists sorted by `sortBy(v => v)`, against
// a comparator the compiler cannot recognise, which the merge calls. Lists of -0.0, 0.0, NaN, the
// infinities, repeats, runs in either direction and nearly sorted input. `x.show` tells -0.0 from 0.0.
const FLOAT_SORT: &str = r#"import { print } from "std/io"
import { sort, sortBy, push, reverse } from "std/array"
import { map, for, range } from "std/iter"
import { toString, join } from "std/string"
import { toFloat32 } from "std/number"

var seed: Int32 = 7
val next = (bound: Int32): Int32 =>
  seed = (seed * 75 + 74) % 65537
  return seed % bound

val zero = 0.0
val specials = [0.0, -1.0 * zero, 1.0, -1.0, 1.0 / zero, -1.0 / zero, 2.5, zero / zero]
val value = (kinds: Int32): Float64 =>
  val pick = next(kinds)
  if pick < 7 then return specials[pick]
  if pick == 7 then return specials[7]
  return toFloat64(next(2000) - 1000) / 8.0

val toFloat64 = (n: Int32): Float64 => n * 1.0
val same = (a: Int32): Int32 => a
val show = (x: Float64): String => if x == 0.0 then toString(1.0 / x) else toString(x)
val text = (xs: Float64[]): String => xs.map(show).join(",")

var failures = 0
var checks = 0
val expect = (name: String, got: String, want: String): Null =>
  checks = checks + 1
  if got != want then
    failures = failures + 1
    print("${name}: ${got} != ${want}")

val check = (xs: Float64[]): Null =>
  val before = text(xs)
  val up = xs.sort((a, b) => same(if a < b then -1 else if a > b then 1 else 0))
  val down = xs.sort((a, b) => same(if a < b then 1 else if a > b then -1 else 0))
  expect("up", text(xs.sort((a, b) => if a < b then -1 else if a > b then 1 else 0)), text(up))
  expect("down", text(xs.sort((a, b) => if b < a then -1 else if b > a then 1 else 0)), text(down))
  // NaN orders after every number for a key, and -0.0 with 0.0 in input order.
  val byKey = xs.sort((a, b) =>
    same(if a != a then (if b != b then 0 else 1) else if b != b then -1 else if a < b then -1 else if a > b then 1 else 0)
  )
  expect("sortBy", text(xs.sortBy(v => v)), text(byKey))
  val narrow: Float32[] = xs.map(x => toFloat32(x))
  val wide = (ys: Float32[]): String => ys.map(y => show(y * 1.0)).join(",")
  val narrowUp = narrow.sort((a, b) => same(if a < b then -1 else if a > b then 1 else 0))
  expect("up32", wide(narrow.sort((a, b) => if a < b then -1 else if a > b then 1 else 0)), wide(narrowUp))
  val narrowKey = narrow.sort((a, b) =>
    same(if a != a then (if b != b then 0 else 1) else if b != b then -1 else if a < b then -1 else if a > b then 1 else 0)
  )
  expect("sortBy32", wide(narrow.sortBy(v => v)), wide(narrowKey))
  expect("unchanged", text(xs), before)

range(0, 101).for(n =>
  // Without NaN (7 kinds and numbers), with it, and with few distinct values.
  [3, 7, 9, 40].for(kinds =>
    val xs: Float64[] = []
    range(0, n).for(_ =>
      val v = value(kinds)
      push(xs, if kinds == 40 && v != v then 3.0 else v)
    )
    check(xs)
    if n % 10 == 3 then
      val up = xs.sortBy(v => v)
      check(up)
      check(reverse(up))
      if n > 4 then
        up[1] = up[n - 2]
        check(up)
  )
)
range(0, 4).for(round =>
  val xs: Float64[] = []
  range(0, 3000).for(_ => push(xs, value(if round % 2 == 0 then 7 else 30)))
  check(xs)
)

val small: Int8[] = [5, -128, 127, 0, 5, -1]
val bytes: UInt8[] = [200, 0, 255, 200, 1]
val short: Int16[] = [300, -32768, 32767, 300]
val ushort: UInt16[] = [65535, 0, 7, 65535]
val word: UInt32[] = [4294967295, 0, 2147483648, 4294967295]
val long: Int64[] = [9223372036854775807, -9223372036854775808, 0, 5, 5]
print(small.sortBy(v => v).map(toString).join(","))
print(bytes.sortBy(v => v).map(toString).join(","))
print(short.sortBy(v => v).map(toString).join(","))
print(ushort.sortBy(v => v).map(toString).join(","))
print(word.sortBy(v => v).map(toString).join(","))
print(long.sortBy(v => v).map((v: Int64): String => v.toString()).join(","))
val wide: UInt64[] = [18000000000000000000u64, 1u64, 9223372036854775808u64, 1u64]
print(wide.sortBy(v => v).map(toString).join(","))
// Keys that are not numbers, in lists of one kind and of several.
print([true, false, true].sortBy(v => v).map(toString).join(","))
val mixed: AnyVal[] = ["a", 2, null, 1.5, true, -3, false]
print(mixed.sortBy(v => v).map(toString).join(","))
print("${toString(failures)} failures in ${toString(checks)}")
"#;

#[test]
fn test_float_sorts_match_the_merge() {
    let out = run(FLOAT_SORT);
    assert_eq!(
        out,
        [
            "-128,-1,0,5,5,127",
            "0,1,200,200,255",
            "-32768,300,300,32767",
            "0,7,65535,65535",
            "0,2147483648,4294967295,4294967295",
            "-9223372036854775808,0,5,5,9223372036854775807",
            "1,1,9223372036854775808,18000000000000000000",
            "false,true,true",
            "null,false,true,-3,1.5,2,a",
            "0 failures in 3144",
        ]
    );
    assert!(build_ir(FLOAT_SORT).contains("lin_sort_natural_floats"));
}

/// Reads of a list field held in a `val` while fields of its record are written under one name or another.
const HELD_LIST_FIELD: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
type S = { "at": Int32, "runs": Int32[], "note": Int32 | String }
val make = (): S => { "at": 0, "runs": [11, 22, 33], "note": "n" }
val counting = (s: S): Int32 =>
  val runs = s["runs"]
  var total = 0
  range(0, 3).for(i =>
    s["at"] = i
    total = total + runs[i]
  )
  return total + s["at"]
val alias = (s: S, t: S, other: Int32[]): Int32 =>
  val runs = s["runs"]
  t["at"] = 5
  t["runs"] = other
  return runs[2] + s["at"]
val element = (s: S, all: S[], other: Int32[]): Int32 =>
  val runs = s["runs"]
  all[0]["at"] = 6
  all[0]["runs"] = other
  return runs[2] + s["at"]
val anyval = (s: S, v: AnyVal): Int32 =>
  val runs = s["runs"]
  s["at"] = 7
  if v is S then v["runs"] = [1]
  return runs[2]
val replace = (t: S): Null =>
  t["at"] = 8
  t["runs"] = [1]
val called = (s: S, t: S): Int32 =>
  val runs = s["runs"]
  s["at"] = 1
  replace(t)
  return runs[2] + s["at"]
val closed = (s: S, f: () => Null): Int32 =>
  val runs = s["runs"]
  s["at"] = 2
  f()
  return runs[2]
val viewed = (s: S, v: AnyVal): Null =>
  val x = v["at"]
  s["at"] = 9
  print(toString(x))
val early = (s: S, stop: Boolean): Int32 =>
  val runs = s["runs"]
  s["at"] = 3
  if stop then return runs[1]
  return runs[2]
val a = make()
print(toString(counting(a)))
val b = make()
print(toString(alias(b, b, [1])))
val c = make()
print(toString(element(c, [c], [1])))
val d = make()
print(toString(anyval(d, d)))
val e = make()
print(toString(called(e, e)))
val g = make()
print(toString(closed(g, () => replace(g))))
val h = make()
viewed(h, h)
print(toString(early(make(), true)))
print(toString(early(make(), false)))
print(toString([a, b, c, d, e, g, h]))
"#;

#[test]
fn test_a_list_field_held_in_a_val_survives_every_write_of_it_under_asan() {
    let expected = [
        "68",
        "38",
        "39",
        "33",
        "41",
        "33",
        "0",
        "22",
        "33",
        r#"[{"at": 2, "runs": [11, 22, 33], "note": "n"}, {"at": 5, "runs": [1], "note": "n"}, {"at": 6, "runs": [1], "note": "n"}, {"at": 7, "runs": [1], "note": "n"}, {"at": 8, "runs": [1], "note": "n"}, {"at": 8, "runs": [1], "note": "n"}, {"at": 9, "runs": [11, 22, 33], "note": "n"}]"#,
    ];
    if let Some(lines) = run_asan_case(HELD_LIST_FIELD, true, true) {
        assert_eq!(lines, expected);
    }
}

#[test]
fn test_a_list_field_is_held_without_a_count_past_writes_of_number_fields() {
    let source = r#"import { print } from "std/io"
import { toString } from "std/string"
import { while } from "std/iter"
type S = { "at": Int32, "runs": UInt8[], "base": Int32 }
val earliest = (s: S, time: Int32): Int32 =>
  val runs = s["runs"]
  var i = s["at"]
  var found = -1
  while(() =>
    if i < time then return false
    if runs[s["base"] + (i >> 3)] != 0 then found = i
    s["at"] = i
    i = i - 1
    return true
  )
  return found
print(toString(earliest({ "at": 20, "runs": [1u8, 2u8, 4u8], "base": 0 }, 3)))
"#;
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_held_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_held_{id}"));
    fs::write(&src, source).unwrap();
    let out = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_DUMP_FINAL_IR", "earliest")
        .env("LIN_BUILD_CACHE", "0")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    let ran = Command::new(&bin).output().expect("failed to run");
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&bin);
    let dump = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{dump}");
    assert!(dump.contains("field: \"runs\"") && !dump.contains("Retain {") && !dump.contains("Release {"), "{dump}");
    assert_eq!(String::from_utf8_lossy(&ran.stdout).trim(), "3");
}

/// Stores into lists of unions of values a store takes as they are, and of ones it has to look into.
const UNION_STORES: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type Conn = { "route": Int32, "trip": Int32 }
type Walk = { "to": Int32, "name": String, "open": Boolean }
type Opt = { "a": Int32, "b": Int32 | Null }
type Deep = { "xs": Int32[] }
type Leg = { "s": "leg", "n": Int32 }
val put = (xs: (Conn | Int32 | Null)[], c: Conn): Null =>
  xs[0] = c
  xs[1] = 7
  xs[2] = null
  xs.push(c)
val two = (xs: (Conn | Walk | Int32 | Null)[], c: Conn, w: Walk): Null =>
  xs[0] = c
  xs[1] = w
  xs[2] = 3
  xs[3] = null
val opt = (xs: (Opt | Deep | Null)[], o: Opt, d: Deep): Null =>
  xs[0] = o
  xs[1] = d
  xs[0] = { "a": 1 }
  xs.push({ "a": 2, "b": 3 })
val lit = (xs: (Leg | Null)[], l: Leg): Null =>
  xs[0] = l
val scalars = (xs: (Boolean | String | Float64 | Null)[]): Null =>
  xs[0] = true
  xs[1] = "s"
  xs[2] = 1.5
  xs[3] = null
  xs[0] = 2.0
val strs = (xs: ("a" | "b" | Null)[]): Null =>
  xs[0] = "b"
  xs[1] = null
val a: (Conn | Int32 | Null)[] = [null, null, null]
put(a, { "route": 1, "trip": 2 })
print(toString(a))
val b: (Conn | Walk | Int32 | Null)[] = [null, null, null, null]
two(b, { "route": 1, "trip": 2 }, { "to": 4, "name": "w", "open": true })
print(toString(b))
val c: (Opt | Deep | Null)[] = [null, null]
opt(c, { "a": 9, "b": null }, { "xs": [1] })
print(toString(c))
val d: (Leg | Null)[] = [null]
lit(d, { "s": "leg", "n": 1 })
print(toString(d))
val e: (Boolean | String | Float64 | Null)[] = [null, null, null, null]
scalars(e)
print(toString(e))
val f: ("a" | "b" | Null)[] = [null, null]
strs(f)
print(toString(f))
val dyn = (v: AnyVal, x: AnyVal): Null =>
  if v is AnyVal[] then v[0] = x
dyn(a, { "route": 3, "trip": 4, "extra": 5 })
print(toString(a))
dyn(b, { "route": 3, "trip": 4 })
dyn(b, 9)
print(toString(b))
"#;

#[test]
fn test_stores_into_a_list_of_a_union_hold_what_was_stored_under_asan() {
    let expected = [
        r#"[{"route": 1, "trip": 2}, 7, null, {"route": 1, "trip": 2}]"#,
        r#"[{"route": 1, "trip": 2}, {"to": 4, "name": "w", "open": true}, 3, null]"#,
        r#"[{"a": 1, "b": null}, {"xs": [1]}, {"a": 2, "b": 3}]"#,
        r#"[{"s": "leg", "n": 1}]"#,
        r#"[2.0, "s", 1.5, null]"#,
        r#"["b", null]"#,
        r#"[{"route": 3, "trip": 4}, 7, null, {"route": 1, "trip": 2}]"#,
        r#"[9, {"to": 4, "name": "w", "open": true}, 3, null]"#,
    ];
    if let Some(lines) = run_asan_case(UNION_STORES, true, true) {
        assert_eq!(lines, expected);
    }
}

#[test]
fn test_a_list_of_a_union_of_records_names_the_layouts_a_store_takes_as_they_are() {
    let ir = build_ir(UNION_STORES);
    assert!(ir.contains("@__members"), "no table of member layouts:\n{ir}");
}

#[test]
fn test_a_store_no_member_of_a_union_list_takes_still_faults() {
    for (name, source) in [
        (
            "narrower_list",
            r#"import { print } from "std/io"
import { toString } from "std/string"
val dyn = (v: AnyVal, x: AnyVal): Null =>
  if v is AnyVal[] then v[0] = x
val n: (Int32 | Null)[] = [1]
dyn(n, 2)
print(toString(n))
dyn(n, "no")
print(toString(n))
"#,
        ),
        (
            "other_record",
            r#"import { print } from "std/io"
import { toString } from "std/string"
type A = { "a": Int32 }
type B = { "b": String }
type C = { "a": String }
val dyn = (v: AnyVal, x: AnyVal): Null =>
  if v is AnyVal[] then v[0] = x
val n: (A | B | Null)[] = [null]
val x: A = { "a": 1 }
dyn(n, x)
print(toString(n))
val y: B = { "b": "q" }
dyn(n, y)
print(toString(n))
val z: C = { "a": "q" }
dyn(n, z)
print(toString(n))
"#,
        ),
    ] {
        let err = run_expecting_fault(source);
        assert!(err.contains("is not of the list's element type"), "{name}: {err}");
    }
}

// Two lists whose element types differ only in the order a union was written are lists of one type.
#[test]
fn test_concat_of_one_element_type_with_unions_written_in_another_order() {
    let out = run(r#"import { print } from "std/io"
import { length } from "std/array"
import { concat } from "std/iter"
val a: (() => Null | String)[] = [() => null]
val b: (() => String | Null)[] = [() => "x"]
print("${concat(a, b).length()}")
val c: (() => String | Null)[] = concat(a, a)
print("${c.length()}")
val x: { "k": () => Int32 | String }[] = [{ "k": () => 1 }]
val y: { "k": () => String | Int32 }[] = [{ "k": () => "y" }]
val z = concat(x, y)
print("${z.length()}")
type X = { "k": Null | String, "n": Int32 }
type Y = { "k": String | Null, "n": Int32 }
val p: X = { "k": null, "n": 1 }
val q: Y = { "k": "s", "n": 2 }
val pick = (first: Boolean) => if first then p else q
val r: X = pick(true)
r["n"] = 5
print("${p} ${pick(false)}")
"#);
    assert_eq!(out, ["2", "2", "2", r#"{"k": null, "n": 5} {"k": "s", "n": 2}"#]);
}

// Lists of two different element types are still not one list type.
#[test]
fn test_concat_of_function_lists_with_different_returns_is_refused() {
    let err = run_expect_err(r#"import { length } from "std/array"
import { concat } from "std/iter"
val a: (() => Null | String)[] = [() => null]
val b: (() => Int32 | String)[] = [() => 1]
val c = concat(a, b)
"#);
    assert!(err.contains("a function cannot be passed"), "{err}");
}

/// Sorts by several keys give the order the comparator itself gives, called through a value the
/// compiler cannot see into, and the order `sortBy` gives for keys built as lists.
#[test]
fn test_sort_by_several_keys_matches_the_comparator() {
    let program = include_str!("../multi_key_sort/random.lin");
    assert_eq!(run_rc_strict(program), ["checked 1680 wrong 0"]);

    let mut cmd = lin_cmd();
    cmd.env("LIN_NO_OPT", "1");
    let bin = compiled(cmd, program).unwrap_or_else(|out| panic!("{}", String::from_utf8_lossy(&out.stderr)));
    let out = Command::new(&bin).output().expect("failed to run binary");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "checked 1680 wrong 0\n");
}

/// `unique` of integer lists long enough to grow its set, with zero and negative numbers, against a
/// map of what has been seen.
#[test]
fn test_unique_over_integer_lists_that_grow_the_set() {
    let src = r#"import { print } from "std/io"
import { range, map, for, every } from "std/iter"
import { unique, length, push } from "std/array"
import { toInt32 } from "std/number"

val model = <T>(xs: T[]): String =>
  val seen: { String: Boolean } = {}
  val out: T[] = []
  xs.for(x =>
    val k = "${x}"
    if seen[k] == null then
      seen[k] = true
      out.push(x)
  )
  return "${out}"

val check = <T>(xs: T[]): Boolean => "${xs.unique()}" == model(xs)

val sizes = [0, 1, 2, 7, 5000, 30000]
val spreads = [1, 2, 900, 6000, 1000000]
print(sizes.every(n => spreads.every(spread =>
  val small: Int32[] = range(0, n).map(i => (i * 7919 + i / 3) % spread - spread / 2)
  val wide: Int64[] = range(0, n).map(i => 4294967296i64 * ((i * 31) % spread - spread / 3))
  return check(small) && check(wide)
)))
val u: UInt32[] = [4294967295u32, 0u32, 1u32, 4294967295u32, 0u32]
val v: UInt64[] = [18446744073709551615u64, 0u64, 18446744073709551615u64, 7u64]
print("${u.unique()} ${v.unique()}")
print([900i64, 400000i64, 1000000000i64].every(spread =>
  check(range(0, 600000).map(i => (i * 48271i64 + 12345i64) % 2147483647i64 % spread))
))
"#;
    let expected = ["true", "[4294967295, 0, 1] [18446744073709551615, 0, 7]", "true"];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_list_and_map_reads_agree_with_a_model() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut below = move |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    let mut src = String::from(
        r#"import { print } from "std/io"
import { range, for, reduce } from "std/iter"
import { push, at, compact, length } from "std/array"
import { keys, values } from "std/object"
import { stringifyRecords } from "std/csv"
import { dateTime } from "std/datetime"

type R = { "a": Int32 }

val showAt = (xs: String[], rs: R[], opts: (String | Null)[], i: Int32) =>
  val s = xs.at(i)
  val d = xs.at(i, "none")
  val r = rs.at(i)
  val o = opts.at(i)
  print("${s} ${d} ${if r == null then -1 else r["a"]} ${o}")
"#,
    );
    let mut expected: Vec<String> = Vec::new();
    for case in 0..40 {
        let n = below(6) as usize;
        let xs: Vec<String> = (0..n).map(|_| format!("s{}", below(100))).collect();
        let holes: Vec<bool> = (0..n).map(|_| below(3) == 0).collect();
        let quoted: Vec<String> = xs.iter().map(|x| format!("\"{x}\"")).collect();
        let opts: Vec<String> =
            quoted.iter().zip(&holes).map(|(x, &h)| if h { "null".into() } else { x.clone() }).collect();
        let records: Vec<String> = (0..n).map(|k| format!("{{ \"a\": {k} }}")).collect();
        src.push_str(&format!(
            "\nval case{case} = () =>\n  val xs: String[] = [{}]\n  val opts: (String | Null)[] = [{}]\n  val rs: R[] = [{}]\n",
            quoted.join(", "),
            opts.join(", "),
            records.join(", ")
        ));
        for _ in 0..4 {
            let i = below(2 * n as u64 + 3) as i64 - (n as i64 + 1);
            src.push_str(&format!("  showAt(xs, rs, opts, {i})\n"));
            let pos = if i < 0 { i + n as i64 } else { i };
            let inside = pos >= 0 && pos < n as i64;
            let at = pos as usize;
            expected.push(format!(
                "{} {} {} {}",
                if inside { &xs[at] } else { "null" },
                if inside { &xs[at] } else { "none" },
                if inside { pos } else { -1 },
                if inside && !holes[at] { &xs[at] } else { "null" },
            ));
        }
        let kept: Vec<&str> = xs.iter().zip(&holes).filter(|(_, &h)| !h).map(|(x, _)| x.as_str()).collect();
        src.push_str(
            "  val kept = opts.compact()\n  print(\"${kept.length()} ${kept.reduce(\"\", (a, x) => \"${a}${x}\")}\")\n  var all = \"\"\n  xs.for(x => all = \"${all}${x}\")\n  print(\"[${all}]\")\n",
        );
        expected.push(format!("{} {}", kept.len(), kept.concat()).trim_end().to_string());
        expected.push(format!("[{}]", xs.concat()));

        // A map walked by its keys and values while the body overwrites and adds entries.
        let mut ks: Vec<i64> = Vec::new();
        for _ in 0..below(6) {
            let k = below(20) as i64;
            if !ks.contains(&k) {
                ks.push(k);
            }
        }
        src.push_str("  val m: { Int32: Int32 } = {}\n  val f: { String: Float64 } = {}\n");
        for &k in &ks {
            src.push_str(&format!("  m[{k}] = {}\n  f[\"k{k}\"] = {k}.5\n", k * 3));
        }
        src.push_str(
            "  var sum = 0\n  keys(m).for(k => sum = sum + k)\n  values(m).for(v => sum = sum + v)\n  var total = 0.0\n  values(f).for(v => total = total + v)\n  var names = \"\"\n  keys(f).for(k => names = \"${names}${k}\")\n  val listed = keys(m)\n  var again = 0\n  listed.for(k => again = again * 31 + k)\n  print(\"${sum} ${total} ${names} ${again}\")\n  var seen = 0\n  keys(m).for(k =>\n    seen = seen * 31 + k\n    m[k] = 0\n    m[k + 100] = k\n  )\n  print(\"${seen} ${keys(m).length()}\")\n",
        );
        let sum: i64 = ks.iter().map(|k| k * 4).sum();
        let total: f64 = ks.iter().map(|&k| k as f64 + 0.5).sum();
        let names: String = ks.iter().map(|k| format!("k{k}")).collect();
        let fold = ks.iter().fold(0i64, |a, &k| (a * 31 + k) as i32 as i64);
        let total = if ks.is_empty() { "0.0".to_string() } else { format!("{total:?}") };
        expected.push(format!("{sum} {total} {names} {fold}"));
        expected.push(format!("{fold} {}", ks.len() * 2));

        // CSV records with missing columns and fields that need quoting.
        let fields = ["plain", "a,b", "say \"hi\"", "two\nlines", ""];
        let rows: Vec<Vec<Option<&str>>> = (0..1 + below(3))
            .map(|_| (0..3).map(|_| (below(4) != 0).then(|| fields[below(5) as usize])).collect())
            .collect();
        let literal = |s: &str| s.replace('"', "\\\"").replace('\n', "\\n");
        src.push_str("  val records: { String: String }[] = []\n");
        for (r, row) in rows.iter().enumerate() {
            src.push_str(&format!("  val row{r}: {{ String: String }} = {{}}\n"));
            for (c, field) in row.iter().enumerate() {
                if let Some(field) = field {
                    src.push_str(&format!("  row{r}[\"c{c}\"] = \"{}\"\n", literal(field)));
                }
            }
            src.push_str(&format!("  push(records, row{r})\n"));
        }
        src.push_str("  print(stringifyRecords(records, { \"columns\": [\"c2\", \"c0\", \"c1\"] }))\n");
        let quote = |s: &str| {
            if s.contains([',', '"', '\n', '\r']) {
                format!("\"{}\"", s.replace('"', "\"\""))
            } else {
                s.to_string()
            }
        };
        let mut csv = vec!["c2,c0,c1".to_string()];
        for row in &rows {
            csv.push([2, 0, 1].map(|c| quote(row[c].unwrap_or(""))).join(","));
        }
        expected.extend(csv.join("\n").lines().map(str::to_string).filter(|l| !l.is_empty()));

        let (y, mo, d, h, ms) =
            (below(5) as i64 * 400 - 800, below(15) as i64 - 1, below(34) as i64 - 1, below(27) as i64 - 1, below(1100) as i64 - 50);
        src.push_str(&format!(
            "  val t = dateTime({y}i64, {mo}i64, {d}i64, {h}i64, 30i64, 0i64, {ms}i64)\n  print(match t\n    is Error => t[\"message\"]\n    else => \"${{t[\"year\"]}} ${{t[\"day\"]}} ${{t[\"millis\"]}}\")\n"
        ));
        let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let days = match mo {
            2 => 28 + leap as i64,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        expected.push(if !(1..=12).contains(&mo) {
            format!("month out of range (1-12): {mo}")
        } else if d < 1 || d > days {
            format!("day out of range for {y}-{mo}: {d}")
        } else if !(0..=23).contains(&h) {
            format!("hour out of range (0-23): {h}")
        } else if !(0..=999).contains(&ms) {
            format!("millis out of range (0-999): {ms}")
        } else {
            format!("{y} {d} {ms}")
        });
    }
    for case in 0..40 {
        src.push_str(&format!("case{case}()\n"));
    }
    let lines = |out: Vec<String>| out.iter().map(|l| l.trim_end().to_string()).collect::<Vec<_>>();
    let expected = lines(expected);
    assert_eq!(lines(run(&src)), expected);
    let mut unoptimised = lin_cmd();
    unoptimised.env("LIN_NO_OPT", "1");
    let out = Command::new(compiled_ok(unoptimised, &src)).output().expect("run the unoptimised build");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = String::from_utf8_lossy(&out.stdout);
    assert_eq!(lines(out.lines().filter(|l| !l.is_empty()).map(str::to_string).collect()), expected);
}

/// A `var` temporary, a divided index and a swap that ends an `if` still exchange the slots; a list of
/// numbers is read and written where it is.
#[test]
fn test_swaps_that_end_a_block_exchange_slots_and_number_lists_do_not() {
    let src = r#"import { print } from "std/io"
import { push, length } from "std/array"
import { range, for, while } from "std/iter"

type R = { "id": Int32, "name": String }

val withVar = (xs: R[], i: Int32, j: Int32): Null =>
  var t = xs[i]
  xs[i] = xs[j]
  xs[j] = t

val divided = (xs: String[], n: Int32): Null =>
  val t = xs[n / 2]
  xs[n / 2] = xs[n % 3]
  xs[n % 3] = t

val ifEnds = (xs: String[], i: Int32, c: Boolean): Null =>
  if c then
    val t = xs[i]
    xs[i] = xs[0]
    xs[0] = t

val elseToo = (xs: R[], i: Int32, c: Boolean): Null =>
  if c then
    val t = xs[i]
    xs[i] = xs[0]
    xs[0] = t
  else
    print("no")

val valueUsed = (xs: R[], i: Int32, c: Boolean): R | Null =>
  return if c then
    val t = xs[i]
    xs[i] = xs[0]
    xs[0] = t
  else
    null

val records = (): R[] =>
  val xs: R[] = []
  range(0, 5).for(i => xs.push({ "id": i, "name": "n${i}" }))
  return xs

val ids = (xs: R[]): String =>
  var s = ""
  range(0, xs.length()).for(i =>
    s = "${s}${xs[i]["id"]}"
  )
  return s

val numbers = (xs: Int32[]): Null =>
  range(0, xs.length()).for(_ =>
    range(0, xs.length() - 1).for(i =>
      if xs[i] > xs[i + 1] then
        val t = xs[i]
        xs[i] = xs[i + 1]
        xs[i + 1] = t
    )
  )

val pair: [String, String] = ["a", "b"]
val asList: String[] = pair

var total = 0
range(0, 500).for(_ =>
  val rs = records()
  val ws = ["a", "b", "c", "d"]
  withVar(rs, 0, 4)
  divided(ws, 5)
  ifEnds(ws, 3, true)
  ifEnds(ws, 9, false)
  elseToo(rs, 1, true)
  val got = valueUsed(rs, 2, true)
  if total == 0 then print("${ids(rs)} ${ws} ${got}")
  total = total + rs.length())

ifEnds(asList, 1, true)
val ns = [3, 1, 2]
numbers(ns)
print("${total} ${asList} ${ns}")
"#;
    let out = run(src);
    assert_eq!(out.len(), 2, "{out:?}");
    assert_eq!(out[1], r#"2500 ["b", "a"] [1, 2, 3]"#);
    if let Some(sanitized) = run_asan_case(src, true, true) {
        assert_eq!(sanitized, out);
    }
    let ir = build_ir(src);
    let body = |name: &str| {
        ir.split("\ndefine ")
            .find(|f| f.lines().next().is_some_and(|l| l.contains(&format!("@{name}("))))
            .unwrap_or_else(|| panic!("no {name}"))
            .split("\n}")
            .next()
            .unwrap()
            .to_string()
    };
    for name in ["withVar", "divided", "ifEnds", "elseToo"] {
        assert!(body(name).contains("swap_slot"), "{name} copies its elements:\n{}", body(name));
    }
    assert!(!body("numbers").contains("lin_list_swap"), "a number swap takes the call:\n{}", body("numbers"));
}

/// A comparator of `(a - b).toInt32()` sorts by the key, and calls the comparator where two keys are
/// further apart than an `Int32` holds, giving what it gives written any other way.
#[test]
fn test_narrowed_difference_comparators_sort_as_written() {
    let src = r#"import { print } from "std/io"
import { push, sort, length } from "std/array"
import { range, for, map, every } from "std/iter"
import { toInt32 } from "std/number"

type R = { "k": Int64, "n": Int32, "id": Int32 }

val make = (keys: Int64[]): R[] =>
  return range(0, keys.length()).map(i => { "k": keys[i], "n": (keys[i] % 1000i64).toInt32(), "id": i })

val order = (xs: R[]): String =>
  var s = ""
  range(0, xs.length()).for(i =>
    s = "${s} ${xs[i]["id"]}"
  )
  return s

val check = (keys: Int64[]): Null =>
  val xs = make(keys)
  val up = xs.sort((a, b) => (a["k"] - b["k"]).toInt32())
  val upModel = xs.sort((a, b) =>
    val d = (a["k"] - b["k"]).toInt32()
    return d)
  val down = xs.sort((a, b) => (b["k"] - a["k"]).toInt32())
  val downModel = xs.sort((a, b) =>
    val d = (b["k"] - a["k"]).toInt32()
    return d)
  val small = xs.sort((a, b) => (a["n"] - b["n"]).toInt32())
  val smallModel = xs.sort((a, b) =>
    val d = a["n"] - b["n"]
    return d)
  val flat = keys.sort((a, b) => (a - b).toInt32())
  val flatModel = keys.sort((a, b) =>
    val d = (a - b).toInt32()
    return d)
  print("${order(up) == order(upModel)} ${order(down) == order(downModel)} ${order(small) == order(smallModel)} ${"${flat}" == "${flatModel}"}")
  if keys.length() < 8 then print("${order(up)} |${order(down)} | ${flat}")

check([])
check([5i64])
check([3i64, 1i64, 3i64, 2i64])
check([2147483647i64, 0i64, 5i64])
check([2147483648i64, 0i64, 5i64])
check([4294967296i64, 1i64, 0i64])
check([9223372036854775807i64, -9223372036854775807i64, 0i64])
check(range(0, 3000).map(i => ((i * 7919) % 1009).toInt32() * 1000i64 - 400000i64))
check(range(0, 3000).map(i => ((i * 7919) % 1009) * 10000000i64))
"#;
    let out = run(src);
    assert!(out.iter().filter(|l| l.starts_with("t") || l.starts_with("f")).all(|l| l == "true true true true"), "{out:?}");
    assert!(out.contains(&" 1 3 0 2 | 0 2 3 1 | [1, 2, 3, 3]".to_string()), "{out:?}");
    if let Some(sanitized) = run_asan_case(src, true, true) {
        assert_eq!(sanitized, out);
    }
    let ir = build_ir(src);
    assert!(ir.contains("@lin_order_by_difference(") && ir.contains("@lin_sort_by_difference("), "the key is not read out");
}

#[test]
fn test_sorting_fewer_than_two_strings_or_records() {
    let src = r#"import { print } from "std/io"
import { sort, push } from "std/array"
import { range, for, map } from "std/iter"
import { charCode } from "std/string"

type R = { "id": Int32, "name": String }

var total = 0
range(0, 300).for(n =>
  val words = range(0, n % 3).map(i => "w${2 - i}")
  val rs: R[] = range(0, n % 3).map(i => { "id": 2 - i, "name": "n${i}" })
  val a = words.sort((x, y) => x.charCode(1) - y.charCode(1))
  val b = rs.sort((x, y) => x["name"].charCode(1) - y["name"].charCode(1))
  words.push("later")
  if n < 3 then print("${a} ${b}")
  total = total + 1)
print("${total}")
"#;
    let expected = [
        r#"[] []"#,
        r#"["w2"] [{"id": 2, "name": "n0"}]"#,
        r#"["w1", "w2"] [{"id": 2, "name": "n0"}, {"id": 1, "name": "n1"}]"#,
        "300",
    ];
    assert_eq!(run(src), expected);
    if let Some(sanitized) = run_asan_case(src, true, true) {
        assert_eq!(sanitized, expected);
    }
}

// A short list literal that is only walked is never made: its elements are still computed, in order,
// before the loop, and the callbacks see the same values.
const WALKED_LITERAL_PROG: &str = r#"import { print } from "std/io"
import { range, for, map, filter, reduce, some, every, find, while } from "std/iter"
import { push, length, findIndex, indexOf, sum } from "std/array"
import { join } from "std/string"

var calls = 0
val tick = (n: Int32): Int32 =>
  calls = calls + 1
  print("make ${n}")
  return n

val small = (a: Int32): UInt8 => if a > 0 then 200 else 7

val run = (a: Int32, b: Float64): Null =>
  [tick(a), tick(a + 1), tick(a + 2)].for((x, i) => print("for ${x} ${i}"))
  print("${[tick(a), a * 2].map(x => x + calls)}")
  print("${[a, b, 2.5].filter(x => x > 1.0)}")
  print("${[a - 1, a + 1, a - 10, a + 10].filter((to, i) => to >= 0 && i < 3)}")
  print("${[a, a, a, a, a, a, a, a].reduce(0, (acc, x, i) => acc * 2 + x + i)}")
  print("${[a, tick(9)].some(x => x == a)} ${[a, tick(8)].every(x => x == a)} ${[a, a + 1].find(x => x > a)}")
  print("${[a, small(a)].map(x => x)} ${[small(a), small(-a)].reduce(0, (s, x) => s + x)}")
  print("${[a].map(x => "n${x}")}")
  [a, a + 1].for(x =>
    [x, x * 10].for(y =>
      print("${x} ${y}")
    )
  )

var total = 0
range(0, 3).for(r => run(r, r + 0.5))
range(0, 50).for(r =>
  [r, r + 1, r + 2, r + 3].for(to =>
    if to % 3 == 0 then total = total + to
  )
)
print("${total} ${calls}")

val bound = (a: Int32): Int32 =>
  val ns = [tick(a), tick(a + 1)]
  ns.for(n => print("bound ${n}"))
  val ms = [a, a * 3]
  val s = ms.map(m => m + 1).reduce(0, (acc, m) => acc + m)
  val kept = [a, a + 1]
  kept.for(k => print("kept ${k}"))
  val zs = [a, a + 2]
  return s + zs.reduce(0, (acc, z) => acc + z + zs[0]) + kept[0]

print("${bound(4)} ${calls}")

print("${[tick(1), tick(2)].reduce(tick(100), (acc, x) => acc + x)}")
"#;

#[test]
fn test_walked_list_literal_behaves_as_the_list() {
    let expected = vec![
        "make 0",
        "make 1",
        "make 2",
        "for 0 0",
        "for 1 1",
        "for 2 2",
        "make 0",
        "[4, 4]",
        "[2.5]",
        "[1]",
        "247",
        "make 9",
        "make 8",
        "true false 1",
        "[0, 7] 14",
        "[\"n0\"]",
        "0 0",
        "0 0",
        "1 1",
        "1 10",
        "make 1",
        "make 2",
        "make 3",
        "for 1 0",
        "for 2 1",
        "for 3 2",
        "make 1",
        "[11, 12]",
        "[1.5, 2.5]",
        "[0, 2]",
        "502",
        "make 9",
        "make 8",
        "true false 2",
        "[1, 200] 207",
        "[\"n1\"]",
        "1 1",
        "1 10",
        "2 2",
        "2 20",
        "make 2",
        "make 3",
        "make 4",
        "for 2 0",
        "for 3 1",
        "for 4 2",
        "make 2",
        "[18, 20]",
        "[2.0, 2.5, 2.5]",
        "[1, 3]",
        "757",
        "make 9",
        "make 8",
        "true false 3",
        "[2, 200] 207",
        "[\"n2\"]",
        "2 2",
        "2 20",
        "3 3",
        "3 30",
        "1734 18",
        "make 4",
        "make 5",
        "bound 4",
        "bound 5",
        "kept 4",
        "kept 5",
        "40 20",
        "make 1",
        "make 2",
        "make 100",
        "103",
    ];
    assert_eq!(run(WALKED_LITERAL_PROG), expected);
    assert_eq!(run_no_opt(WALKED_LITERAL_PROG), expected);
}

#[test]
fn test_walked_list_literal_allocates_no_list() {
    let ir = build_ir(
        r#"import { for, range } from "std/iter"
var total = 0
val direct = (a: Int32): Null => [a, a + 1].for(x => total = total + x)
val bound = (a: Int32): Null =>
  val ns = [a, a + 1]
  ns.for(x => total = total + x)
direct(1)
bound(2)
"#,
    );
    for name in ["direct", "bound"] {
        let body = ir_function(&ir, name);
        assert!(!body.contains("lin_flat_array_alloc"), "{body}");
    }
}

// Reading an element of a walked literal opens blocks, which the loop with a boxed running value did
// not take as its back edge: the compiler crashed.
#[test]
fn test_reduce_over_a_walked_literal_with_a_union_running_value() {
    let src = r#"import { print } from "std/io"
import { reduce } from "std/iter"
type P = { "n": Int32 }
val pick = (v: Int32): Int32 => v
val a = pick(1)
val b = pick(3)
val u: Int32 | String = "s"
val f: Float64 | String = "s"
val none: Int64 | Null = null
val p: P | Null = null
val any: AnyVal = "s"
print([a].reduce(u, (acc, x) => x))
print([a, b].reduce(u, (acc, x) => if x > 2 then x else acc))
print([a, b].reduce(u, (acc, x) => acc))
print([a, b, a].reduce(f, (acc, x) => x))
print([a, b].reduce(none, (acc, x) => x))
print([a, b].reduce(p, (acc, x): P | Null => { "n": x }))
print([a, b].reduce(any, (acc, x): AnyVal => "v${x}"))
val last = (acc: Int32 | String, x: Int32): Int32 | String => x
print([a, b].reduce(u, last))
"#;
    let expected = ["1", "3", "s", "1.0", "3", r#"{"n": 3}"#, "v3", "3"];
    assert_eq!(run(src), expected);
    assert_eq!(run_no_opt(src), expected);
}

// A list spread into a literal of another number type (`val ys = [...ints, 2.5]`) copied the source
// buffer at its own element width, giving wrong values and reads past its end.
#[test]
fn test_spread_of_another_number_type_converts_each_element() {
    const TYPES: [(&str, &str, &str); 10] = [
        ("Int8", "-5", "127"),
        ("Int16", "-300", "30000"),
        ("Int32", "-70000", "3"),
        ("Int64", "-5000000000", "4"),
        ("UInt8", "200", "1"),
        ("UInt16", "60000", "2"),
        ("UInt32", "4000000000", "6"),
        ("UInt64", "18446744073709551615", "9"),
        ("Float32", "0.1", "2.5"),
        ("Float64", "0.3", "-1.5"),
    ];
    let mut src = String::from("import { print } from \"std/io\"\nimport { toJson } from \"std/json\"\n");
    for (i, (a, x, y)) in TYPES.iter().enumerate() {
        for (j, (b, u, v)) in TYPES.iter().enumerate() {
            src += &format!(
                "val f{i}_{j} = (): Null =>\n  val a0: {a} = {x}\n  val a1: {a} = {y}\n  val xs: {a}[] = [a0, a1]\n  val none: {a}[] = []\n  val b0: {b} = {u}\n  val b1: {b} = {v}\n  val ws: {b}[] = [b0, b1]\n"
            );
            let shapes = [
                ("[...xs, b0]", "[a0, a1, b0]"),
                ("[b0, ...xs]", "[b0, a0, a1]"),
                ("[b0, ...xs, b1]", "[b0, a0, a1, b1]"),
                ("[...xs, ...ws]", "[a0, a1, b0, b1]"),
                ("[...ws, ...none, ...xs, b0]", "[b0, b1, a0, a1, b0]"),
            ];
            for (k, (spread, written)) in shapes.iter().enumerate() {
                src += &format!(
                    "  val s{k} = {spread}\n  val w{k} = {written}\n  if toJson(s{k}) != toJson(w{k}) then\n    print(\"{a} {b} {k}: ${{s{k}}} != ${{w{k}}}\")\n"
                );
            }
            src += &format!("  return null\nf{i}_{j}()\n");
        }
    }
    src += r#"import { range, map, reduce } from "std/iter"
val ints: Int32[] = range(0, 5000).map(i => i - 2500)
val long = [0.5, ...ints, ...ints]
print(long.reduce(0.0, (acc, x) => acc + x))
print("${long[0]} ${long[1]} ${long[5001]} ${long[10000]}")
val bytes: UInt8[] = [200, 1]
val big: UInt64[] = [18446744073709551615]
val target: Float64[] | String = [...bytes, ...big, 2.5]
print(target)
"#;
    let expected = ["-4999.5", "0.5 -2500.0 -2500.0 2499.0", "[200.0, 1.0, 18446744073709552000, 2.5]"];
    assert_eq!(run(&src), expected);
    if let Some(sanitized) = run_asan_case(&src, true, true) {
        assert_eq!(sanitized, expected);
    }
}

/// `pop` and `removeAt(-1)` on a list of records: the list's other names see the shorter list, a record
/// held elsewhere outlives its slot, one that is not is dropped with its fields, and an empty list
/// behaves as any other.
#[test]
fn test_pop_of_a_record_list() {
    let src = r#"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, pop, removeAt, length } from "std/array"
type R = { "n": Int32, "s": String }
val make = (i: Int32): R => { "n": i, "s": "s${i}" }
val xs: R[] = range(0, 6).map(make)
val alias = xs
val held = xs[5]
print("${xs.pop()} ${held["s"]} ${alias.length()}")
xs.pop()
xs.removeAt(-1)
print("${alias}")
val kept = xs.removeAt(-1)
print("${kept} ${xs.length()}")
xs.pop()
xs.pop()
print("${xs.pop()} ${xs.removeAt(-1)} ${xs.length()}")
xs.push(held)
print("${alias} ${held}")
"#;
    let want = "{\"n\": 5, \"s\": \"s5\"} s5 5\n\
        [{\"n\": 0, \"s\": \"s0\"}, {\"n\": 1, \"s\": \"s1\"}, {\"n\": 2, \"s\": \"s2\"}]\n\
        {\"n\": 2, \"s\": \"s2\"} 2\n\
        null null 0\n\
        [{\"n\": 5, \"s\": \"s5\"}] {\"n\": 5, \"s\": \"s5\"}\n";
    let want: Vec<&str> = want.lines().collect();
    assert_eq!(run(src), want);
    assert_eq!(run_no_opt(src), want);

    let leak = |n: u32| {
        format!(
            r#"import {{ range, for }} from "std/iter"
import {{ push, pop, removeAt }} from "std/array"
type R = {{ "n": Int32, "s": String }}
range(0, {n}).for(i =>
  val xs: R[] = [{{ "n": i, "s": "a${{i}}" }}, {{ "n": i, "s": "b${{i}}" }}, {{ "n": i, "s": "c${{i}}" }}]
  val top = xs[2]
  xs.pop()
  xs.removeAt(-1)
  xs.push(top)
  xs.pop()
)
"#
        )
    };
    assert_no_per_call_leak(leak, "pop_record_list");
}

#[test]
fn test_flags_written_into_their_slots_read_back_as_a_list() {
    let src = r#"import { print } from "std/io"
import { range, map, filter, reduce, for } from "std/iter"
import { push, pop, length, arrayAllocateFilled } from "std/array"
val odd = (i: Int32): Boolean => i % 2 == 1
val xs = range(0, 7).map(i => odd(i))
print(xs)
print(xs.filter(x => x))
print([odd(1), odd(2), true])
print([...xs, odd(3), ...xs].filter(x => x).length())
val filled = arrayAllocateFilled(3, odd(1))
filled.push(false)
filled[0] = false
print(filled)
var grown: Boolean[] = []
range(0, 100).for(i => grown.push(odd(i)))
print(grown.reduce(0, (acc, x) => if x then acc + 1 else acc))
val maybe: (Int32 | Null)[] = []
range(0, 20).for(i => maybe.push(if odd(i) then i else null))
print(maybe.filter(x => x != null))
val any: AnyVal = grown
grown.push(true)
print("${any[100]} ${any[1]} ${grown.pop()}")
"#;
    let expected = [
        "[false, true, false, true, false, true, false]",
        "[true, true, true]",
        "[true, false, true]",
        "7",
        "[false, true, true, false]",
        "50",
        "[1, 3, 5, 7, 9, 11, 13, 15, 17, 19]",
        "true true true",
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_no_opt(src), expected);
}

/// `line` without the file a fault location names, which differs from build to build; the line and
/// column stay.
fn without_fault_path(line: &str) -> String {
    match line.find(".lin:") {
        Some(end) => {
            let start = line[..end].rfind('"').map_or(0, |quote| quote + 1);
            format!("{}{}", &line[..start], &line[end + ".lin:".len()..])
        }
        None => line.to_string(),
    }
}

/// The same operations over a `Boolean[]` however it is held: flags typed code made are bytes,
/// parsed and `AnyVal` data stay tagged slots, and nothing may tell them apart.
#[test]
fn test_bool_list_forms_behave_alike() {
    let src = r#"
import { print } from "std/io"
import { push, pop, insertAt, removeAt, set, slice, reverse, unique, indexOf, contains, sortBy, append, length, arrayAllocateFilled } from "std/array"
import { map, filter, reduce, for, find, some, every, range, concat } from "std/iter"
import { toString } from "std/string"
import { toJson } from "std/json"
import { values, deepClone } from "std/object"
import { async, await, frozen } from "std/async"
val id = (b: Boolean): Boolean => b
val mk = (): Boolean[] => [id(true), id(false), id(true), id(true)]
val ops = (xs: Boolean[]): String =>
  val ys = deepClone(xs)
  ys[0] = false
  ys.set(1, id(true))
  ys.push(false)
  ys.insertAt(1, true)
  val gone = ys.removeAt(0)
  val last = ys.pop()
  val [p, q] = xs
  val seen = match xs
    is [true, false, ...rest] => "tf ${rest}"
    else => "other"
  val a: AnyVal = xs
  val kind = match a
    is Int32[] => "ints"
    is Boolean[] => "bools"
    else => "other"
  return "${xs} ${toJson(xs)} ${xs[0]} ${!xs[1]} ${ys} ${gone} ${last} ${xs.slice(1, 3)} ${[...xs, false]} ${xs.concat(xs)} ${xs.reverse()} ${xs.append(false)} ${xs.unique()} ${xs.indexOf(false)} ${xs.contains(true)} ${xs.sortBy(x => x)} ${xs.map(x => !x)} ${xs.filter(x => x).length()} ${xs.reduce(0, (n, x) => if x then n + 1 else n)} ${xs.find(x => !x)} ${xs.some(x => !x)} ${xs.every(x => x)} ${xs == mk()} ${xs == deepClone(xs)} ${p} ${q} ${seen} ${kind} ${a}"

val parsed: AnyVal = [true, false, true, true]
val nested: AnyVal = [[true, false, true, true]]
val held: Boolean[][] = nested
val filled: Boolean[] = arrayAllocateFilled(4, id(true))
filled[1] = false
val built: Boolean[] = []
built.push(true)
built.push(false)
built.push(true)
built.push(id(true))
val union: Boolean[] | Null = parsed
val flags: { String: Boolean } = { "a": true, "b": false, "c": true, "d": true }
val forms: Boolean[][] = [
  mk(), [true, false, true, true], filled, built, range(0, 4).map(i => i != 1), values(flags),
  [false, true, false, true, true].slice(1, 5), frozen(mk()), held[0]
]
val sent = await(async(() => mk()))
if sent is Boolean[] then forms.push(sent)
if parsed is Boolean[] then forms.push(parsed)
forms.push(union ?? [])
val first = ops(forms[0])
print(first)
print(forms.map(f => ops(f) == first))
print(forms.every(f => f == mk()))
"#;
    let expected = [
        "[true, false, true, true] [true,false,true,true] true true [true, true, true, true] false false [false, true] [true, false, true, true, false] [true, false, true, true, true, false, true, true] [true, true, false, true] [true, false, true, true, false] [true, false] 1 true [false, true, true, true] [false, true, false, false] 3 3 false true false true true true false tf [true, true] bools [true, false, true, true]",
        "[true, true, true, true, true, true, true, true, true, true, true, true]",
        "true",
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_no_opt(src), expected);
    assert_eq!(run_rc_exact(src), expected);
}

/// A list typed `Boolean[]` takes nothing but flags through an `AnyVal` view of it, wherever it
/// came from.
#[test]
fn test_bool_list_refuses_other_values_through_anyval() {
    let holds = "the value stored in the list is not of the list's element type";
    for (held, stored) in [
        ("made", "a.push(null)"),
        ("made", "a.push(\"x\")"),
        ("made", "a.push(1)"),
        ("made", "a[0] = null"),
        ("none", "a.push(\"x\")"),
        ("frozen(made)", "a.push(null)"),
        ("frozen(made)", "a.push(1)"),
        ("await(async(() => made))", "a.push(null)"),
        ("await(async(() => made))", "a.push(\"x\")"),
        ("deepClone(made)", "a.push(null)"),
    ] {
        let held = held.replace("made", "mk()");
        let src = format!(
            r#"
import {{ print }} from "std/io"
import {{ push }} from "std/array"
import {{ frozen, async, await }} from "std/async"
import {{ deepClone }} from "std/object"
val mk = (): Boolean[] => [true, false]
val none: Boolean[] = []
val xs = {held}
val a: AnyVal = xs
if a is AnyVal[] then {stored}
print(a)
"#
        );
        let err = run_expect_err(&src);
        let message = if held.starts_with("frozen") { "it is frozen" } else { holds };
        assert!(err.contains(message), "{held}, {stored}: {err}");
    }
}

/// What an empty or parsed list answers to the tests of other list types, and takes afterwards.
#[test]
fn test_bool_list_is_tests_on_empty_and_parsed_lists() {
    let src = r#"
import { print } from "std/io"
import { push, length } from "std/array"
import { toString } from "std/string"
import { frozen } from "std/async"
val empty: Boolean[] = []
val e: AnyVal = empty
print("${e is Int32[]} ${e is String[]}")
val none: Boolean[] = []
val f: AnyVal = frozen(none)
print("${f is Boolean[]} ${f is UInt8[]} ${f is AnyVal[]} ${f is Int32[]}")
val typed: Boolean[] = []
val t: AnyVal = typed
print("${t is Boolean[]} ${t is UInt8[]} ${t is Int32[]} ${t is String[]}")
val v: AnyVal = [true, false]
val w = v
if v is Boolean[] then v.push(true)
if w is AnyVal[] then w.push(null)
print(v)
val o: AnyVal = { "tags": [] }
val tags = o["tags"]
if tags is Boolean[] then print("flags")
if tags is AnyVal[] then tags.push("x")
print(o)
val kind = (x: AnyVal): String =>
  return match x
    is Boolean[] => "flags"
    is String[] => "texts"
    else => "other"
val l: AnyVal = []
print(kind(l))
if l is AnyVal[] then l.push("x")
print("${kind(l)} ${l}")
val b: Boolean[] = [true]
val lists: Boolean[][] = [[false]]
val any: AnyVal = b
if any is Boolean[] then lists.push(any)
b.push(false)
print(lists)
"#;
    let expected = [
        "true true",
        "true true true false",
        "true false false true",
        "[true, false, true, null]",
        "flags",
        "{\"tags\": [\"x\"]}",
        "flags",
        "texts [\"x\"]",
        "[[false], [true, false]]",
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_no_opt(src), expected);
}

/// Callbacks that change the list being walked.
#[test]
fn test_bool_list_changed_by_the_callback_walking_it() {
    let src = r#"
import { print } from "std/io"
import { push, pop } from "std/array"
import { for, some, every, find } from "std/iter"
val mk = (): Boolean[] => [true, false, true, false]
val grow = mk()
grow.for(x => grow.push(x))
print(grow)
val a = mk()
print(a.some(x => a.pop() == false))
val b = mk()
print(b.every(x => b.pop() == true))
val c = mk()
print(c.find(x => c.pop() == false))
"#;
    let expected = ["[true, false, true, false, true, false, true, false]", "true", "false", "true"];
    assert_eq!(run(src), expected);
    assert_eq!(run_no_opt(src), expected);
}

/// Random reads and writes of a `Boolean[]`, typed and parsed, against the same steps on a `UInt8[]`.
#[test]
fn test_bool_list_random_steps_match_a_byte_list() {
    let src = r#"
import { print } from "std/io"
import { push, pop, insertAt, removeAt, slice, reverse, length, arrayAllocateFilled } from "std/array"
import { map, filter, reduce, for, range, concat } from "std/iter"
val run = (flags: Boolean[], seed: Int32): Boolean =>
  var xs = flags
  var model: UInt8[] = flags.map((f): UInt8 => if f then 1u8 else 0u8)
  var state = seed
  var same = true
  val next = (below: Int32): Int32 =>
    state = (state * 75 + 74) % 65537
    return state % below
  range(0, 3000).for(step =>
    val op = next(9)
    val flag = next(2) == 1
    val byte: UInt8 = if flag then 1u8 else 0u8
    if op == 0 then
      xs.push(flag)
      model.push(byte)
    else if xs.length() == 0 then
      xs.push(flag)
      model.push(byte)
    else
      val at = next(xs.length())
      if op == 1 then
        same = same && xs.pop() == (model.pop() == 1u8)
      else if op == 2 then
        xs[at] = flag
        model[at] = byte
      else if op == 3 then
        same = same && xs[at] == (model[at] == 1u8)
      else if op == 4 then
        xs.insertAt(at, flag)
        model.insertAt(at, byte)
      else if op == 5 then
        same = same && xs.removeAt(at) == (model.removeAt(at) == 1u8)
      else if op == 6 && next(20) == 0 then
        xs = xs.slice(at / 2, xs.length())
        model = model.slice(at / 2, model.length())
      else if op == 7 && next(20) == 0 then
        same = same && xs.filter(x => x).length() == model.filter(x => x == 1u8).length()
      else if op == 8 && next(40) == 0 then
        xs = xs.reverse()
        model = model.reverse()
  )
  return same && xs == model.map(b => b == 1u8)
val parsed: AnyVal = [true, false, true]
val tagged: Boolean[] = parsed
range(1, 40).for(seed =>
  val typed: Boolean[] = [true, false]
  val other: Boolean[] = [...tagged]
  if !run(typed, seed) || !run(other, seed) || !run(tagged, seed) then print("differs at ${seed}")
)
print("done")
"#;
    assert_eq!(run(src), ["done"]);
    assert_eq!(run_no_opt(src), ["done"]);
    assert_eq!(run_rc_exact(src), ["done"]);
}

/// A parsed list tested as a number list is packed as one and keeps that width.
#[test]
fn test_parsed_list_tested_as_numbers_takes_only_numbers() {
    for (list, found, stored, message) in [
        ("[]", "print(v.length())", "v.push(\"x\")", "cannot store a String into a flat Int32 array"),
        ("[1, 2]", "v.push(3)", "v.push(null)", "cannot store a Null into a flat Int32 array"),
    ] {
        let src = format!(
            r#"
import {{ print }} from "std/io"
import {{ push, length }} from "std/array"
val v: AnyVal = {list}
val w = v
if v is Int32[] then {found}
if w is AnyVal[] then {stored}
print(v)
"#
        );
        let err = run_expect_err(&src);
        assert!(err.contains(message), "{list}: {err}");
    }
}

/// Emptied lists of flags become tagged lists when a list type is tested, and take flags again, in
/// memory other lists have just used.
#[test]
fn test_bool_list_emptied_and_tested_takes_flags_again() {
    let src = r#"
import { print } from "std/io"
import { push, pop, length, slice } from "std/array"
import { for, range, map } from "std/iter"
var kept = 0
range(0, 2000).for(i =>
  val noise = ["${i}, false, ", "x", "y", "z"]
  val made: Boolean[] = range(0, 3).map(j => j == 0)
  val cut = made.slice(1, 1)
  made.pop()
  made.pop()
  made.pop()
  val lists: Boolean[][] = [made, cut]
  lists.for(l =>
    val a: AnyVal = l
    if a is String[] then kept = kept + 1
    l.push(true)
    l.push(noise.length() == 4)
    kept = kept + l.length()
  )
)
print(kept)
"#;
    let expected = ["12000"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
}

/// A list's form can change in the middle of a loop that holds its header: an empty list of flags
/// becomes a tagged list when an `AnyVal` view of it is tested as another list type.
#[test]
fn test_bool_list_retyped_under_a_loop_that_holds_its_header() {
    let src = r#"
import { print } from "std/io"
import { push, pop, length } from "std/array"
import { for, range } from "std/iter"
import { toString } from "std/string"
val test = (a: AnyVal): String => "${a is Int32[]} ${a is String[]} ${a is Boolean[]}"
val run = (f: Boolean[], how: Int32): String =>
  val a: AnyVal = f
  var seen = ""
  val look = () => seen = test(a)
  range(0, 6).for(i =>
    if i == 0 then
      if how == 0 then seen = "${a is Int32[]} ${a is String[]} ${a is Boolean[]}"
      if how == 1 then seen = test(a)
      if how == 2 then range(0, 1).for(x => look())
    f.push(i % 2 == 0)
    if a is Boolean[] then a.push(true)
    f[i] = !f[i]
  )
  var read = ""
  range(0, f.length()).for(i => read = "${read}${if f[i] then 1 else 0}")
  return "${seen} ${read} ${f}"
val popped = (): Boolean[] =>
  val f: Boolean[] = [true, false, true]
  f.pop()
  f.pop()
  f.pop()
  return f
range(0, 3).for(how =>
  val empty: Boolean[] = []
  print(run(empty, how))
  print(run(popped(), how))
)
val emptied: Boolean[] = []
var out = ""
range(0, 5).for(i =>
  emptied.push(i > 1)
  out = "${out}${emptied[0]} "
  emptied.pop()
  val a: AnyVal = emptied
  out = "${out}${a is Int32[]} "
)
print(out)
"#;
    let row = "true true true 001000011101 [false, false, true, false, false, false, false, true, true, true, false, true]";
    let got = run(src);
    assert_eq!(got[..6], vec![row; 6], "{got:?}");
    assert_eq!(got[6], "false true false true true true true true true true ", "{got:?}");
    assert_eq!(run_no_opt(src), got);
    assert_eq!(run_rc_exact(src), got);
}

/// Empty lists of flags that another thread can read do not change form, and answer as they do
/// elsewhere.
#[test]
fn test_bool_list_read_by_a_thread_keeps_its_storage() {
    let src = r#"
import { print } from "std/io"
import { push, length } from "std/array"
import { async, await, shared, get, parallel } from "std/async"
import { range, for, map } from "std/iter"
import { toString } from "std/string"
val none: Boolean[] = []
val flags = { "f": none }
val test = (a: AnyVal): String => "${a is Int32[]} ${a is String[]} ${a is Boolean[]}"
range(0, 50).for(i =>
  parallel([() => test(none), () => test(flags["f"]), () => test(none), () => "${none.length()}${flags}"])
)
print(test(none))
print("${none.length()}${flags}")
val box = shared(none)
val got = box.get()
print(test(got))
val sent = await(async(() => test(none)))
print(sent)
"#;
    // A test against `Boolean[]` types the list, so the earlier answers for it go.
    let expected = ["false true true", "0{\"f\": []}", "true true true", "false true true"];
    assert_eq!(run(src), expected);
    assert_eq!(run_no_opt(src), expected);
    assert_eq!(run_rc_exact(src), expected);
}

/// Stores into a parsed list in a loop, over flags and over what a soundness hole let in, which
/// the store has to release.
#[test]
fn test_bool_list_stores_into_tagged_slots_in_a_loop() {
    let src = r#"
import { print } from "std/io"
import { push, length } from "std/array"
import { for, range } from "std/iter"
import { toString } from "std/string"
range(0, 50).for(round =>
  val v: AnyVal = [true, false]
  val w = v
  if v is Boolean[] then
    range(0, 8).for(i =>
      if w is AnyVal[] then w.push("text ${round} ${i}")
      v[i] = i % 3 == 0
      v[v.length() - 1] = v[i]
    )
    if round == 49 then print("${v} ${w}")
)
val made: Boolean[] = [true, false, true]
range(0, 100).for(i => made[i % 3] = !made[(i + 1) % 3])
print(made)
"#;
    let row = "[true, false, false, true, false, false, true, false, true, false]";
    let expected = [format!("{row} {row}"), "[true, false, false]".to_string()];
    assert_eq!(run(src), expected);
    assert_eq!(run_no_opt(src), expected);
    assert_eq!(run_rc_exact(src), expected);
}

// A push that grows its list, or finds it tagged, leaves the generated function through a stub
// which preserves the registers, so the function around it saves nothing for the call.
const PUSH_SLOW_PATHS: &str = r#"
import { print } from "std/io"
import { range, for } from "std/iter"
import { push, length } from "std/array"

val fill = (ints: Int32[], wide: Float64[], flags: Boolean[], n: Int32): Float64 =>
  var total = 0.5
  var scaled = 1.25
  range(0, n).for(i =>
    ints.push(i)
    wide.push(total)
    flags.push(i % 3 == 0)
    total = total + scaled
    scaled = scaled * 1.0
  )
  return total + scaled

val ints: Int32[] = []
val wide: Float64[] = []
val flags: Boolean[] = []
print("${fill(ints, wide, flags, 100)} ${length(ints)} ${ints[99]} ${wide[99]} ${flags[99]}")
"#;

#[test]
fn test_push_slow_paths_are_outlined() {
    assert_eq!(run(PUSH_SLOW_PATHS), vec!["126.75 100 99 124.25 true"]);
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_cold_{}.lin", id));
    let bin = ws.join(format!("target/lin_test_cold_{}", id));
    std::fs::write(&src, PUSH_SLOW_PATHS).unwrap();
    let out = lin_cmd()
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .env("LIN_BUILD_CACHE", "0")
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ir = std::fs::read_to_string(format!("{}.ll", bin.display())).unwrap();
    assert!(ir.contains("call preserve_mostcc void @__lin_flat_array_push_i32.cold"), "growth is not outlined:\n{ir}");
    let direct = ir.matches("call void @lin_flat_array_push_i32(").count();
    assert_eq!(direct, 1, "only the stub calls the runtime push");
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&bin);
    let _ = std::fs::remove_file(format!("{}.ll", bin.display()));
}

// A fault raised under the stub unwinds through it to the thread which awaits.
#[test]
fn test_fault_unwinds_through_a_push_stub() {
    let source = r#"
import { print } from "std/io"
import { range, for } from "std/iter"
import { push, length } from "std/array"
import { async, await, frozen } from "std/async"

val add = (xs: Int32[], n: Int32): Int32 =>
  range(0, n).for(i => xs.push(i))
  return length(xs)

val shared = frozen([1, 2, 3])
val result = await(async(() => add(shared, 10)))
print(if result is Error then result["message"] else "${result}")
print("${length(shared)}")
"#;
    let out = run(source);
    assert!(out[0].contains("read-only"), "{out:?}");
    assert_eq!(out[1], "3");
}

// A field read out of a record nothing writes is held by the record for as long as its owner, so a
// call which writes other things does not make the read take a reference.
#[test]
fn test_field_of_an_unwritten_record_takes_no_reference_across_writes() {
    let walks = r#"
export type Walks = { "to": Int32[] }
export val stop = (walks: Walks, i: Int32): Int32 => walks["to"][i]
"#;
    let main = r#"
import { print } from "std/io"
import { push } from "std/array"
import { range, for } from "std/iter"
import { Walks, stop } from "./walks"

type Table = { "walks": Walks, "change": Int32[] }
type Labels = { "present": Int32[], "seen": Int32[] }

val note = (labels: Labels, n: Int32): Boolean =>
  if n > labels["present"][0] then
    return false
  labels["present"][0] = n
  labels["seen"].push(n)
  return true

val mark = (table: Table, labels: Labels): Int32 =>
  val change = table["change"]
  val walks = table["walks"]
  var total = 0
  if labels.note(1 + change[0]) then
    total = 1
  range(0, 2).for(i =>
    total = total + stop(walks, i)
    if labels.note(total + change[0]) then
      total = total + 1
  )
  return total

val table: Table = { "walks": { "to": [3, 4] }, "change": [0] }
val labels: Labels = { "present": [100], "seen": [] }
print("${mark(table, labels)} ${labels["seen"]}")
"#;
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = ws.join(format!("target/lin_test_field_{id}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("walks.lin"), walks).unwrap();
    std::fs::write(dir.join("main.lin"), main).unwrap();
    let bin = dir.join("main");
    let out = lin_cmd()
        .env("LIN_DUMP_FINAL_IR", "mark")
        .env("LIN_VERIFY_RC", "exact")
        .env("LIN_BUILD_CACHE", "0")
        .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .output()
        .unwrap();
    let ir = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && ir.contains("FieldGet {"), "{ir}");
    assert!(!ir.contains("Retain {"), "mark retains a field it only borrows:\n{ir}");
    let run = std::process::Command::new(&bin).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "8 [1]\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_field_of_a_written_record_keeps_its_reference_across_writes() {
    let source = r#"
import { print } from "std/io"
import { push } from "std/array"

type Walks = { "to": Int32[] }
type Table = { "walks": Walks }

val replace = (table: Table): Null =>
  table["walks"] = { "to": [9, 9] }

val mark = (table: Table): Int32 =>
  val walks = table["walks"]
  replace(table)
  return walks["to"][0] + walks["to"][1] + table["walks"]["to"][0]

val table: Table = { "walks": { "to": [3, 4] } }
print("${mark(table)}")
"#;
    assert_eq!(run_env(source, &[("LIN_VERIFY_RC", "exact")]), vec!["16"]);
    assert!(function_retains(source, "mark"), "mark must hold the walks which replace() drops");
}

#[test]
fn test_element_of_a_list_in_an_unwritten_record_keeps_its_reference() {
    let source = r#"
import { print } from "std/io"

type Table = { "rows": Int32[][] }

val replace = (rows: Int32[][]): Null =>
  rows[0] = [9, 9]

val mark = (table: Table): Int32 =>
  val row = table["rows"][0]
  replace(table["rows"])
  return row[0] + row[1] + table["rows"][0][0]

val table: Table = { "rows": [[3, 4]] }
print("${mark(table)}")
"#;
    assert_eq!(run_env(source, &[("LIN_VERIFY_RC", "exact")]), vec!["16"]);
    assert!(function_retains(source, "mark"), "mark must hold the row which replace() drops");
}

// `pop` of a `Boolean[]` shortens a byte list in line; a read-only or empty list does what it did.
#[test]
fn test_pop_of_a_boolean_list() {
    let source = r#"
import { print } from "std/io"
import { push, pop, length } from "std/array"
import { while } from "std/iter"

val drain = (flags: Boolean[]): Int32 =>
  var n = 0
  while(() =>
    if length(flags) == 0 then
      return false

    flags.pop()
    n = n + 1
    return true
  )
  return n

val flags: Boolean[] = []
flags.push(true)
flags.push(false)
flags.push(true)
flags.pop()
print("${flags} ${drain(flags)} ${length(flags)}")
flags.pop()
print("${length(flags)}")
"#;
    assert_eq!(run(source), vec!["[true, false] 2 0", "0"]);
    let read_only = r#"
import { pop } from "std/array"
import { frozen } from "std/async"

val shared = frozen([true])
shared.pop()
"#;
    assert!(run_expect_err(read_only).contains("read-only"));
}

// The inliner is not charged for the fault calls of a function's bounds checks, so a small function
// which reads several lists is inlined into its callers, and still faults where it did. A function
// whose own work is large is not.
const LIST_READERS: &str = r#"
import { print } from "std/io"
import { range, for } from "std/iter"
import { push } from "std/array"

val reach = (open: Int32[], shut: Int32[], cost: Int32[], w: Int32, t: Int32): Int32 =>
  var best = 1000000
  range(open[w], open[w + 1]).for(i =>
    if shut[i] >= t && t + cost[i] < best then
      best = t + cost[i]
  )
  return best

val mix = (x: Int32[], i: Int32): Int32 =>
  var h = x[i]
  h = h * 31 + x[i + 1] + h / 7 + h % 11
  h = h * 37 + x[i + 2] + h / 13 + h % 17
  h = h * 41 + x[i + 3] + h / 19 + h % 23
  h = h * 43 + x[i + 4] + h / 29 + h % 31
  h = h * 47 + x[i + 5] + h / 37 + h % 41
  h = h * 53 + x[i + 6] + h / 43 + h % 47
  h = h * 59 + x[i + 7] + h / 53 + h % 59
  h = h * 61 + x[i + 8] + h / 61 + h % 67
  h = h * 67 + x[i + 9] + h / 71 + h % 73
  h = h * 71 + x[i + 10] + h / 79 + h % 83
  h = h * 73 + x[i + 11] + h / 89 + h % 97
  h = h * 79 + x[i + 12] + h / 101 + h % 103
  h = h * 83 + x[i + 13] + h / 107 + h % 109
  h = h * 89 + x[i + 14] + h / 113 + h % 127
  return h

val open: Int32[] = [0, 2, 3]
val shut: Int32[] = [5, 50, 50]
val cost: Int32[] = [1, 2, 3]
val x: Int32[] = []
range(0, 40).for(i => x.push(i))
var total = 0
range(0, 2).for(w => total = total + reach(open, shut, cost, w, 10) + mix(x, w))
range(0, 2).for(w => total = total + reach(open, shut, cost, w, 3) - mix(x, w))
print("${total}")
print("${reach(open, shut, cost, 2, 0)}")
"#;

#[test]
fn test_fault_calls_do_not_count_against_inlining() {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_readers_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_readers_{id}"));
    std::fs::write(&src, LIST_READERS).unwrap();
    let out = lin_cmd()
        .env("LIN_EMIT_IR", "1")
        .env("LIN_BUILD_CACHE", "0")
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ir = std::fs::read_to_string(format!("{}.ll", bin.display())).unwrap();
    let defined = |name: &str| ir.lines().any(|l| l.starts_with("define") && l.contains(&format!("@{name}(")));
    assert!(!defined("reach"), "reach is not inlined:\n{ir}");
    assert!(defined("mix"), "mix is inlined:\n{ir}");
    let run = std::process::Command::new(&bin).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "35\n");
    let fault = String::from_utf8_lossy(&run.stderr);
    assert!(!run.status.success() && fault.contains("out of bounds") && fault.contains(":8:"), "{fault}");
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&bin);
    let _ = std::fs::remove_file(format!("{}.ll", bin.display()));
}

/// The optimised IR of `source` with its loops not copied (`lin_ir::range_copy`), so that IRCE alone
/// is at work, and what running it prints.
fn optimised_ir_and_run(source: &str) -> (String, std::process::Output) {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_irce_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_irce_{id}"));
    std::fs::write(&src, source).unwrap();
    let out = lin_cmd()
        .env("LIN_NO_RANGE_COPY", "1")
        .env("LIN_EMIT_IR", "1")
        .env("LIN_BUILD_CACHE", "0")
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ir = std::fs::read_to_string(format!("{}.ll", bin.display())).unwrap();
    let run = std::process::Command::new(&bin).output().unwrap();
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&bin);
    let _ = std::fs::remove_file(format!("{}.ll", bin.display()));
    (ir, run)
}

// A loop over one row of a table of offsets usually runs a few times, so it is not split into the
// loops which run without bounds checks; it checks every read, and faults as before. A loop whose
// bounds are not neighbouring elements of one list is still split.
#[test]
fn test_loop_over_a_table_row_is_not_split() {
    let program = |end: &str| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ arrayAllocateFilled, push, slice }} from "std/array"

val reach = (open: Int32[], shut: Int32[], cost: Int32[], w: Int32, t: Int32): Int32 =>
  var best = 1000000
  range(open[w], {end}).for(i =>
    if shut[i] >= t && t + cost[i] < best then
      best = t + cost[i]
  )
  return best

val open: Int32[] = []
range(0, 21).for(i => open.push(i * 30))
val shut = arrayAllocateFilled(600, 50)
val cost = arrayAllocateFilled(600, 3)
var total = 0
range(0, 19).for(w => total = total + reach(open, shut, cost, w, w))
print("${{total}}")
print("${{reach(open, shut.slice(0, 40), cost, 1, 0)}}")
"#
        )
    };
    for (end, split) in [("open[w + 1]", false), ("open[w + 2]", true)] {
        let (ir, run) = optimised_ir_and_run(&program(end));
        assert_eq!(ir.contains("main.exit.selector"), split, "{end}:\n{ir}");
        assert_eq!(String::from_utf8_lossy(&run.stdout), "228\n", "{end}");
        let fault = String::from_utf8_lossy(&run.stderr);
        assert!(!run.status.success() && fault.contains("out of bounds"), "{end}: {fault}");
    }
}

#[test]
fn test_list_header_is_read_again_after_a_call_which_grows_it() {
    let output = run(r#"
import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"
import { push } from "std/array"

val grow = (xs: Int32[], depth: Int32): Int32 =>
  if depth <= 0 then push(xs, 1000)
  return if depth <= 1 then 1 else grow(xs, depth - 1) + grow(xs, depth - 2)

val outer = (xs: Int32[], depth: Int32): Int32 => return grow(xs, depth) + 1

val through = (a: Int32[], b: Int32[]): Int32 =>
  var total = 0
  range(0, 40).for(i =>
    total = total + a[i] % 7
    total = total + outer(b, 3) % 3
    total = total + a[i + 1] % 5
  )
  return total

val xs = [1, 2]
var held = { "list": [1, 2] }
val replace = (depth: Int32): Int32 =>
  if depth <= 0 then held["list"] = [depth, depth + 1, held["list"][0] + 1]
  return if depth <= 1 then 1 else replace(depth - 1) + replace(depth - 2)

var seen = [5]
val byCapture = (depth: Int32): Int32 =>
  if depth <= 0 then push(seen, depth)
  return if depth <= 1 then 1 else byCapture(depth - 1) + byCapture(depth - 2)

print(toString(through(xs, xs)))

var sum = 0
range(0, 30).for(j =>
  sum = sum + held["list"][0]
  sum = sum + replace(2)
  sum = sum + held["list"][2]
)
print(toString(sum))

var lengths = 0
range(0, 30).for(k =>
  lengths = lengths + seen[k]
  lengths = lengths + byCapture(2)
  lengths = lengths + seen[k + 1]
)
print(toString(lengths))
"#);
    assert_eq!(output, ["273", "92", "65"]);
}

#[test]
fn test_a_call_which_only_writes_elements_is_marked_as_keeping_list_headers() {
    let ll = arrays_emitted_ir(r#"
import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"
import { push } from "std/array"

val note = (out: Int32[], depth: Int32): Int32 =>
  out[0] = out[0] + 1
  return if depth <= 1 then depth else note(out, depth - 1) + note(out, depth - 2)

val total = (xs: Int32[], out: Int32[]): Int32 =>
  var sum = 0
  range(0, 3).for(i =>
    sum = sum + xs[i] + note(out, xs[i])
  )
  return sum

val out = [0]
val xs: Int32[] = []
range(0, 3).for(i => push(xs, out[0] + i + 3))
print(toString(total(xs, out) + out[0]))
"#);
    let marked = ll.lines().any(|line| line.contains(" @note(") && line.contains("call ") && line.contains("!noalias"));
    assert!(marked, "{ll}");
}

fn arrays_emitted_ir(source: &str) -> String {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_headers_{id}.lin"));
    let bin_path = scratch(&format!("headers_{id}"));
    fs::write(&src_path, source).unwrap();
    let out = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    let _ = fs::remove_file(&src_path);
    assert!(out.status.success(), "compilation failed:\n{}", String::from_utf8_lossy(&out.stderr));
    let ll = fs::read_to_string(bin_path.with_extension("ll")).expect("LLVM IR not emitted");
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(bin_path.with_extension("ll"));
    ll
}

#[test]
fn test_list_headers_are_judged_by_the_symbol_called_not_the_function_name() {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = ws.join(format!("target/lin_test_headers_names_{id}"));
    fs::create_dir_all(&dir).unwrap();
    // Long, so that it stays a call.
    let branches: String = (100..160).map(|i| format!("  if depth == {i} then push(xs, {i})\n")).collect();
    fs::write(
        dir.join("grow.lin"),
        format!(
            "import {{ push }} from \"std/array\"\n\nexport val grow = (xs: Int32[], depth: Int32): Int32 =>\n  \
             if depth <= 0 then push(xs, 1000)\n{branches}  \
             return if depth <= 1 then 1 else grow(xs, depth - 1) + grow(xs, depth - 2)\n"
        ),
    )
    .unwrap();
    fs::write(
        dir.join("main.lin"),
        r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
import { noop } from "./squat"
import { grow } from "./grow"

val outer = (xs: Int32[], depth: Int32): Int32 =>
  return if depth <= 1 then grow(xs, depth) else outer(xs, depth - 1) + outer(xs, depth - 2)

val through = (xs: Int32[]): Int32 =>
  var total = 0
  range(0, 40).for(i =>
    total = total + xs[i] % 7
    total = total + outer(xs, xs[0] + 2) % 3
    total = total + xs[i + 1] % 5
    total = total + outer(xs, xs[i] % 5) % 2
    total = total + xs[i + 2] % 5 + outer(xs, xs[i + 1] % 6) % 2 + xs[i + 3] % 3
  )
  return total

val xs = [1, 2]
val out = through(xs) + noop(0)
print(if out > 0 then "read" else "none")
"#,
    )
    .unwrap();
    let squat = |body: &str, optimised: bool| {
        fs::write(dir.join("squat.lin"), format!("import {{ grow }} from \"./grow\"\n\nexport val noop = (x: Int32): Int32 =>\n{body}"))
            .unwrap();
        let bin = dir.join("main");
        let mut build = lin_cmd();
        build.args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()]).env("LIN_EMIT_IR", "1");
        if !optimised {
            build.env("LIN_NO_OPT", "1");
        }
        let out = build
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin");
        assert!(out.status.success(), "compilation failed:\n{}", String::from_utf8_lossy(&out.stderr));
        let run = Command::new(&bin).output().expect("failed to run compiled binary");
        assert!(run.status.success(), "runtime error:\n{}", String::from_utf8_lossy(&run.stderr));
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "read");
        fs::read_to_string(dir.join("main.ll")).expect("LLVM IR not emitted")
    };
    // A local of another module, named as the symbol of `grow`, which writes no header.
    let ll = squat("  return x\n", false);
    let at = ll.find("@__grow_h").expect("the symbol of grow") + 1;
    let symbol = ll[at..].split('(').next().unwrap().to_string();
    squat(&format!("  val {symbol} = (n: Int32): Int32 => n + 1\n  val held = [{symbol}]\n  return held[x](x) - 1\n"), true);
    fs::remove_dir_all(&dir).unwrap();
}

// A list of sum nodes is built a few at a time and grows often, so its push is no rare path.
#[test]
fn test_sum_node_push_is_not_outlined() {
    let source = r#"
import { print } from "std/io"
import { push, length } from "std/array"

type Num = { "kind": "num", "value": Int32 }
type Op = { "kind": "op", "op": Int32 }
type Token = Num | Op

val add = (tokens: Token[], n: Int32): Int32 =>
  push(tokens, { "kind": "num", "value": n })
  push(tokens, { "kind": "op", "op": n + 1 })
  return length(tokens)

val tokens: Token[] = []
print("${add(tokens, 1)} ${add(tokens, 2)} ${add(tokens, 3)}")
"#;
    assert_eq!(run(source), vec!["2 4 6"]);
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_sumpush_{}.lin", id));
    let bin = ws.join(format!("target/lin_test_sumpush_{}", id));
    std::fs::write(&src, source).unwrap();
    let out = lin_cmd()
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .env("LIN_BUILD_CACHE", "0")
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ir = std::fs::read_to_string(format!("{}.ll", bin.display())).unwrap();
    assert!(ir.contains("call void @lin_array_push_sumnode_owned("), "{ir}");
    assert!(!ir.contains("__lin_array_push_sumnode_owned.cold"), "{ir}");
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&bin);
    let _ = std::fs::remove_file(format!("{}.ll", bin.display()));
}

/// A loop which only pushes the elements of a list onto another copies them in one go. What it
/// leaves is what one push at a time leaves, also where a list is appended to itself.
#[test]
fn a_loop_which_only_appends_copies_in_one_go() {
    let src = r#"
import { print } from "std/io"
import { range, for, map, flatMap, flatten } from "std/iter"
import { push, length, slice } from "std/array"

type Stop = { "id": Int32, "name": String }

val ints = (n: Int32): Int32[] => range(0, n).map(i => i)
val words = (n: Int32): String[] => range(0, n).map(i => "w${i}")
val stops = (n: Int32): Stop[] => range(0, n).map(i => { "id": i, "name": "s${i}" })

val all = <T>(dst: T[], xs: T[]): Null =>
  xs.for(x => dst.push(x))

val part = <T>(dst: T[], xs: T[], from: Int32, to: Int32): Null =>
  range(from, to).for(i => dst.push(xs[i]))

val bytes: UInt8[] = []
val small: UInt8[] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 250]
all(bytes, small)
part(bytes, small, 1, 10)
print("${bytes}")

val reals: Float64[] = [0.5]
val flags: Boolean[] = []
all(reals, ints(10).map((i): Float64 => i))
all(flags, ints(11).map(i => i % 3 == 0))
print("${reals} ${flags}")

val ns = ints(3)
all(ns, ints(20))
part(ns, ints(20), 5, 15)
print("${ns}")

val ws = words(2)
val from = words(12)
all(ws, from)
part(ws, from, 2, 12)
print("${ws} ${from}")

val ss = stops(1)
val kept = stops(10)
all(ss, kept)
part(ss, kept, 1, 10)
print("${ss.length()} ${ss[1]["name"]} ${ss[19]["id"]}")
ss[1]["name"] = "changed"
print("${kept[0]["name"]}")

val twice = ints(12)
all(twice, twice)
twice.for(x => twice.push(x))
part(twice, twice, 40, 50)
print("${twice.length()} ${twice.slice(40, 58)}")

val texts = words(9)
texts.for(x => texts.push(x))
part(texts, texts, 0, 18)
print("${texts.length()} ${texts.slice(17, 19)}")

var total = 0
range(0, 2000).for(n =>
  val into: String[] = []
  val records: Stop[] = []
  all(into, words(n % 14))
  all(records, stops(n % 13))
  all(records, records)
  total = total + into.length() + records.length())
print("${total}")

val joined = flatten([words(10), words(0), words(2), words(11)])
val doubled = (s: Int32): Int32[] => ints(s)
val runs = [9, 0, 12].flatMap(doubled)
val each = [1, 2].flatMap(_ => words(9))
val stopsTwice = flatten([kept, kept])
print("${joined.length()} ${joined.slice(8, 14)} ${runs} ${each.length()} ${each[17]} ${stopsTwice.length()} ${stopsTwice[10]["name"]}")
"#;
    let out = run(src);
    assert_eq!(out[0], "[1, 2, 3, 4, 5, 6, 7, 8, 9, 250, 2, 3, 4, 5, 6, 7, 8, 9, 250]");
    let list = |v: Vec<String>| format!("[{}]", v.join(", "));
    let ns: Vec<String> = (0..3).chain(0..20).chain(5..15).map(|i| i.to_string()).collect();
    assert_eq!(out[2], list(ns));
    let w = |i: i32| format!("\"w{i}\"");
    let ws = list((0..2).chain(0..12).chain(2..12).map(w).collect());
    assert_eq!(out[3], format!("{ws} {}", list((0..12).map(w).collect())));
    assert_eq!(out[4], "20 s0 9");
    // the records are shared, not copied
    assert_eq!(out[5], "changed");
    let runs = list((0..9).chain(0..12).map(|i| i.to_string()).collect());
    let joined = list([8, 9, 0, 1, 0, 1].into_iter().map(w).collect());
    assert_eq!(out[9], format!("23 {joined} {runs} 18 w8 20 changed"));
    assert_eq!(out.len(), 10, "{out:?}");
    if let Some(sanitized) = run_asan_case(src, true, true) {
        assert_eq!(sanitized, out);
    }
    assert_eq!(run_rc_exact(src), out);
    let ir = build_ir(src);
    assert!(ir.contains("call i1 @lin_list_append_range("), "nothing is copied in one go");
}

/// Faults and refusals are those of the pushes: the runtime copies all of a run or none of it.
#[test]
fn an_append_loop_which_cannot_be_copied_pushes_one_at_a_time() {
    let src = r#"
import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length, slice } from "std/array"
import { async, await, frozen } from "std/async"

val ints = (n: Int32): Int32[] => range(0, n).map(i => i)

val failed = await(async(() =>
  val xs = ints(20)
  val dst: Int32[] = []
  range(5, 30).for(i => dst.push(xs[i]))
  return dst.length()))
print("${failed}")

val all = (dst: Int32[], xs: Int32[]): Null =>
  xs.for(x => dst.push(x))
val nothing = (dst: Int32[], xs: Int32[]): Null =>
  range(3, 3).for(i => dst.push(xs[i]))

val none: Int32[] = []
val still = frozen([1, 2])
all(still, none)
nothing(still, none)
print("${still}")

val refused = await(async(() =>
  val f = frozen([1, 2])
  all(f, ints(20))
  return f.length()))
print("${refused}")

val wide: Int64[] = []
val mixed: (Int32 | String)[] = ["a"]
ints(10).for(x => wide.push(x))
ints(10).for(x => mixed.push(x))
print("${wide} ${mixed}")
"#;
    let out = run(src);
    assert!(out[0].contains("out of bounds"), "{out:?}");
    assert_eq!(out[1], "[1, 2]");
    assert!(out[2].contains("cannot write to a frozen value"), "{out:?}");
    assert_eq!(out[3], r#"[0, 1, 2, 3, 4, 5, 6, 7, 8, 9] ["a", 0, 1, 2, 3, 4, 5, 6, 7, 8, 9]"#);
}

/// Records from a wider list, AnyVal, maps and JSON are shared or copied as one push at a time does.
#[test]
fn an_append_loop_over_converted_lists_shares_what_the_pushes_would() {
    let src = r##"
import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { fromJson } from "std/json"
import { parse } from "std/yaml"

type Stops = { "id": Int32 }[]
type Words = String[]

type Stop = { "id": Int32 }

val all = (dst: Stop[], xs: Stop[]): Null =>
  xs.for(x => dst.push(x))
val words = (dst: String[], xs: String[]): Null =>
  xs.for(x => dst.push(x))
val part = (dst: Stop[], xs: Stop[]): Null =>
  range(0, xs.length()).for(i => dst.push(xs[i]))

val made = (): Stop[] => range(0, 10).map(i => { "id": i })

val wide = range(0, 10).map(i => { "id": i, "name": "n${i}" })
val narrow: Stop[] = made()
all(narrow, wide)
narrow[10]["id"] = 100
print("${wide[0]} ${narrow[10]} ${narrow.length()}")

val any: AnyVal = wide
val cast: Stop[] = made()
match any
  is Stop[] =>
    all(cast, any)
    part(cast, any)
  else => print("not stops")
print("${wide} ${cast}")

val maps: AnyVal = range(0, 10).map(i => { ["id"]: i, ["other"]: i })
val fromMaps: Stop[] = made()
match maps
  is Stop[] => all(fromMaps, maps)
  else => print("not stops")
print("${maps} ${fromMaps}")

val parsed = Stops.fromJson(parse("[{\"id\":0,\"x\":1},{\"id\":1},{\"id\":2},{\"id\":3},{\"id\":4},{\"id\":5},{\"id\":6},{\"id\":7},{\"id\":8},{\"id\":9}]"))
match parsed
  is Error => print("bad")
  else =>
    val into = made()
    all(into, parsed)
    part(into, parsed)
    into[10]["id"] = 400
    into[21]["id"] = 401
    print("${parsed} ${into}")

val strings = Words.fromJson(parse("[\"a\",\"b\",\"c\",\"d\",\"e\",\"f\",\"g\",\"h\",\"i\",\"j\"]"))
match strings
  is Error => print("bad")
  else =>
    val out: String[] = []
    words(out, strings)
    print("${out}")

"##;
    let expected = [
        r##"{"id": 0, "name": "n0"} {"id": 100} 20"##,
        r##"[{"id": 0, "name": "n0"}, {"id": 1, "name": "n1"}, {"id": 2, "name": "n2"}, {"id": 3, "name": "n3"}, {"id": 4, "name": "n4"}, {"id": 5, "name": "n5"}, {"id": 6, "name": "n6"}, {"id": 7, "name": "n7"}, {"id": 8, "name": "n8"}, {"id": 9, "name": "n9"}] [{"id": 0}, {"id": 1}, {"id": 2}, {"id": 3}, {"id": 4}, {"id": 5}, {"id": 6}, {"id": 7}, {"id": 8}, {"id": 9}, {"id": 0}, {"id": 1}, {"id": 2}, {"id": 3}, {"id": 4}, {"id": 5}, {"id": 6}, {"id": 7}, {"id": 8}, {"id": 9}, {"id": 0}, {"id": 1}, {"id": 2}, {"id": 3}, {"id": 4}, {"id": 5}, {"id": 6}, {"id": 7}, {"id": 8}, {"id": 9}]"##,
        r##"[{"id": 0, "other": 0}, {"id": 1, "other": 1}, {"id": 2, "other": 2}, {"id": 3, "other": 3}, {"id": 4, "other": 4}, {"id": 5, "other": 5}, {"id": 6, "other": 6}, {"id": 7, "other": 7}, {"id": 8, "other": 8}, {"id": 9, "other": 9}] [{"id": 0}, {"id": 1}, {"id": 2}, {"id": 3}, {"id": 4}, {"id": 5}, {"id": 6}, {"id": 7}, {"id": 8}, {"id": 9}, {"id": 0}, {"id": 1}, {"id": 2}, {"id": 3}, {"id": 4}, {"id": 5}, {"id": 6}, {"id": 7}, {"id": 8}, {"id": 9}]"##,
        r##"[{"id": 400}, {"id": 401}, {"id": 2}, {"id": 3}, {"id": 4}, {"id": 5}, {"id": 6}, {"id": 7}, {"id": 8}, {"id": 9}] [{"id": 0}, {"id": 1}, {"id": 2}, {"id": 3}, {"id": 4}, {"id": 5}, {"id": 6}, {"id": 7}, {"id": 8}, {"id": 9}, {"id": 400}, {"id": 401}, {"id": 2}, {"id": 3}, {"id": 4}, {"id": 5}, {"id": 6}, {"id": 7}, {"id": 8}, {"id": 9}, {"id": 400}, {"id": 401}, {"id": 2}, {"id": 3}, {"id": 4}, {"id": 5}, {"id": 6}, {"id": 7}, {"id": 8}, {"id": 9}]"##,
        r##"["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]"##,
    ];
    assert_eq!(run(src), expected);
    if let Some(sanitized) = run_asan_case(src, true, true) {
        assert_eq!(sanitized, expected);
    }
}

/// Empty slots, views of the target, a frozen target with a short source, and a loop of no turns
/// over a module `val` which has no value yet.
#[test]
fn an_append_loop_keeps_faults_and_reads_of_the_loop() {
    let src = r##"
import { print } from "std/io"
import { range, for } from "std/iter"
import { push, length, slice, arrayAllocate } from "std/array"
import { frozen, async, await } from "std/async"

val words = (dst: String[], xs: String[]): Null =>
  xs.for(x => dst.push(x))

val holed = await(async(() =>
  val holes: String[] = arrayAllocate(12)
  holes[0] = "a"
  val out: String[] = []
  words(out, holes)
  return out.length()))
print("${holed}")

val d = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"]
words(d, d.slice(1, 11))
words(d, slice(d, 0, 10))
print("${d}")

val ints = (into: Int32[], xs: Int32[]): Null =>
  xs.for(x => into.push(x))
val refused = await(async(() =>
  val f = frozen([1, 2])
  ints(f, [3, 4, 5])
  return f.length()))
print("${refused}")

print("${early(0)}")

val later = { "xs": [1, 2] }
val early = (n: Int32): Int32 =>
  val seen: Int32[] = []
  val none: Int32[] = []
  range(0, n).for(i => seen.push(later["xs"][i]))
  none.for(x => later["xs"].push(x))
  return seen.length()
"##;
    let expected = [
        r##"["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]"##,
        r##"{"type": "error", "message": "Runtime error: cannot write to a frozen value: `frozen(...)` makes a value read-only. Write to a copy of your own instead (`deepClone(value)` from std/object; `[...list]` and `{ ...value }` copy only the list or record itself)"}"##,
        r##"0"##,
    ];
    let check = |out: Vec<String>| {
        assert!(out[0].contains("expected String at $[0]"), "{out:?}");
        assert_eq!(out[1..], expected);
    };
    check(run(src));
    if let Some(sanitized) = run_asan_case(src, true, true) {
        check(sanitized);
    }
}

/// The length and elements read around an append are those of the grown list.
#[test]
fn a_list_grown_by_an_append_loop_is_read_at_its_new_length() {
    let src = r##"
import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length, slice } from "std/array"

val grows = (dst: Int32[], xs: Int32[]): Int32 =>
  var sum = 0
  range(0, 40).for(k =>
    val before = dst.length()
    val first = dst[k]
    xs.for(x => dst.push(x))
    range(1, xs.length()).for(i => dst.push(xs[i]))
    sum = sum + first + dst[k] + dst[before] + dst[dst.length() - 1] + (dst.length() - before))
  return sum

val ints = (n: Int32): Int32[] => range(0, n).map(i => i * 3)
val a = ints(5)
val b = ints(11)
print("${grows(a, b)} ${a.length()} ${a[400]}")

val doubles = (dst: Int32[]): Int32 =>
  var sum = 0
  range(0, 8).for(k =>
    val first = dst[k]
    dst.for(x => dst.push(x))
    sum = sum + first + dst[k] + dst[dst.length() - 1] + dst.length())
  return sum

val c = ints(10)
print("${doubles(c)} ${c.length()}")
"##;
    let expected = [
        r##"3126 845 21"##,
        r##"5484 2560"##,
    ];
    assert_eq!(run(src), expected);
    if let Some(sanitized) = run_asan_case(src, true, true) {
        assert_eq!(sanitized, expected);
    }
}

/// A user's own `push`, in a module spelt like the library's, is called for each element, and the
/// library's cannot be replaced by a mock.
#[test]
fn an_append_loop_of_another_push_calls_it() {
    let own = "export val push = (dst: Int32[], x: Int32): Null =>\n  dst[0] = dst[0] + x\n";
    for module in ["std/array", "std_array"] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join(format!("{module}.lin"));
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(&path, own).expect("write");
        let main = format!(
            "import {{ print }} from \"std/io\"\nimport {{ range, map, for }} from \"std/iter\"\nimport {{ push }} from \"./{module}\"\n\nval xs = range(0, 20).map(i => i)\nval a = [0]\nxs.for(x => a.push(x))\nprint(\"${{a}}\")\n"
        );
        let main_path = tmp.path().join("main.lin");
        std::fs::write(&main_path, main).expect("write");
        let bin = tmp.path().join("main");
        let built = lin_cmd().args(["build", main_path.to_str().unwrap(), "-o", bin.to_str().unwrap()]).output().expect("lin");
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        let run = std::process::Command::new(&bin).output().expect("run");
        assert_eq!(String::from_utf8_lossy(&run.stdout), "[190]\n", "{module}");
    }
    let (ok, out) = check_test_lin(
        "import { push } from \"std/array\"\nreplace push = (dst: Int32[], x: Int32): Null => null\n",
    );
    assert!(!ok && out.contains("cannot be mocked"), "got:\n{out}");
}

/// The `concat` of two lists of one record type is the new list of the same records that converting a
/// tagged list gave, and a list whose records are wider or converted, or with empty slots, is still
/// converted one record at a time.
#[test]
fn a_concat_of_record_lists_shares_the_records() {
    let output = run_rc_exact(
        r#"import { print } from "std/io"
import { range, for, map, concat, reduce } from "std/iter"
import { push, length, arrayAllocate } from "std/array"
import { frozen, async, await } from "std/async"
import { fromJson } from "std/json"
import { parse } from "std/yaml"

type P = { "id": Int32 }
type Ps = { "id": Int32 }[]

var made = 0
val list = (from: Int32, n: Int32): P[] =>
  made = made + 1
  return range(from, from + n).map(i => { "id": i })

val join = (a: P[], b: P[]): P[] => concat(a, b)

val a = list(0, 3)
val b = list(10, 2)
val c = join(a, b)
c[0]["id"] = 100
c[3]["id"] = 110
c.push({ "id": 7 })
print("${a} ${b} ${c}")
val twice = join(c, c)
twice[0]["id"] = 101
print("${twice.length()} ${twice[6]} ${c[0]}")

val one: P[] = concat(list(20, 1), list(30, 1))
print("${one} ${made}")

val none: P[] = []
print("${join(none, a)} ${join(a, none)} ${join(none, none)}")
val grown = join(none, none)
grown.push({ "id": 1 })
print("${grown}")

val parts: P[][] = [a, b, none, a]
val folded = parts.reduce(none, (acc: P[], p: P[]): P[] => acc.concat(p))
folded[0]["id"] = 200
print("${folded} ${a}")

val wide = range(0, 2).map(i => { "id": i, "name": "n${i}" })
val mixed = join(wide, b)
mixed[0]["id"] = 300
mixed.push({ "id": 9 })
print("${wide} ${mixed}")

val any: AnyVal = wide
match any
  is P[] => print("${join(any, a)} ${join(a, any)}")
  else => print("no")

val parsed = Ps.fromJson(parse("[{\"id\":1,\"x\":2},{\"id\":3}]"))
match parsed
  is Error => print("bad")
  else =>
    val j = join(parsed, a)
    j[0]["id"] = 400
    print("${parsed} ${j}")

val onThread = (): String =>
  val ice = frozen(list(40, 2))
  val thawed = join(ice, ice)
  thawed.push({ "id": 5 })
  val writes = await(async(() =>
    val mine = join(ice, ice)
    mine[0]["id"] = 1
    return "${mine}"))
  return "${thawed} ${writes}"
print(onThread())

val holed = await(async(() =>
  val holes: P[] = arrayAllocate(3)
  holes[0] = { "id": 1 }
  val some: P[] = [{ "id": 2 }]
  val h = join(holes, some)
  return "${h}"))
print("${holed}")

var total = 0
range(0, 500).for(n =>
  val d = join(list(0, n % 7), list(0, n % 5))
  total = total + d.length())
print("${total}")
"#,
    );
    assert_eq!(output[..output.len() - 2], [r#"[{"id": 100}, {"id": 1}, {"id": 2}] [{"id": 110}, {"id": 11}] [{"id": 100}, {"id": 1}, {"id": 2}, {"id": 110}, {"id": 11}, {"id": 7}]"#, r#"12 {"id": 101} {"id": 101}"#, r#"[{"id": 20}, {"id": 30}] 4"#, r#"[{"id": 101}, {"id": 1}, {"id": 2}] [{"id": 101}, {"id": 1}, {"id": 2}] []"#, r#"[{"id": 1}]"#, r#"[{"id": 200}, {"id": 1}, {"id": 2}, {"id": 110}, {"id": 11}, {"id": 200}, {"id": 1}, {"id": 2}] [{"id": 200}, {"id": 1}, {"id": 2}]"#, r#"[{"id": 0, "name": "n0"}, {"id": 1, "name": "n1"}] [{"id": 300}, {"id": 1}, {"id": 110}, {"id": 11}, {"id": 9}]"#, r#"[{"id": 0}, {"id": 1}, {"id": 200}, {"id": 1}, {"id": 2}] [{"id": 200}, {"id": 1}, {"id": 2}, {"id": 0}, {"id": 1}]"#, r#"[{"id": 400}, {"id": 3}] [{"id": 400}, {"id": 3}, {"id": 200}, {"id": 1}, {"id": 2}]"#, r#"[{"id": 40}, {"id": 41}, {"id": 40}, {"id": 41}, {"id": 5}] {"type": "error", "message": "Runtime error: cannot write to a frozen value: `frozen(...)` makes a value read-only. Write to a copy of your own instead (`deepClone(value)` from std/object; `[...list]` and `{ ...value }` copy only the list or record itself)"}"#]);
    assert!(output[output.len() - 2].contains("an AnyVal value used as P[] is wrong"), "{output:?}");
    assert_eq!(output[output.len() - 1], "2494");
}

/// Where both lists hold records of the type asked for, the pointers are copied in one call; a
/// `concat` of other lists, or one kept as a union, is left alone.
#[test]
fn only_a_concat_of_one_record_type_copies_the_pointers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let calls = |ty: &str, other: &str, item: &str, others: &str| {
        let src = dir.path().join("main.lin");
        let text = format!(
            "import {{ print }} from \"std/io\"\nimport {{ concat, range, map }} from \"std/iter\"\n\nval join = (a: {ty}[], b: {other}[]): ({ty} | {other})[] => concat(a, b)\n\nval xs = range(0, 3).map(i => {item})\nval ys = range(0, 3).map(i => {others})\nprint(\"${{join(xs, ys)}}\")\n"
        );
        fs::write(&src, text).expect("write");
        let bin = dir.path().join("main");
        let built = lin_cmd()
            .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .env("LIN_EMIT_IR", "1")
            .env("LIN_NO_OPT", "1")
            .output()
            .expect("lin");
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        let ir = fs::read_to_string(dir.path().join("main.ll")).expect("ir");
        ir.contains("call i1 @lin_record_list_concat")
    };
    let stop = "{ \"id\": Int32 }";
    let named = "{ \"id\": Int32, \"n\": Int32 }";
    let at = "{ \"id\": i }";
    assert!(calls(stop, stop, at, at));
    assert!(!calls("Int32", "Int32", "i", "i"));
    assert!(!calls("String", "String", "\"${i}\"", "\"${i}\""));
    assert!(!calls(stop, named, at, "{ \"id\": i, \"n\": i }"));
}

/// A generic function's `concat` copies the pointers too, once it is specialised to a record type.
#[test]
fn a_generic_concat_of_record_lists_shares_the_records() {
    let output = run_rc_exact(
        r#"import { print } from "std/io"
import { concat, range, map } from "std/iter"

type P = { "a": Int32 }

val join = <T>(a: T[], b: T[]): T[] => concat(a, b)

val xs: P[] = range(0, 2).map(i => { "a": i })
val both = join(xs, xs)
both[0]["a"] = 7
val wide = range(5, 6).map(i => { "a": i, "b": i })
print("${both} ${xs} ${join(xs, wide)} ${join([1], [2])}")
"#,
    );
    assert_eq!(output, [r#"[{"a": 7}, {"a": 1}, {"a": 7}, {"a": 1}] [{"a": 7}, {"a": 1}] [{"a": 7}, {"a": 1}, {"a": 5}] [1, 2]"#]);
}

/// A `flatMap` callback whose block ends in a literal writes its elements straight into what
/// consumes them: the statements still run once for each element, before any of its elements is
/// passed on, and a callback with an early `return` is called as before.
#[test]
fn a_flat_map_block_ending_in_a_literal_behaves_as_the_list_did() {
    let output = run_rc_exact(
        r#"import { print } from "std/io"
import { range, for, map, filter, flatMap } from "std/iter"
import { push, length } from "std/array"

val ix = range(0, 5).map(i => i)

val a = ix.flatMap(i =>
  val j = i * 10
  val s = "s${j}"
  return [s, "${s}!"])
print("${a}")

var seen = 0
val b = ix.flatMap((i, at) =>
  var k = at
  k = k + i
  seen = seen + 1
  print("in ${i}")
  return if i % 2 == 0 then [k, seen] else [])
print("${b} ${seen}")

val c = ix.flatMap(i =>
  if i == 1 then
    return [100]
  print("after ${i}")
  return [i, i])
print("${c}")

ix.flatMap(i =>
  val t = i + 1
  print("make ${t}")
  return [t, t * 2]).for(x => print("got ${x}"))

val recs = ix.flatMap(i =>
  val r = { "n": i, "name": "r${i}" }
  val other = { "n": i + 100, "name": "o" }
  return [r, other])
print("${recs.length()} ${recs[3]}")

val captured = ix.flatMap(i =>
  val base = i * 2
  val f = (x: Int32): Int32 => x + base
  return [f(1), f(2)])
print("${captured}")

val nested = ix.flatMap(i => range(0, 2).flatMap(k =>
  val v = i * 2 + k
  return [v])).map(x => x + 1).filter(x => x > 2)
print("${nested}")
"#,
    );
    let expected = [r#"["s0", "s0!", "s10", "s10!", "s20", "s20!", "s30", "s30!", "s40", "s40!"]"#, r#"in 0"#, r#"in 1"#, r#"in 2"#, r#"in 3"#, r#"in 4"#, r#"[0, 1, 4, 3, 8, 5] 5"#, r#"after 0"#, r#"after 2"#, r#"after 3"#, r#"after 4"#, r#"[0, 0, 100, 2, 2, 3, 3, 4, 4]"#, r#"make 1"#, r#"make 2"#, r#"make 3"#, r#"make 4"#, r#"make 5"#, r#"got 1"#, r#"got 2"#, r#"got 2"#, r#"got 4"#, r#"got 3"#, r#"got 6"#, r#"got 4"#, r#"got 8"#, r#"got 5"#, r#"got 10"#, r#"10 {"n": 101, "name": "o"}"#, r#"[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]"#, r#"[3, 4, 5, 6, 7, 8, 9, 10]"#];
    assert_eq!(output, expected);
}

#[test]
fn a_flat_map_block_is_spliced_only_where_it_ends_in_a_literal() {
    let spliced = |body: &str| {
        let text = format!(
            "import {{ print }} from \"std/io\"\nimport {{ range, map, flatMap }} from \"std/iter\"\nimport {{ length }} from \"std/array\"\n\nval ix = range(0, 5).map(i => i)\nval out = ix.flatMap(i =>\n{body})\nprint(\"${{length(out)}}\")\n"
        );
        lowered_ir_contains(&text, "fm_spliced_cont")
    };
    assert!(spliced("  val j = i * 2\n  return [j, j]"));
    assert!(!spliced("  if i == 1 then\n    return [1]\n  return [i, i]"));
    assert!(!spliced("  val j = [i, i]\n  return j"));
}

fn lowered_ir(source: &str) -> String {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("main.lin");
    fs::write(&src, source).expect("write");
    let built = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", dir.path().join("main").to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .output()
        .expect("lin");
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    fs::read_to_string(dir.path().join("main.ll")).expect("ir")
}

fn lowered_ir_contains(source: &str, label: &str) -> bool {
    lowered_ir(source).contains(label)
}

/// The body of the first function of the IR whose `define` line contains `name`.
fn lowered_function(source: &str, name: &str) -> String {
    let ir = lowered_ir(source);
    let start = ir.lines().position(|l| l.starts_with("define") && l.contains(name)).expect("function");
    ir.lines().skip(start).take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
}

#[test]
fn a_spliced_flat_map_block_leaks_nothing() {
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"import {{ print }} from "std/io"
import {{ range, for, flatMap }} from "std/iter"
import {{ length }} from "std/array"

var total = 0
range(0, {n}).for(i =>
  val out = range(0, 4).flatMap(k =>
    val name = "item ${{k}} of ${{i}}"
    val held = {{ "name": name, "at": [k] }}
    var seen = 0
    seen = seen + 1
    return [held["name"], "${{name}} ${{seen}}"])
  total = total + length(out))
print("${{total > 0}}")
"#
            )
        },
        "spliced-flat-map-block",
    );
}

/// `xs.map(f).flatten()`, where `f` returns a new list, is `xs.flatMap(f)`: the calls, their
/// output and the result are what they were, and a callback which returns a list it holds, or a
/// mapped list with another use, goes the old way.
#[test]
fn a_flattened_map_behaves_as_the_two_steps_did() {
    let output = run_rc_exact(
        r#"import { print } from "std/io"
import { range, for, map, filter, flatMap, flatten } from "std/iter"
import { push, length } from "std/array"

val ix = range(0, 4).map(i => i)
val inner = ix.map(i => [i, i + 1])

print("${ix.map(i => [i, i * 2]).flatten()}")
print("${range(0, 3).map((i, at) => [i, at + 10]).flatten()}")

var seen = 0
val a = ix.map(i =>
  seen = seen + 1
  print("f ${i} ${seen}")
  return [seen, i]).flatten().map(x =>
  print("after ${x}")
  return x)
print("${a} ${seen}")

val b = ix.map(i => inner[i].map(x => x * 10)).flatten()
val c = ix.map(i => inner[i].filter(x => x > i)).flatten()
val d = ix.map(i => range(0, i).map(k => k + i)).flatten()
val e = ix.map(i => if i > 1 then [i] else []).flatten()
val f = ix.map(i =>
  val name = "n${i}"
  return [name, "${name}!"]).flatten()
print("${b} ${c} ${d} ${e} ${f}")

// the callback changes a list it returned before
val shared = [0]
val g = ix.map(i =>
  shared[0] = i
  return shared).flatten()
print("${g}")

// the mapped list is used again
val parts = ix.map(i => [i])
parts[0][0] = 9
print("${parts.flatten()} ${parts}")

val words: String[][] = ix.map(i => ["w${i}"])
print("${words.flatten()}")

val recs = ix.map(i => [{ "n": i }, { "n": i + 1 }]).flatten()
recs[0]["n"] = 50
print("${recs}")

val mixed = ix.map(i => [i, null]).flatten()
val wider: Int64[] = ix.map(i => [i]).flatten()
print("${mixed} ${wider}")
"#,
    );
    let expected = [r#"[0, 0, 1, 2, 2, 4, 3, 6]"#, r#"[0, 10, 1, 11, 2, 12]"#, r#"f 0 1"#, r#"f 1 2"#, r#"f 2 3"#, r#"f 3 4"#, r#"after 1"#, r#"after 0"#, r#"after 2"#, r#"after 1"#, r#"after 3"#, r#"after 2"#, r#"after 4"#, r#"after 3"#, r#"[1, 0, 2, 1, 3, 2, 4, 3] 4"#, r#"[0, 10, 10, 20, 20, 30, 30, 40] [1, 2, 3, 4] [1, 2, 3, 3, 4, 5] [2, 3] ["n0", "n0!", "n1", "n1!", "n2", "n2!", "n3", "n3!"]"#, r#"[3, 3, 3, 3]"#, r#"[9, 1, 2, 3] [[9], [1], [2], [3]]"#, r#"["w0", "w1", "w2", "w3"]"#, r#"[{"n": 50}, {"n": 1}, {"n": 1}, {"n": 2}, {"n": 2}, {"n": 3}, {"n": 3}, {"n": 4}]"#, r#"[0, null, 1, null, 2, null, 3, null] [0, 1, 2, 3]"#];
    assert_eq!(output, expected);
}

#[test]
fn a_flattened_map_is_one_step_only_where_the_callback_makes_the_list() {
    let fused = |body: &str| {
        let text = format!(
            "import {{ print }} from \"std/io\"\nimport {{ range, map, flatten }} from \"std/iter\"\nimport {{ length }} from \"std/array\"\n\nval ix = range(0, 4).map(i => i)\nval held = [1]\nval out = ix.map(i => {body}).flatten()\nprint(\"${{length(out)}}\")\n"
        );
        !lowered_function(&text, "@main(").contains("@\"flatten")
    };
    assert!(fused("[i, i]"));
    assert!(fused("range(0, i).map(k => k)"));
    assert!(!fused("held"));
}

#[test]
fn a_flattened_map_leaks_nothing() {
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"import {{ print }} from "std/io"
import {{ range, for, map, filter, flatten }} from "std/iter"
import {{ length }} from "std/array"

val ks = range(0, 4).map(k => k)
var total = 0
range(0, {n}).for(i =>
  val a = ks.map(k => ["${{i}}", "${{k}}"]).flatten()
  val b = ks.map(k => a.filter(s => s != "${{k}}").map(s => "${{s}}!")).flatten()
  total = total + length(b))
print("${{total > 0}}")
"#
            )
        },
        "flattened-map",
    );
}

#[test]
fn a_flattened_map_calls_a_mock_of_flatten() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("mock.test.lin");
    let text = r#"import { flatten, map } from "std/iter"
import { print } from "std/io"

replace flatten = (arr: Int32[][]): Int32[] => [99]

print("${[1, 2].map(x => [x]).flatten()}")
"#;
    fs::write(&path, text).expect("write");
    let run = lin_cmd().args(["test", path.to_str().unwrap()]).output().expect("lin");
    let out = format!("{}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
    assert!(out.contains("[99]"), "got:\n{out}");
}

/// A `flatMap` callback whose list is only appended (a `map` or `filter` chain, or a literal with
/// spreads) writes to the result: the calls, their order, their output and faults are as before.
#[test]
fn a_flat_map_written_in_place_behaves_as_the_list_did() {
    let output = run_rc_exact(
        r#"import { print } from "std/io"
import { range, for, map, filter, flatMap, flatten } from "std/iter"
import { push, length, arrayAllocate } from "std/array"
import { async, await } from "std/async"

val ix = range(0, 4).map(i => i)
val inner = ix.map(i => [i, i + 1])

print("${ix.flatMap(i => inner[i].map(x => x * 10 + i))}")
print("${ix.flatMap((i, at) => inner[i].map((x, k) => x * 100 + at * 10 + k))}")
print("${ix.flatMap(i => inner[i].filter(x => x > i))}")
print("${ix.flatMap(i => range(0, i).map(k => k + i))}")
print("${ix.flatMap(i => inner[i].map(x => x + 1).filter(x => x % 2 == 0))}")
print("${ix.flatMap(i => [...inner[i], i])}")
print("${ix.flatMap(i => [i, ...inner[i], i + 100, ...inner[0]])}")
print("${ix.flatMap(i => if i > 1 then inner[i].map(x => x) else [...inner[i], 7])}")
print("${ix.map(i => inner[i].map(x => x + i)).flatten()}")

var seen = 0
val a = ix.flatMap(i =>
  seen = seen + 1
  print("f ${i} ${seen}")
  return inner[i].map(x =>
    print("g ${x} ${seen}")
    return x + seen))
print("${a}")

val bump = (xs: Int32[], n: Int32): Int32 =>
  xs[0] = xs[0] + n
  return xs[0]
val held = [1, 2]
print("${ix.flatMap(i => [...held, bump(held, 10)])} ${held}")

val grown = ix.map(i => [i])
val grow = (i: Int32, x: Int32): Int32 =>
  if grown[i].length() < 3 then
    grown[i].push(x + 1)
  return x
print("${ix.flatMap(i => grown[i].map(x => grow(i, x)))} ${grown}")

val words = ["a", "b"]
print("${ix.flatMap(i => [...words, "w"])}")
val flags = ix.flatMap(i => [...[true, false], i > 1])
print("${flags}")

var xs = [1, 2, 3]
xs = xs.flatMap(x => [...xs, x])
print("${xs}")

val faulted = await(async(() =>
  val small = [[1, 2], [3]]
  return "${range(0, 3).flatMap(i => small[i].map(x => x * 2))}"))
print("${faulted}")
val faultedSpread = await(async(() =>
  val small = [["one"], ["two"]]
  return "${range(0, 3).flatMap(i => ["x", ...small[i]])}"))
print("${faultedSpread}")
"#,
    );
    let expected = [r#"[0, 10, 11, 21, 22, 32, 33, 43]"#, r#"[0, 101, 110, 211, 220, 321, 330, 431]"#, r#"[1, 2, 3, 4]"#, r#"[1, 2, 3, 3, 4, 5]"#, r#"[2, 2, 4, 4]"#, r#"[0, 1, 0, 1, 2, 1, 2, 3, 2, 3, 4, 3]"#, r#"[0, 0, 1, 100, 0, 1, 1, 1, 2, 101, 0, 1, 2, 2, 3, 102, 0, 1, 3, 3, 4, 103, 0, 1]"#, r#"[0, 1, 7, 1, 2, 7, 2, 3, 3, 4]"#, r#"[0, 1, 2, 3, 4, 5, 6, 7]"#, r#"f 0 1"#, r#"g 0 1"#, r#"g 1 1"#, r#"f 1 2"#, r#"g 1 2"#, r#"g 2 2"#, r#"f 2 3"#, r#"g 2 3"#, r#"g 3 3"#, r#"f 3 4"#, r#"g 3 4"#, r#"g 4 4"#, r#"[1, 2, 3, 4, 5, 6, 7, 8]"#, r#"[11, 2, 11, 21, 2, 21, 31, 2, 31, 41, 2, 41] [41, 2]"#, r#"[0, 1, 2, 3] [[0, 1], [1, 2], [2, 3], [3, 4]]"#, r#"["a", "b", "w", "a", "b", "w", "a", "b", "w", "a", "b", "w"]"#, r#"[true, false, false, true, false, false, true, false, true, true, false, true]"#, r#"[1, 2, 3, 1, 1, 2, 3, 2, 1, 2, 3, 3]"#, r#"{"type": "error", "message": "Runtime error: array index 2 out of bounds (len 2)"}"#, r#"{"type": "error", "message": "Runtime error: array index 2 out of bounds (len 2)"}"#];
    assert_eq!(output, expected);
}

#[test]
fn a_flat_map_builds_no_list_for_a_body_it_only_appends() {
    let program = |body: &str, n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, map, filter, flatMap }} from "std/iter"
import {{ length }} from "std/array"

val held = [1, 2]
val run = (): Int32 =>
  return range(0, {n}).flatMap(i =>
{body}).length()
print("${{run()}}")
"#
        )
    };
    // The lists made for 300 more elements of the source.
    let per_element = |body: &str, tag: &str| {
        let total = |n| leak_counts_with_leak_runtime_env(&program(body, n), tag, &[]).map(|(_, total)| total);
        Some(total(400)?.saturating_sub(total(100)?) / 300)
    };
    for (body, tag) in [
        ("    return held.map(x => x + i)", "written-map"),
        ("    return held.filter(x => x > i)", "written-filter"),
        ("    return range(0, 3).map(x => x + i)", "written-range"),
        ("    return [...held, i]", "written-spread"),
    ] {
        if let Some(made) = per_element(body, tag) {
            assert_eq!(made, 0, "{tag}");
        }
    }
    if let Some(made) = per_element("    val list = held.map(x => x + i)\n    print(\"${length(list)}\")\n    return list", "written-kept") {
        assert!(made >= 1, "a list read again is built");
    }
}

#[test]
fn a_flat_map_written_in_place_leaks_nothing() {
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"import {{ print }} from "std/io"
import {{ range, for, map, filter, flatMap }} from "std/iter"
import {{ length }} from "std/array"

var total = 0
range(0, {n}).for(i =>
  val names = ["a${{i}}", "b${{i}}"]
  val a = range(0, 3).flatMap(k => [...names, "${{k}}"])
  val b = range(0, 3).flatMap(k => names.filter(s => s != "a${{k}}"))
  val c = range(0, 3).flatMap(k => if k > 0 then names.filter(s => s != "") else [...names])
  total = total + length(a) + length(b) + length(c))
print("${{total > 0}}")
"#
            )
        },
        "written-flat-map",
    );
}

/// A fault in the third call, inside a task, releases what was written to the result so far: the
/// strings of a `filter` or spread, and the result of the numbers of a `map`.
#[test]
fn a_flat_map_written_in_place_which_faults_leaks_nothing() {
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"import {{ print }} from "std/io"
import {{ range, for, map, filter, flatMap, flatten }} from "std/iter"
import {{ length }} from "std/array"
import {{ async, await }} from "std/async"

var failed = 0
range(0, {n}).for(i =>
  val outcomes = [
    await(async(() =>
      val small = [[1, 2], [3]]
      return "${{range(0, 3).flatMap(k => small[k].map(x => x * 2))}}")),
    await(async(() =>
      val names = [["a${{i}}", "b${{i}}"], ["c${{i}}"]]
      return "${{range(0, 3).flatMap(k => names[k].filter(s => s != ""))}}")),
    await(async(() =>
      val names = [["a${{i}}", "b${{i}}"], ["c${{i}}"]]
      return "${{range(0, 3).flatMap(k => ["x${{k}}", ...names[k]])}}")),
    await(async(() =>
      val names = [["a${{i}}", "b${{i}}"], ["c${{i}}"]]
      return "${{range(0, 3).map(k => ["x${{k}}", "${{names[k]}}"]).flatten()}}"))]
  outcomes.for(outcome =>
    failed = failed + if outcome is Error then 1 else 0))
print("${{failed == {n} * 4}}")
"#
            )
        },
        "written-flat-map-fault",
    );
}

/// The lists read may be stored otherwise than their type says.
#[test]
fn a_flat_map_written_in_place_reads_lists_as_they_are_stored() {
    let output = run_rc_exact(
        r#"import { print } from "std/io"
import { range, flatMap, map, filter } from "std/iter"
import { push } from "std/array"

val make = (): Int32[] =>
  val xs: Int32[] = []
  xs.push(1)
  xs.push(2)
  return xs

val loose = make()
val any: AnyVal = loose
match any
  is Int32[] =>
    print("${range(0, 3).flatMap(i => [...any, i])}")
    print("${range(0, 3).flatMap(i => any.map(x => x + i))}")
    print("${range(0, 3).flatMap(i => any.filter(x => x > i))}")
  else => print("no")
print("${range(0, 3).flatMap(i => [...loose, i])}")
"#,
    );
    assert_eq!(output, [r#"[1, 2, 0, 1, 2, 1, 1, 2, 2]"#, r#"[1, 2, 2, 3, 3, 4]"#, r#"[1, 2, 2]"#, r#"[1, 2, 0, 1, 2, 1, 1, 2, 2]"#]);
}

/// The steps of a chain inside a `flatMap` callback still run one at a time where they have effects:
/// all of the `map`, then all of the `filter`.
#[test]
fn a_filter_after_a_map_inside_a_flat_map_runs_after_the_whole_map() {
    let output = run_rc_exact(
        r#"import { print } from "std/io"
import { map, filter, flatMap } from "std/iter"

val xs = [1, 2]
val a = xs.flatMap(i => [i, i + 1].map(x =>
  print("map ${x}")
  return x * 2).filter(y =>
  print("keep ${y}")
  return y > 2))
print("${a}")

var n = 0
val b = xs.flatMap(i => [i, i, i].map(x =>
  n = n + 1
  return x + n).filter(y =>
  n = n + 10
  return y < n))
print("${b} ${n}")
"#,
    );
    assert_eq!(output, ["map 1", "map 2", "keep 2", "keep 4", "map 2", "map 3", "keep 4", "keep 6", "[4, 4, 6]", "[2, 3, 4, 36, 37, 38] 66"]);
}

/// A list read out of another keeps its own reference where the holder is released inside the arms of
/// an `if` or `match`, which the elision of a Retain/Release pair steps over.
#[test]
fn a_list_read_out_of_a_list_outlives_a_holder_released_in_a_branch() {
    let output = run_rc_exact(
        r#"import { print } from "std/io"
import { range, map } from "std/iter"

type Box = { "rows": String[] }

val make = (n: Int32): String[][] => range(0, 3).map(i => range(0, 2).map(k => "s${n}${i}${k}"))

val element = (n: Int32): String =>
  var seen = ""
  var turns = 0
  val all = make(n)
  val row = all[1]
  if n > 2 then
    seen = "a ${all}"
    turns = turns + 1
  else
    seen = "b ${all}"
    turns = turns + 2
  return "${row} ${turns}"

val field = (n: Int32): String =>
  var seen = ""
  var turns = 0
  val box: Box = { "rows": make(n)[1] }
  val rows = box["rows"]
  if n > 2 then
    seen = "a ${box}"
    turns = turns + 1
  else
    seen = "b ${box}"
    turns = turns + 2
  return "${rows} ${turns}"

val matched = (n: Int32): String =>
  var seen = ""
  var turns = 0
  val all = make(n)
  val row = all[2]
  match n
    is 3 =>
      seen = "a ${all}"
      turns = turns + 1
    else =>
      seen = "b ${all}"
      turns = turns + 2
  return "${row} ${turns}"

var shared = ""

val slot = (n: Int32): String =>
  var turns = 0
  val all = make(n)
  val row = all[0]
  if n > 2 then
    shared = "a ${all}"
    turns = turns + 1
  else
    shared = "b ${all}"
    turns = turns + 2
  return "${row} ${turns}"

print(element(3))
print(element(1))
print(field(3))
print(field(1))
print(matched(3))
print(matched(1))
print(slot(3))
print(slot(1))
"#,
    );
    assert_eq!(
        output,
        [
            r#"["s310", "s311"] 1"#,
            r#"["s110", "s111"] 2"#,
            r#"["s310", "s311"] 1"#,
            r#"["s110", "s111"] 2"#,
            r#"["s320", "s321"] 1"#,
            r#"["s120", "s121"] 2"#,
            r#"["s300", "s301"] 1"#,
            r#"["s100", "s101"] 2"#,
        ]
    );
}

/// Storing a string frees no list, so a list read out of another may be borrowed across it.
#[test]
fn a_string_stored_in_a_loop_over_a_borrowed_list_is_accepted_by_the_verifier() {
    let output = run_rc_exact(
        r#"import { print } from "std/io"
import { async, await } from "std/async"
import { range, map, filter, flatMap } from "std/iter"

val chains = (n: Int32): String =>
  var v = 0
  var s = "q"
  val lists = range(0, n).map(i => range(0, i + 1).map(k => k))
  val kept = range(0, n).flatMap(i => lists[i].filter(x =>
    v = v + 1
    s = "${s}${v % 10}"
    return v % 2 == 0))
  return "${kept} ${v} ${s}"

print(chains(5))
print("${await(async(() => 1))}")
"#,
    );
    assert_eq!(output, ["[0, 0, 2, 1, 3, 1, 3] 15 q123456789012345", "1"]);
}

/// The store which lets go of a borrowed value may write a container above the one it was read from,
/// in an arm or a loop body. (ASan is what tells whether the value was kept.)
#[test]
fn a_value_outlives_a_store_above_its_container_in_a_branch() {
    let output = run_rc_exact(
        r#"import { print } from "std/io"
import { range, for, map } from "std/iter"

type Holder = { "lists": String[][] }

val make = (n: Int32): String[][] => range(0, 3).map(i => range(0, 2).map(k => "s${n}${i}${k}"))

val branch = (n: Int32, deep: String[][][]): String =>
  var turns = 0
  val row = deep[0][1]
  if n > 2 then
    deep[0] = [["new"]]
    turns = turns + 1
  else
    deep[0] = [["new"]]
    turns = turns + 2
  return "${row} ${turns}"

val looped = (n: Int32, deep: String[][][]): String =>
  val row = deep[0][1]
  range(0, n).for(i =>
    deep[0] = [["new ${i}"]])
  return "${row}"

val element = (n: Int32): String =>
  var turns = 0
  val deep: Holder[] = [{ "lists": make(n) }]
  val row = deep[0]["lists"][1]
  if n > 2 then
    deep[0] = { "lists": [["new"]] }
    turns = turns + 1
  else
    deep[0] = { "lists": [["new"]] }
    turns = turns + 2
  return "${row} ${turns}"

print(branch(3, [make(3)]))
print(branch(1, [make(1)]))
print(looped(3, [make(3)]))
print(element(3))
print(element(1))
"#,
    );
    assert_eq!(
        output,
        [r#"["s310", "s311"] 1"#, r#"["s110", "s111"] 2"#, r#"["s310", "s311"]"#, r#"["s310", "s311"] 1"#, r#"["s110", "s111"] 2"#]
    );
}

#[test]
fn test_freezing_an_element_of_a_list_parameter_is_no_lost_borrow() {
    let out = run_rc_exact(
        r#"import { print } from "std/io"
import { range, map } from "std/iter"
import { length } from "std/array"
import { frozen } from "std/async"

val sizes = (sets: Int32[][]): Int32[] =>
  return range(0, length(sets) * 2).map(job =>
    val members = frozen(sets[job / 2])
    return length(members)
  )

print(sizes([[1, 2], [3]]))
"#,
    );
    assert_eq!(out, ["[2, 2, 1, 1]"]);
}

#[test]
fn test_a_record_read_from_a_list_survives_freezing_the_list_in_the_same_step() {
    let src = r#"import { print } from "std/io"
import { range, map, reduce } from "std/iter"
import { length } from "std/array"
import { frozen } from "std/async"

type Row = { "id": Int32, "name": String }

val t = (rows: Row[]): String =>
  return rows.reduce("", (acc, r) => "${length(frozen(rows))} ${r}")

print(t(range(0, 20).map(i => { "id": i, "name": "row number ${i} with a long name" })))
"#;
    let expected = [r#"20 {"id": 19, "name": "row number 19 with a long name"}"#];
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
}
