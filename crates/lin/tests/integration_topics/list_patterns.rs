use super::*;

const REDUCE_SHARED: &str = r##"import { print } from "std/io"
import { toString } from "std/string"
import { range, reduce, map, for } from "std/iter"
import { push, length } from "std/array"

type S = { "a": Int64, "name": String }
type N = { "inner": S, "hist": Int32[], "n": Int32 }

val basic = (n: Int32): S =>
  val init: S = { "a": 0i64, "name": "n" }
  return range(0, n).reduce(init, (s, i) => { "a": s["a"] + i, "name": "${i}" })

val keep = (n: Int32): String =>
  val init: S = { "a": 7i64, "name": "init${n}" }
  val r = range(0, n).reduce(init, (s, i) => if i % 3 == 0 then s else { "a": s["a"] + 1i64, "name": s["name"] })
  return "${r} ${init}"

val mutate = (n: Int32): String =>
  val init: S = { "a": 0i64, "name": "m${n}" }
  val r = range(0, n).reduce(init, (s, i) =>
    s["a"] = s["a"] + i
    return s
  )
  r["a"] = r["a"] + 100i64
  return "${r} ${init}"

val mutateThenNew = (n: Int32): String =>
  val init: S = { "a": 1i64, "name": "q${n}" }
  val r = range(0, n).reduce(init, (s, i) =>
    s["a"] = s["a"] + 1i64
    return { "a": s["a"], "name": "${s["name"]}." }
  )
  return "${r} ${init}"

val early = (n: Int32): S =>
  val init: S = { "a": 0i64, "name": "e" }
  return range(0, n).reduce(init, (s, i) =>
    if i % 2 == 0 then
      return s
    if i % 5 == 0 then
      return { "a": s["a"] * 2i64, "name": "five${i}" }
    return { "a": s["a"] + 1i64, "name": s["name"] }
  )

val nested = (n: Int32): N =>
  val init: N = { "inner": { "a": 0i64, "name": "z" }, "hist": [], "n": 0 }
  return range(0, n).reduce(init, (s, i) =>
    s["hist"].push(i)
    return { "inner": { "a": s["inner"]["a"] + i, "name": "i${i}" }, "hist": s["hist"], "n": s["n"] + 1 }
  )

val nestedKeep = (n: Int32): String =>
  val inner: S = { "a": 5i64, "name": "shared${n}" }
  val init: N = { "inner": inner, "hist": [], "n": 0 }
  val r = range(0, n).reduce(init, (s, i) => { "inner": s["inner"], "hist": [i], "n": i })
  r["inner"]["a"] = 99i64
  return "${r} ${inner} ${init}"

val best = (n: Int32): String =>
  val xs: S[] = range(0, n).map((i: Int32): S => { "a": i * 7 % 11, "name": "x${i}" })
  val none: S = { "a": -1i64, "name": "none" }
  val r = xs.reduce(none, (b, x) => if x["a"] > b["a"] then x else b)
  r["name"] = "${r["name"]}!"
  return "${r} ${xs} ${none}"

val useInit = (n: Int32): String =>
  val init: S = { "a": 3i64, "name": "u${n}" }
  val r = range(0, n).reduce(init, (s, i) => if i == 1 then init else { "a": s["a"] + 1i64, "name": "v" })
  return "${r} ${init}"

val str = (n: Int32): String =>
  val init = "s${n}"
  val r = range(0, n).reduce(init, (s, i) => if i % 4 == 0 then s else "${s}${i}")
  return "${r} ${init}"

val arr = (n: Int32): String =>
  val init: Int32[] = [n]
  val r = range(0, n).reduce(init, (s, i) =>
    s.push(i)
    return s
  )
  val fresh = range(0, n).reduce(init, (s, i) => [i, length(s)])
  return "${r} ${init} ${fresh}"

val mapAcc = (n: Int32): String =>
  val init: { String: Int32 } = {}
  val r = range(0, n).reduce(init, (m, i) =>
    m["k${i % 3}"] = i
    return m
  )
  return "${r} ${init}"

val nullable = (n: Int32): S | Null =>
  val init: S | Null = null
  return range(0, n).reduce(init, (s: S | Null, i: Int32): S | Null => if i % 3 == 0 then null else { "a": i, "name": "nn" })

val union = (n: Int32): Int32 | String =>
  val init: Int32 | String = 0
  return range(0, n).reduce(init, (s, i) => if i % 3 == 0 then "s${i}" else i)

val wide = (n: Int32): S =>
  val init: S = { "a": 0i64, "name": "w" }
  return range(0, n).reduce(init, (s: S, i: Int32): S => { "a": i, "name": s["name"], "extra": i })

val emptyRange = (n: Int32): String =>
  val init: S = { "a": 9i64, "name": "empty${n}" }
  val r = range(n, 0).reduce(init, (s, i) => { "a": 0i64, "name": "no" })
  r["a"] = 10i64
  return "${r} ${init}"

print(basic(10))
print(keep(10))
print(mutate(10))
print(mutateThenNew(5))
print(early(20))
print(nested(5))
print(nestedKeep(4))
print(best(9))
print(useInit(1))
print(useInit(2))
print(useInit(5))
print(str(10))
print(arr(5))
print(mapAcc(10))
print(nullable(10))
print(union(10))
print(union(11))
print(wide(4))
print(emptyRange(3))
"##;

const REDUCE_HEAP: &str = r##"import { print } from "std/io"
import { toString, split } from "std/string"
import { range, reduce, map, for } from "std/iter"
import { push, length } from "std/array"
import { async, await } from "std/async"

type S = { "a": Int64, "name": String, "tags": String[] }
type P = { "x": Int32, "label": String }

val arrEmpty = (n: Int32): String =>
  val init: Int32[] = []
  val r = range(0, n).reduce(init, (s, i) =>
    s.push(i)
    return s
  )
  return "${r} ${init}"

val arrNew = (n: Int32): String =>
  val init: Int32[] = [n]
  val r = range(0, n).reduce(init, (s, i) => [i, length(s)])
  return "${r} ${init}"

val strArr = (n: Int32): String =>
  val init: String[] = []
  val r = range(0, n).reduce(init, (s, i) => if i % 2 == 0 then s else ["x${i}", "${length(s)}"])
  return "${r} ${init}"

val tuple = (n: Int32): String =>
  val init: [Int32, String] = [0, "t${n}"]
  val r = range(0, n).reduce(init, (s, i) => [s[0] + i, "${s[1]}."])
  return "${r} ${init}"

val recArr = (n: Int32): String =>
  val init: P[] = []
  val r = range(0, n).reduce(init, (s, i) =>
    s.push({ "x": i, "label": "p${i}" })
    return s
  )
  val r2 = r.reduce(init, (s, p) => [p])
  return "${r} ${init} ${r2}"

val packedSrc = (n: Int32): String =>
  val xs: P[] = range(0, n).map((i: Int32): P => { "x": i, "label": "p${i}" })
  val init: P = { "x": 0, "label": "sum${n}" }
  val r = xs.reduce(init, (s, p) => { "x": s["x"] + p["x"], "label": p["label"] })
  val m = xs.reduce(init, (s, p, i) => if i % 2 == 0 then p else s)
  m["x"] = 1000
  val q = xs.reduce(init, (s, p) => p)
  return "${r} ${m} ${q} ${xs} ${init}"

val strList = (n: Int32): String =>
  val words = range(0, n).map(i => "w${i}")
  val init = "start${n}"
  val last = words.reduce(init, (s, w) => w)
  val same = words.reduce(init, (s, w) => s)
  val joined = words.reduce("", (s, w) => "${s}${w}")
  return "${last} ${same} ${joined} ${init} ${words}"

val heapFields = (n: Int32): String =>
  val init: S = { "a": 0i64, "name": "h${n}", "tags": ["t"] }
  val r = range(0, n).reduce(init, (s, i) =>
    if i % 4 == 0 then
      return { "a": s["a"], "name": "${s["name"]}+", "tags": s["tags"] }
    if i % 4 == 1 then
      return { "a": s["a"] + i, "name": s["name"], "tags": ["n${i}", ...s["tags"]] }
    if i % 4 == 2 then
      s["tags"] = ["m"]
    return s
  )
  return "${r} ${init}"

val boom = (n: Int32): Int64 =>
  val init: S = { "a": 0i64, "name": "b${n}", "tags": ["z"] }
  val r = range(0, n).reduce(init, (s, i) =>
    val xs = [1, 2, 3]
    return { "a": s["a"] + xs[i % 5], "name": "${s["name"]}.", "tags": ["q${i}", ...s["tags"]] }
  )
  return r["a"]

val boomStr = (n: Int32): String =>
  val xs = [1, 2, 3]
  return range(0, n).reduce("s${n}", (s, i) => "${s}${xs[i]}")

val boomArr = (n: Int32): String[] =>
  val xs = [1, 2, 3]
  val init: String[] = []
  return range(0, n).reduce(init, (s, i) => ["${xs[i]}", ...s])

val closures = (n: Int32): String =>
  var seen = 0
  val init: S = { "a": 0i64, "name": "c", "tags": [] }
  val r = range(0, n).reduce(init, (s, i) =>
    val f = () => s["a"] + i
    seen = seen + 1
    return { "a": f(), "name": s["name"], "tags": s["tags"] }
  )
  return "${r} ${seen}"

val chained = (n: Int32): String =>
  val init: S = { "a": 0i64, "name": "n", "tags": [] }
  val r = range(0, n).reduce(init, (s, i) =>
    range(0, i).reduce(s, (t, j) => { "a": t["a"] + j, "name": t["name"], "tags": t["tags"] })
  )
  return "${r} ${init}"

print(arrEmpty(5))
print(arrNew(5))
print(strArr(6))
print(tuple(5))
print(recArr(4))
print(packedSrc(5))
print(strList(4))
print(heapFields(9))
print(heapFields(0))
print(closures(5))
print(chained(5))
print(await(async(() => boom(3))))
"##;

#[test]
fn reduce_record_and_heap_accumulators_keep_reference_semantics() {
    assert_union_case(REDUCE_SHARED, &[
        r#"{"a": 45, "name": "9"}"#,
        r#"{"a": 13, "name": "init10"} {"a": 7, "name": "init10"}"#,
        r#"{"a": 145, "name": "m10"} {"a": 145, "name": "m10"}"#,
        r#"{"a": 6, "name": "q5....."} {"a": 2, "name": "q5"}"#,
        r#"{"a": 18, "name": "five15"}"#,
        r#"{"inner": {"a": 10, "name": "i4"}, "hist": [0, 1, 2, 3, 4], "n": 5}"#,
        r#"{"inner": {"a": 99, "name": "shared4"}, "hist": [3], "n": 3} {"a": 99, "name": "shared4"} {"inner": {"a": 99, "name": "shared4"}, "hist": [], "n": 0}"#,
        r#"{"a": 10, "name": "x3!"} [{"a": 0, "name": "x0"}, {"a": 7, "name": "x1"}, {"a": 3, "name": "x2"}, {"a": 10, "name": "x3!"}, {"a": 6, "name": "x4"}, {"a": 2, "name": "x5"}, {"a": 9, "name": "x6"}, {"a": 5, "name": "x7"}, {"a": 1, "name": "x8"}] {"a": -1, "name": "none"}"#,
        r#"{"a": 4, "name": "v"} {"a": 3, "name": "u1"}"#,
        r#"{"a": 3, "name": "u2"} {"a": 3, "name": "u2"}"#,
        r#"{"a": 6, "name": "v"} {"a": 3, "name": "u5"}"#,
        r#"s101235679 s10"#,
        r#"[5, 0, 1, 2, 3, 4] [5, 0, 1, 2, 3, 4] [4, 2]"#,
        r#"{"k0": 9, "k1": 7, "k2": 8} {"k0": 9, "k1": 7, "k2": 8}"#,
        r#"null"#,
        r#"s9"#,
        r#"10"#,
        r#"{"a": 3, "name": "w"}"#,
        r#"{"a": 10, "name": "empty3"} {"a": 10, "name": "empty3"}"#,
    ]);
}

#[test]
fn reduce_heap_accumulators_from_lists_ranges_and_packed_records() {
    assert_union_case(REDUCE_HEAP, &[
        r#"[0, 1, 2, 3, 4] [0, 1, 2, 3, 4]"#,
        r#"[4, 2] [5]"#,
        r#"["x5", "2"] []"#,
        r#"[10, "t5....."] [0, "t5"]"#,
        r#"[{"x": 0, "label": "p0"}, {"x": 1, "label": "p1"}, {"x": 2, "label": "p2"}, {"x": 3, "label": "p3"}] [{"x": 0, "label": "p0"}, {"x": 1, "label": "p1"}, {"x": 2, "label": "p2"}, {"x": 3, "label": "p3"}] [{"x": 3, "label": "p3"}]"#,
        r#"{"x": 10, "label": "p4"} {"x": 1000, "label": "p4"} {"x": 1000, "label": "p4"} [{"x": 0, "label": "p0"}, {"x": 1, "label": "p1"}, {"x": 2, "label": "p2"}, {"x": 3, "label": "p3"}, {"x": 1000, "label": "p4"}] {"x": 0, "label": "sum5"}"#,
        r#"w3 start4 w0w1w2w3 start4 ["w0", "w1", "w2", "w3"]"#,
        r#"{"a": 6, "name": "h9+++", "tags": ["m"]} {"a": 0, "name": "h9", "tags": ["t"]}"#,
        r#"{"a": 0, "name": "h0", "tags": ["t"]} {"a": 0, "name": "h0", "tags": ["t"]}"#,
        r#"{"a": 10, "name": "c", "tags": []} 5"#,
        r#"{"a": 10, "name": "n", "tags": []} {"a": 0, "name": "n", "tags": []}"#,
        r#"6"#,
    ]);
}

/// One `reduce` per accumulator kind, called `n` times: `live_allocs` must not grow with `n`.
fn reduce_leak_prog(call: &str, n: u32) -> String {
    format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ range, reduce, for }} from "std/iter"
import {{ push, length }} from "std/array"
import {{ async, await }} from "std/async"
type S = {{ "a": Int64, "name": String, "tags": String[] }}
val record = (n: Int32): String =>
  val init: S = {{ "a": 0i64, "name": "r${{n}}", "tags": [] }}
  val r = range(0, n).reduce(init, (s, i) =>
    if i % 3 == 0 then
      return s
    if i % 3 == 1 then
      s["tags"] = ["m${{i}}"]
      return s
    return {{ "a": s["a"] + i, "name": "${{s["name"]}}.", "tags": ["t${{i}}", ...s["tags"]] }}
  )
  return "${{r}} ${{init}}"
val fromList = (n: Int32): String =>
  val xs = ["a${{n}}", "b${{n}}", "c"]
  val init: S = {{ "a": 0i64, "name": "l", "tags": [] }}
  val r = xs.reduce(init, (s, w) => {{ "a": s["a"] + 1i64, "name": w, "tags": [w] }})
  return "${{r}} ${{xs.reduce("", (s, w) => w)}} ${{xs.reduce("", (s, w) => "${{s}}${{w}}")}}"
val str = (n: Int32): String =>
  val init = "s${{n}}"
  val r = range(0, n).reduce(init, (s, i) => if i % 2 == 0 then s else "${{s}}x")
  return "${{r}} ${{init}}"
val arr = (n: Int32): String =>
  val init: Int32[] = [n]
  val r = range(0, n).reduce(init, (s, i) =>
    s.push(i)
    return s
  )
  val strs: String[] = []
  val q = range(0, n).reduce(strs, (s, i) => ["q${{i}}", ...s])
  val t: [Int32, String] = [0, "t${{n}}"]
  val u = range(0, n).reduce(t, (s, i) => [s[0] + i, "${{s[1]}}."])
  return "${{r}} ${{q}} ${{u}}"
val map = (n: Int32): String =>
  val init: {{ String: String }} = {{}}
  val r = range(0, n).reduce(init, (m, i) =>
    m["k${{i % 3}}"] = "v${{i}}"
    return m
  )
  val fresh: {{ String: String }} = range(0, n).reduce(init, (m, i) => m)
  return "${{r}} ${{fresh}}"
val fault = (n: Int32): String =>
  val xs = [1, 2, 3]
  val init: S = {{ "a": 0i64, "name": "f${{n}}", "tags": ["z"] }}
  val r = range(0, n).reduce(init, (s, i) => {{ "a": s["a"] + xs[i], "name": "${{s["name"]}}.", "tags": ["q${{i}}", ...s["tags"]] }})
  return "${{r}}"
range(0, {n}).for(_ =>
  val r = {call}
)
print("done")
"#)
}

#[test]
fn reduce_record_accumulator_does_not_leak() {
    assert_no_per_call_leak(|n| reduce_leak_prog("record(8)", n), "reduce_record");
}

#[test]
fn reduce_accumulator_over_list_does_not_leak() {
    assert_no_per_call_leak(|n| reduce_leak_prog("fromList(3)", n), "reduce_list");
}

#[test]
fn reduce_string_accumulator_does_not_leak() {
    assert_no_per_call_leak(|n| reduce_leak_prog("str(8)", n), "reduce_string");
}

#[test]
fn reduce_array_accumulator_does_not_leak() {
    assert_no_per_call_leak(|n| reduce_leak_prog("arr(6)", n), "reduce_array");
}

#[test]
fn reduce_map_accumulator_does_not_leak() {
    assert_no_per_call_leak(|n| reduce_leak_prog("map(6)", n), "reduce_map");
}

#[test]
fn reduce_fault_inside_async_does_not_leak() {
    assert_no_per_call_leak(|n| reduce_leak_prog("await(async(() => fault(6)))", n), "reduce_fault");
}

#[test]
fn reduce_concrete_accumulator_is_carried_unboxed() {
    let ir = build_ir(r#"
import { print } from "std/io"
import { range, reduce } from "std/iter"
type S = { "a": Int64, "b": Int64 }
val records = (n: Int32): S =>
  val init: S = { "a": 1i64, "b": 2i64 }
  return range(0, n).reduce(init, (s, i) => { "a": s["b"], "b": s["a"] + s["b"] })
val strings = (n: Int32): String => range(0, n).reduce("", (s, i) => "${s}x")
print(records(10))
print(strings(10))
"#);
    for name in ["records", "strings"] {
        let f = ir_function(&ir, name);
        for boxed in ["@lin_box_record", "@lin_map_get", "@lin_array_get", "@lin_array_alloc", "@lin_flat_array_alloc"] {
            assert!(!f.contains(boxed), "{name} calls {boxed}:\n{f}");
        }
    }
}

const ZIP_PAIRS: &str = r##"import { print } from "std/io"
import { toString } from "std/string"
import { range, reduce, map, for } from "std/iter"
import { zip, push, set, sum, reverse, length } from "std/array"
import { async, await } from "std/async"

type P = { "x": Int32, "label": String }

val ints = (n: Int32): String =>
  val xs = range(0, n).map(i => i * 3 + 1)
  val ys = range(0, n + 2).map(i => i * 5)
  val a = zip(xs, ys).map(p => p[0] * 100 + p[1])
  val b = zip(ys, xs).map((p, i) => p[0] - p[1] + i)
  val c = zip(xs, ys).reduce(0, (acc, p) => acc + p[0] * p[1])
  val d = zip(xs, ys).reduce(0i64, (acc, p, i) => acc + p[0] + p[1] + i)
  var e = 0
  zip(xs, ys).for((p, i) =>
    e = e + p[0] * (i + 1) - p[1]
  )
  val f = zip(xs, ys).map(p => [p[1], p[0]])
  val g = zip(xs, ys).map(p => p)
  val h = zip(xs, xs.reverse()).map(p => (p[0] * p[1]) % 1000).sum()
  return "${a} ${b} ${c} ${d} ${e} ${f} ${g} ${h}"

val strings = (n: Int32): String =>
  val names = range(0, n).map(i => "n${i}")
  val tags = range(0, n).map(i => "t${i * 2}")
  val joined = zip(names, tags).map(p => "${p[0]}:${p[1]}")
  val all = zip(names, tags).reduce("", (acc, p) => "${acc}${p[1]}")
  val firsts = zip(names, tags).map(p => p[0])
  var seen: String[] = []
  zip(names, tags).for(p =>
    seen = [p[1], ...seen]
  )
  return "${joined} ${all} ${firsts} ${seen} ${names}"

val destructured = (n: Int32): String =>
  val xs = range(0, n).map(i => i)
  val ys = range(0, n).map(i => "s${i}")
  val a = zip(xs, ys).map(p =>
    val [x, y] = p
    return "${y}=${x + 1}"
  )
  return "${a}"

val records = (n: Int32): String =>
  val ps: P[] = range(0, n).map((i: Int32): P => { "x": i, "label": "p${i}" })
  val qs: P[] = range(0, n).map((i: Int32): P => { "x": i * 10, "label": "q${i}" })
  val a = zip(ps, qs).map(p => p[0]["x"] + p[1]["x"])
  val b = zip(ps, qs).map(p => p[1])
  val c = zip(ps, qs).reduce({ "x": 0, "label": "z" }, (acc, p) => { "x": acc["x"] + p[0]["x"], "label": p[1]["label"] })
  zip(ps, qs).for(p =>
    print("${p[0]["label"]}/${p[1]["label"]}")
  )
  return "${a} ${b} ${c} ${ps}"

val tagged = (n: Int32): String =>
  var xs: Int32[] = []
  range(0, n).for(i => xs.push(i))
  val a = zip(xs, xs).map(p => p[0] + p[1])
  return "${a} ${zip(xs, xs).reduce(0, (s, p) => s + p[0])}"

val writes = (n: Int32): String =>
  val xs = range(0, n).map(i => i)
  val ys = range(0, n).map(i => i)
  zip(xs, ys).for(p =>
    ys.set(n - 1, 100 + p[1])
  )
  val a = zip(xs, ys).map(p =>
    xs.push(p[0])
    return p[0] + p[1]
  )
  return "${ys} ${a} ${length(xs)}"

val empty = (n: Int32): String =>
  val none: Int32[] = []
  val xs = range(0, n).map(i => i)
  return "${zip(none, xs).map(p => p[0])} ${zip(xs, none).reduce(7, (s, p) => s + p[1])}"

val boom = (n: Int32): String =>
  val xs = range(0, n).map(i => i)
  val names = range(0, n).map(i => "b${i}")
  val small = ["a", "b"]
  return "${zip(names, xs).map(p => "${p[0]}${small[p[1]]}")}"

print(ints(5))
print(ints(0))
print(strings(4))
print(destructured(3))
print(records(3))
print(tagged(4))
print(writes(4))
print(empty(3))
print(await(async(() => boom(2))))
"##;

#[test]
fn zip_consumed_pair_by_pair_matches_the_materialised_pairs() {
    assert_union_case(ZIP_PAIRS, &[
        r#"[100, 405, 710, 1015, 1320] [-1, 2, 5, 8, 11] 500 95 85 [[0, 1], [5, 4], [10, 7], [15, 10], [20, 13]] [[1, 0], [4, 5], [7, 10], [10, 15], [13, 20]] 155"#,
        r#"[] [] 0 0 0 [] [] 0"#,
        r#"["n0:t0", "n1:t2", "n2:t4", "n3:t6"] t0t2t4t6 ["n0", "n1", "n2", "n3"] ["t6", "t4", "t2", "t0"] ["n0", "n1", "n2", "n3"]"#,
        r#"["s0=1", "s1=2", "s2=3"]"#,
        r#"p0/q0"#,
        r#"p1/q1"#,
        r#"p2/q2"#,
        r#"[0, 11, 22] [{"x": 0, "label": "q0"}, {"x": 10, "label": "q1"}, {"x": 20, "label": "q2"}] {"x": 3, "label": "q2"} [{"x": 0, "label": "p0"}, {"x": 1, "label": "p1"}, {"x": 2, "label": "p2"}]"#,
        r#"[0, 2, 4, 6] 6"#,
        r#"[0, 1, 2, 103] [0, 2, 4, 106] 8"#,
        r#"[] 7"#,
        r#"["b0a", "b1b"]"#,
    ]);
}

#[test]
fn zip_feeding_map_reduce_or_for_builds_no_pairs() {
    let ir = build_ir(r#"
import { print } from "std/io"
import { range, map, reduce, for } from "std/iter"
import { zip } from "std/array"
val mapped = (xs: Int32[], ys: Int32[]): Int32[] => zip(xs, ys).map(p => p[0] * p[1])
val reduced = (xs: Int32[], ys: Int32[]): Int32 => zip(xs, ys).reduce(0, (acc, p) => acc + p[0] * p[1])
val walked = (xs: Int32[], ys: Int32[]): Int32 =>
  var acc = 0
  zip(xs, ys).for(p =>
    val [x, y] = p
    acc = acc + x * y
  )
  return acc
val kept = (xs: Int32[], ys: Int32[]): Int32 => zip(xs, ys).map(p => p).reduce(0, (acc, p) => acc + p[0])
val xs = range(0, 3).map(i => i)
print(mapped(xs, xs))
print(reduced(xs, xs))
print(walked(xs, xs))
print(kept(xs, xs))
"#);
    for name in ["mapped", "reduced", "walked"] {
        let f = ir_function(&ir, name);
        assert!(!f.contains("@\"zip$"), "{name} builds the pairs:\n{f}");
    }
    assert!(ir_function(&ir, "kept").contains("@\"zip$"), "a pair that escapes must still be built");
}

const RECORD_SORT: &str = r##"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, for, reduce } from "std/iter"
import { sort, push, set, length } from "std/array"
import { async, await } from "std/async"

type T = { "dep": Int32, "name": String }

val cmp = (a: T, b: T): Int32 => 0

val mk = (n: Int32): T[] => range(0, n).map((i: Int32): T => { "dep": (i * 7) % 5, "name": "t${i}" })

val stable = (n: Int32): String =>
  val xs = mk(n)
  val s = xs.sort((a, b) => if a["dep"] < b["dep"] then -1 else if a["dep"] > b["dep"] then 1 else 0)
  val d = xs.sort((a, b) => b["dep"] - a["dep"])
  return "${s} ${d} ${xs}"

val whole = (n: Int32): String =>
  val xs = mk(n)
  val s = xs.sort((a, b) =>
    val l = "${a}"
    val r = "${b}"
    return if l < r then 1 else if l > r then -1 else 0
  )
  s[0]["dep"] = 100
  return "${s} ${xs}"

val early = (n: Int32): String =>
  val xs = mk(n)
  val s = xs.sort((a, b) =>
    if a["dep"] == b["dep"] then
      return 0
    return a["dep"] - b["dep"]
  )
  return "${s}"

var shared: T[] = []
val writes = (n: Int32): String =>
  shared = mk(n)
  var calls = 0
  val s = shared.sort((a, b) =>
    shared[0] = { "dep": -1, "name": "replaced" }
    a["name"] = "${a["name"]}."
    return a["dep"] - b["dep"]
  )
  return "${s} ${shared}"

val boomName = (n: Int32): String =>
  val xs = mk(n)
  val s = xs.sort((a, b) =>
    val names = [a["name"], b["name"]]
    return if names[a["dep"]] < "z" then a["dep"] - b["dep"] else 0
  )
  return "${s}"

val ints = (n: Int32): String =>
  val xs = range(0, n).map(i => (i * 13) % 11)
  return "${xs.sort((a, b) => a - b)} ${xs.sort((a, b) => b - a)} ${xs}"

print(stable(12))
print(stable(1))
print(stable(0))
print(whole(6))
print(early(9))
print(writes(6))
print(ints(9))
print(ints(0))
print(await(async(() => boomName(1))))
"##;

#[test]
fn record_sort_with_a_literal_comparator_is_stable_and_survives_writes() {
    assert_union_case(RECORD_SORT, &[
        r#"[{"dep": 0, "name": "t0"}, {"dep": 0, "name": "t5"}, {"dep": 0, "name": "t10"}, {"dep": 1, "name": "t3"}, {"dep": 1, "name": "t8"}, {"dep": 2, "name": "t1"}, {"dep": 2, "name": "t6"}, {"dep": 2, "name": "t11"}, {"dep": 3, "name": "t4"}, {"dep": 3, "name": "t9"}, {"dep": 4, "name": "t2"}, {"dep": 4, "name": "t7"}] [{"dep": 4, "name": "t2"}, {"dep": 4, "name": "t7"}, {"dep": 3, "name": "t4"}, {"dep": 3, "name": "t9"}, {"dep": 2, "name": "t1"}, {"dep": 2, "name": "t6"}, {"dep": 2, "name": "t11"}, {"dep": 1, "name": "t3"}, {"dep": 1, "name": "t8"}, {"dep": 0, "name": "t0"}, {"dep": 0, "name": "t5"}, {"dep": 0, "name": "t10"}] [{"dep": 0, "name": "t0"}, {"dep": 2, "name": "t1"}, {"dep": 4, "name": "t2"}, {"dep": 1, "name": "t3"}, {"dep": 3, "name": "t4"}, {"dep": 0, "name": "t5"}, {"dep": 2, "name": "t6"}, {"dep": 4, "name": "t7"}, {"dep": 1, "name": "t8"}, {"dep": 3, "name": "t9"}, {"dep": 0, "name": "t10"}, {"dep": 2, "name": "t11"}]"#,
        r#"[{"dep": 0, "name": "t0"}] [{"dep": 0, "name": "t0"}] [{"dep": 0, "name": "t0"}]"#,
        r#"[] [] []"#,
        r#"[{"dep": 100, "name": "t2"}, {"dep": 3, "name": "t4"}, {"dep": 2, "name": "t1"}, {"dep": 1, "name": "t3"}, {"dep": 0, "name": "t5"}, {"dep": 0, "name": "t0"}] [{"dep": 0, "name": "t0"}, {"dep": 2, "name": "t1"}, {"dep": 100, "name": "t2"}, {"dep": 1, "name": "t3"}, {"dep": 3, "name": "t4"}, {"dep": 0, "name": "t5"}]"#,
        r#"[{"dep": 0, "name": "t0"}, {"dep": 0, "name": "t5"}, {"dep": 1, "name": "t3"}, {"dep": 1, "name": "t8"}, {"dep": 2, "name": "t1"}, {"dep": 2, "name": "t6"}, {"dep": 3, "name": "t4"}, {"dep": 4, "name": "t2"}, {"dep": 4, "name": "t7"}]"#,
        r#"[{"dep": 0, "name": "t0..."}, {"dep": 0, "name": "t5"}, {"dep": 1, "name": "t3.."}, {"dep": 2, "name": "t1..."}, {"dep": 3, "name": "t4."}, {"dep": 4, "name": "t2.."}] [{"dep": -1, "name": "replaced"}, {"dep": 2, "name": "t1..."}, {"dep": 4, "name": "t2.."}, {"dep": 1, "name": "t3.."}, {"dep": 3, "name": "t4."}, {"dep": 0, "name": "t5"}]"#,
        r#"[0, 1, 2, 3, 4, 5, 6, 8, 10] [10, 8, 6, 5, 4, 3, 2, 1, 0] [0, 2, 4, 6, 8, 10, 1, 3, 5]"#,
        r#"[] [] []"#,
        r#"[{"dep": 0, "name": "t0"}]"#,
    ]);
}

#[test]
fn record_sort_comparator_fault_does_not_leak() {
    let prog = |n: u32| {
        format!(r#"import {{ print }} from "std/io"
import {{ range, map, for }} from "std/iter"
import {{ sort }} from "std/array"
import {{ async, await }} from "std/async"
type T = {{ "dep": Int32, "name": String }}
val boom = (n: Int32): Int32 =>
  val xs: T[] = range(0, 8).map((i: Int32): T => {{ "dep": (i * 7) % 5, "name": "t${{i + n}}" }})
  val limit = [1, 2]
  val s = xs.sort((a, b) => a["dep"] - b["dep"] + limit[a["dep"]])
  return s[0]["dep"]
range(0, {n}).for(i =>
  val r = await(async(() => boom(i)))
)
print("done")
"#)
    };
    assert_no_per_call_leak(prog, "sort_fault");
}

#[test]
fn record_sort_moves_positions_not_records() {
    let ir = build_ir(r#"
import { print } from "std/io"
import { range, map } from "std/iter"
import { sort } from "std/array"
type T = { "dep": Int32, "arr": Int32 }
val ordered = (xs: T[]): T[] => xs.sort((a, b) => a["dep"] - b["dep"])
val xs: T[] = range(0, 3).map((i: Int32): T => { "dep": i, "arr": i })
print(ordered(xs))
"#);
    let f = ir_function(&ir, "ordered");
    assert!(!f.contains("@lin_sealed_ptr_array_set"), "the merge stores records:\n{f}");
}

/// Ten pairs of five bodies: `range(0, 4).for` around `range(i + 1, 5).for`, and the same as `reduce`.
const PAIR_LOOPS: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, reduce } from "std/iter"
import { set } from "std/array"
import { sqrt } from "std/math"

val x: Float64[] = [1.0, 2.0, 4.0, 8.0, 16.0]
val v: Float64[] = [0.0, 0.0, 0.0, 0.0, 0.0]

val advance = (dt: Float64): Null =>
  range(0, 4).for(i =>
    range(i + 1, 5).for(j =>
      val d = sqrt((x[i] - x[j]) * (x[i] - x[j]) + dt)
      set(v, i, v[i] - d)
      set(v, j, v[j] + d)
    )
  )

val energy = (): Float64 =>
  range(0, 5).reduce(0.0, (acc, i) =>
    range(i + 1, 5).reduce(acc, (e, j) => e + sqrt(x[i] * x[j] + v[i]))
  )

val run = (step: Int32): Null =>
  return if step >= 100 then
    null
  else
    advance(0.5)
    run(step + 1)

run(0)
print(toString(energy() > 0.0))
print("${v}")
"#;

#[test]
fn small_constant_range_loop_nests_are_unrolled() {
    let want = run_env(PAIR_LOOPS, &[("LIN_NO_UNROLL_HINT", "1")]);
    assert_eq!(run(PAIR_LOOPS), want);
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let [src, bin, ll] = ["lin", "bin", "ll"].map(|ext| ws.join(format!("target/lin_test_unroll_{id}.{ext}")));
    let bin = bin.with_extension("");
    fs::write(&src, PAIR_LOOPS).unwrap();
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
    // One square root for each of the ten pairs, in each nest.
    let roots = ir.matches("call double @llvm.sqrt.f64").count() + ir.matches("tail call double @llvm.sqrt.f64").count();
    assert!(roots >= 20, "the pair loops stayed looped ({roots} square roots):\n{ir}");
}

#[test]
fn unrolled_range_loops_fault_where_the_looped_ones_do() {
    let src = r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { async, await } from "std/async"
val walk = (n: Int32): Int32 =>
  val xs = [10, 20, 30]
  var total = 0
  range(0, 3).for(i =>
    range(i, 4).for(j =>
      total = total + xs[j] + n
    )
  )
  return total
print(await(async(() => walk(1))))
"#;
    let looped = run_env(src, &[("LIN_NO_UNROLL_HINT", "1")]);
    // The two builds differ only in the source path the message names.
    let fault = "lin:9:25: Runtime error: array index 3 out of bounds (len 3)";
    assert!(looped[0].contains(fault), "{looped:?}");
    assert!(run(src)[0].contains(fault));
}

#[test]
fn range_loops_that_build_values_are_not_unrolled() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
import { push, length } from "std/array"
type Item = { "id": Int32 }
val make = (i: Int32): Item => { "id": i }
val items: Item[] = []
range(0, 16).for(i => push(items, make(i)))
print(toString(length(items)))
"#;
    assert_eq!(run(src), ["16"]);
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let [path, ll] = ["lin", "ll"].map(|ext| ws.join(format!("target/lin_test_setup_{id}.{ext}")));
    let bin = ll.with_extension("");
    fs::write(&path, src).unwrap();
    let out = lin_cmd()
        .args(["build", path.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let ir = fs::read_to_string(&ll).unwrap_or_default();
    for path in [&path, &bin, &ll] {
        let _ = fs::remove_file(path);
    }
    assert!(out.status.success(), "build failed:\n{}", String::from_utf8_lossy(&out.stderr));
    assert!(!ir.contains("llvm.loop.unroll.full"), "a setup loop was marked for unrolling");
}

const SORT_ANY_COMPARATOR: &str = r##"import { print } from "std/io"
import { range, map, filter, for } from "std/iter"
import { sort, push, length } from "std/array"
import { async, await } from "std/async"

type P = { "id": Int32, "x": Int32, "name": String }
val make = (): P[] => range(0, 9).map(i => { "id": i, "x": (i * 5) % 4, "name": "p${(i * 7) % 3}" })
val ids = (ps: P[]): String => "${ps.map(p => p["id"])}"

val byX = (a: P, b: P): Int32 => a["x"] - b["x"]
val rows = make()
print(ids(rows.sort(byX)))
print(ids(rows))

val scaled = (d: Int32): String =>
  return ids(rows.sort((a, b) => (a["x"] - b["x"]) * d))
print(scaled(1))
print(scaled(-1))

val factory = (d: Int32): ((P, P) => Int32) =>
  print("factory")
  return (a: P, b: P): Int32 => (a["x"] - b["x"]) * d
print(ids(rows.sort(factory(-1))))

var current = byX
val swapping = (a: P, b: P): Int32 => a["id"] - b["id"]
current = (a: P, b: P): Int32 =>
  current = swapping
  return b["x"] - a["x"]
print(ids(rows.sort(current)))

var calls: String[] = []
val traced = (a: P, b: P): Int32 =>
  calls.push("${a["id"]}${b["id"]}")
  return a["x"] - b["x"]
print(ids(rows.sort(traced)))
print("${calls}")

val growing = make()
val grow = (a: P, b: P): Int32 =>
  growing.push({ "id": 99, "x": 0, "name": "new" })
  return a["x"] - b["x"]
print(ids(growing.sort(grow)))
print(length(growing) > 9)

val shared = make()
val bump = (a: P, b: P): Int32 =>
  a["id"] = a["id"] + 100
  return a["x"] - b["x"]
val bumped = shared.sort(bump)
print(ids(bumped))
print(ids(shared))

val byAny = (a: AnyVal, b: AnyVal): Int32 => if a is { "x": Int32 } && b is { "x": Int32 } then a["x"] - b["x"] else 0
val byId = (a: { "id": Int32 }, b: { "id": Int32 }): Int32 => b["id"] - a["id"]
print(ids(rows.sort(byId)))
val anyRows: AnyVal[] = [{ "x": 2 }, { "x": 1 }, { "x": 3 }]
print("${anyRows.sort(byAny)}")

val ints: Int32[] = [3, 1, 4, 1, 5, 9, 2, 6]
val down = (a: Int32, b: Int32): Int32 => b - a
print("${ints.sort(down)} ${ints}")
val floats: Float64[] = [2.5, -1.0, 7.25]
val up = (a: Float64, b: Float64): Int32 => if a < b then -1 else if a > b then 1 else 0
print("${floats.sort(up)}")

val words = ["pear", "fig", "apple", "fig", "date"]
val alpha = (a: String, b: String): Int32 => if a < b then -1 else if a > b then 1 else 0
print("${words.sort(alpha)} ${words}")
print("${words.sort((a, b) => a.length() - b.length())}")
val mixed: (Int32 | String)[] = [3, "b", 1, "a"]
print("${mixed.sort((a, b) => if a is Int32 then -1 else 1)}")
val nested: Int32[][] = [[3, 1], [1], [2, 2, 2]]
print("${nested.sort((a, b) => a.length() - b.length())}")
val none: String[] = []
print("${none.sort(alpha)} ${["x"].sort(alpha)}")

val faulty = (a: P, b: P): Int32 =>
  val xs: Int32[] = [1]
  return xs[a["id"] + 5]
val r = await(async(() => make().sort((a: P, b: P): Int32 =>
  val xs: Int32[] = [1]
  return xs[a["id"] + 5]
)))
print(r)
val q = await(async(() => ["b", "a", "c"].sort((a: String, b: String): Int32 =>
  val xs: Int32[] = [1]
  return xs[7]
)))
print(q)
"##;

/// A comparator that is not a literal reading its two elements (named, capturing, from a factory,
/// reassigned while sorting, mutating the list or its records) sorts as a call per pair does.
#[test]
fn sort_takes_any_comparator() {
    let out = run_rc_strict(SORT_ANY_COMPARATOR);
    let want = [
        r##"[0, 4, 8, 1, 5, 2, 6, 3, 7]"##,
        r##"[0, 1, 2, 3, 4, 5, 6, 7, 8]"##,
        r##"[0, 4, 8, 1, 5, 2, 6, 3, 7]"##,
        r##"[3, 7, 2, 6, 1, 5, 0, 4, 8]"##,
        r##"factory"##,
        r##"[3, 7, 2, 6, 1, 5, 0, 4, 8]"##,
        r##"[3, 7, 2, 6, 1, 5, 0, 4, 8]"##,
        r##"[0, 4, 8, 1, 5, 2, 6, 3, 7]"##,
        r##"["01", "23", "45", "67", "02", "12", "46", "56", "04", "14", "15", "25", "26", "36", "37", "08", "48", "18"]"##,
        r##"[0, 4, 8, 1, 5, 2, 6, 3, 7]"##,
        r##"true"##,
        r##"[400, 304, 8, 401, 105, 302, 106, 203, 7]"##,
        r##"[400, 401, 302, 203, 304, 105, 106, 7, 8]"##,
        r##"[8, 7, 6, 5, 4, 3, 2, 1, 0]"##,
        r##"[{"x": 1}, {"x": 2}, {"x": 3}]"##,
        r##"[9, 6, 5, 4, 3, 2, 1, 1] [3, 1, 4, 1, 5, 9, 2, 6]"##,
        r##"[-1.0, 2.5, 7.25]"##,
        r##"["apple", "date", "fig", "fig", "pear"] ["pear", "fig", "apple", "fig", "date"]"##,
        r##"["fig", "fig", "pear", "date", "apple"]"##,
        r##"[3, 1, "a", "b"]"##,
        r##"[[1], [3, 1], [2, 2, 2]]"##,
        r##"[] ["x"]"##,
    ];
    assert_eq!(out[..want.len()], want);
    let faults = &out[want.len()..];
    assert!(faults[0].contains("out of bounds (len 1)") && faults[1].contains("out of bounds (len 1)"), "{faults:?}");
}

#[test]
fn sort_under_a_named_comparator_stores_no_record() {
    let ir = build_ir(r#"
import { print } from "std/io"
import { range, map } from "std/iter"
import { sort } from "std/array"
type P = { "id": Int32, "x": Int32 }
val byX = (a: P, b: P): Int32 => a["x"] - b["x"]
val run = (n: Int32): P[] =>
  val rows: P[] = range(0, n).map(i => { "id": i, "x": i % 7 })
  return rows.sort(byX)
print(run(20))
"#);
    let f = ir_function(&ir, "run");
    assert!(!f.contains("@lin_sealed_ptr_array_set"), "run stores records while merging:\n{f}");
    assert!(!f.contains("@\"sort$"), "run calls the generic sort:\n{f}");
}
