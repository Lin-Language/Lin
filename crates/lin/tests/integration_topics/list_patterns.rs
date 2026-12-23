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

const ZIP_CHAINS: &str = r##"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, filter, for, reduce, some, every, find, while, flatMap, zipWith } from "std/iter"
import { zip, sum, product, min, max, length, push, reverse } from "std/array"
import { join } from "std/string"

type R = { "n": Int32, "s": String }
val twice = (x: Int32): Int32 => x * 2

val run = (xs: Int32[], ys: Int32[], words: String[], rs: R[], fs: Float64[], salt: Int32): Null =>
  print(toString(zip(xs, xs.reverse()).map(p => (p[0] * p[1] + salt) % 1000).sum()))
  print(toString(zip(xs, ys).map(p => p[0] + p[1] * 3).sum()))
  print(toString(xs.zip(ys).map(([x, y]) => x - y).product()))
  print(toString(zip(ys, xs).map(([x, y]) => x * y).min()))
  print(toString(zip(xs, ys).map(([x, y]) => x * y).max()))
  print(toString(zip(xs, ys).map(([x, y]) => x + y).filter(v => v % 2 == 0).map(v => v * 10).sum()))
  print(toString(zip(xs, ys).filter(([x, y]) => x < y).map(([x, y]) => x + y).sum()))
  print(toString(zip(xs, ys).filter(([x, y]) => x < y).length()))
  print(toString(zip(xs, ys).map(([x, y]) => x + y).length()))
  print(toString(zip(xs, ys).map(([x, y]) => x + y).some(v => v > 9)))
  print(toString(zip(xs, ys).some(([x, y]) => x > y)))
  print(toString(zip(xs, ys).every(([x, y]) => x != y)))
  print(toString(zip(xs, ys).map(([x, y]) => x + y).find(v => v > 7)))
  print(toString(zip(xs, ys).find(([x, y]) => x > 2)))
  zip(xs, ys).map(([x, y]) => x + y).for(v => print(toString(v)))
  zip(xs, words).filter(([x, w]) => x > 1).for(([x, w]) => print("${x}${w}"))
  zip(xs, ys).while(([x, y]) => x < y)
  print(toString(zip(xs, ys).filter(([x, y]) => x > 1).reduce(0, (a, [x, y]) => a + x * y)))
  print(toString(zip(xs, ys).map(([x, y]) => x + y).reduce([salt], (a, v) =>
    push(a, v)
    return a
  )))
  print(zip(words, words.reverse()).map(([a, b]) => "${a}${b}").join(","))
  print(toString(zip(xs, ys).map(([x, y]) => x + y)))
  print(toString(zip(xs, ys).filter(([x, y]) => x < y)))
  print(toString(zip(xs, ys).map(([x, y]) => [y, x])))
  print(toString(zip(xs.map(twice), ys.filter(y => y > 0)).map(([x, y]) => x + y).sum()))
  print(toString(zip(rs, words).map(([r, w]) => "${r["n"]}${r["s"]}${w}").join(" ")))
  print(toString(zip(rs, rs.reverse()).filter(([a, b]) => a["n"] < b["n"]).map(([a, b]) => b["n"] - a["n"]).sum()))
  print(toString(zip(fs, fs).filter(([a, b]) => a > 1.0).map(([a, b]) => a * b).sum()))
  print(toString(zipWith(xs, ys, (x, y) => x * 100 + y).sum()))
  print(toString(zipWith(xs, words, (x, w) => "${x}${w}")))
  print(toString(zip(xs, ys).map((p, i) => p[0] * 10 + i).sum()))
  print(toString(zip(xs, ys).filter(([x, y]) => y > 1).map((p, i) => p[0] * 10 + i)))
  val empty: Int32[] = []
  print(toString(zip(empty, xs).map(([x, y]) => x + y).sum()))
  print(toString(zip(xs, empty).some(([x, y]) => true)))
  print(toString(zip(xs, ys).map(p => p).map(p => p[0]).sum()))
  print("-- effects in a side chain")
  val log = (tag: String, x: Int32): Int32 =>
    print("${tag}${x}")
    return x
  print(toString(zip(xs.map(x => log("a", x)), ys.map(y => log("b", y))).map(([x, y]) => log("m", x + y)).sum()))
  print(toString(zip(xs, ys).map(([x, y]) => log("f", x + y)).map(v => log("g", v)).sum()))
  var seen = 0
  print(toString(zip(xs, ys).map(([x, y]) =>
    seen = seen + x
    return seen
  ).filter(v => v + seen > 0).sum()))
  print("-- writes a list")
  val grow: Int32[] = [1, 2, 3]
  print(toString(zip(grow, grow).map(([x, y]) =>
    push(grow, x)
    return x + y
  ).sum()))
  print(toString(grow))
  val alias: Int32[] = [1, 2, 3]
  zip(alias, ys).for(([x, y]) => alias[2] = 100)
  print(toString(alias))
  return null

range(0, 1).for(i =>
  run([1, 2, 3, 4], [5, 1, 7, 2, 9], ["a", "b", "c"], [{ "n": 1, "s": "x" }, { "n": 5, "s": "y" }, { "n": 9, "s": "z" }], [0.5, 1.5, 2.5], i)
)
"##;

#[test]
fn zip_chains_match_the_materialised_pairs() {
    assert_union_case(ZIP_CHAINS, &[
        r#"20"#,
        r#"55"#,
        r#"32"#,
        r#"2"#,
        r#"21"#,
        r#"220"#,
        r#"16"#,
        r#"2"#,
        r#"4"#,
        r#"true"#,
        r#"true"#,
        r#"true"#,
        r#"10"#,
        r#"[3, 7]"#,
        r#"6"#,
        r#"3"#,
        r#"10"#,
        r#"6"#,
        r#"2b"#,
        r#"3c"#,
        r#"31"#,
        r#"[0, 6, 3, 10, 6]"#,
        r#"ac,bb,ca"#,
        r#"[6, 3, 10, 6]"#,
        r#"[[1, 5], [3, 7]]"#,
        r#"[[5, 1], [1, 2], [7, 3], [2, 4]]"#,
        r#"35"#,
        r#"1xa 5yb 9zc"#,
        r#"8"#,
        r#"8.5"#,
        r#"1015"#,
        r#"["1a", "2b", "3c"]"#,
        r#"106"#,
        r#"[10, 31, 42]"#,
        r#"0"#,
        r#"false"#,
        r#"10"#,
        r#"-- effects in a side chain"#,
        r#"a1"#,
        r#"a2"#,
        r#"a3"#,
        r#"a4"#,
        r#"b5"#,
        r#"b1"#,
        r#"b7"#,
        r#"b2"#,
        r#"b9"#,
        r#"m6"#,
        r#"m3"#,
        r#"m10"#,
        r#"m6"#,
        r#"25"#,
        r#"f6"#,
        r#"f3"#,
        r#"f10"#,
        r#"f6"#,
        r#"g6"#,
        r#"g3"#,
        r#"g10"#,
        r#"g6"#,
        r#"25"#,
        r#"20"#,
        r#"-- writes a list"#,
        r#"12"#,
        r#"[1, 2, 3, 1, 2, 3]"#,
        r#"[1, 2, 100]"#,
    ]);
}

const ZIP_HEAP: &str = r##"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, filter, for, reduce, some, find, zipWith } from "std/iter"
import { zip, sum, push } from "std/array"
import { fromJson } from "std/json"

type R = { "n": Int32, "s": String }
type T = { "tag": "a", "v": Int32 } | { "tag": "b", "w": String }
type Nums = Int32[]
type Strs = String[]
type Rs = R[]

val plus = (a: Int32, b: Int32): Int32 => a + b
val label = (r: R, s: String): String => "${r["s"]}${r["n"]}:${s}"
val show = (t: T): String => match t
  is { "tag": "a" } => "a${t["v"]}"
  is { "tag": "b" } => "b${t["w"]}"

val heap = (k: Int32): Null =>
  val rs: R[] = range(0, 4).map(i => { "n": i + k, "s": "r${i}" })
  val words: String[] = range(0, 3).map(i => "w${i + k}")
  val nest: Int32[][] = range(0, 3).map(i => range(0, i + 1).map(j => j + k))
  val opt: (Int32 | Null)[] = [1, null, 3]
  val ts: T[] = [{ "tag": "a", "v": k }, { "tag": "b", "w": "q" }]
  print(toString(zip(rs, words).map(([r, w]) => label(r, w))))
  print(toString(zip(words, rs).map(([w, r]) => r)))
  print(toString(zip(rs, words).filter(([r, w]) => r["n"] > 1).map(([r, w]) => w)))
  print(toString(zip(nest, words).map(([xs, w]) => xs)))
  print(toString(zip(nest, nest).map(([x, y]) => x.sum() + y.sum()).sum()))
  print(toString(zip(opt, words).map(([o, w]) => "${toString(o)}${w}")))
  print(toString(zip(ts, words).map(([t, w]) => "${show(t)}${w}")))
  print(toString(zip(words, words).some(([x, y]) => x == y)))
  print(toString(zip(words, rs).find(([w, r]) => r["n"] > k)))
  print(toString(zip([1, 2, 3], [4, 5]).map(([x, y]) => plus(x, y))))
  zip(rs, rs).for(([x, y]) => print(label(x, y["s"])))
  print(toString(zip([1, 2, 3], words).reduce("", (acc, [x, w]) => "${acc}${plus(x, x)}${w}")))
  print(toString(zipWith(rs, words, label)))
  print(toString(zipWith(words, words, (x, y) => "${x}${y}")))
  print(toString(zipWith(nest, rs, (x, r) => x)))
  return null

val loose = (v: AnyVal, w: AnyVal): Null =>
  if v is Nums && w is Strs then
    print(toString(zip(v, w).map(([n, s]) => "${n + 1}${s}")))
    print(toString(zip(v, v).map(([n, m]) => n * m).sum()))
  else
    print("no")
  if v is Rs then
    print(toString(zip(v, v).map(([a, b]) => a["n"] + b["n"]).sum()))
  return null

range(0, 2).for(k =>
  heap(k)
  val mixed: AnyVal = [1, 2, k]
  val names: AnyVal = ["a", "b"]
  loose(mixed, names)
  val records: AnyVal = [{ "n": k, "s": "x", "extra": 1 }, { "n": 2, "s": "y" }]
  loose(records, names)
  val parsed = Nums.fromJson([7, 8, k])
  match parsed
    is Error => print("bad")
    is Nums => print(toString(zip(parsed, parsed).map(([a, b]) => a + b).filter(n => n > 1).sum()))
)
"##;

#[test]
fn zip_chains_over_heap_elements_match_the_materialised_pairs() {
    assert_union_case(ZIP_HEAP, &[
        r#"["r00:w0", "r11:w1", "r22:w2"]"#,
        r#"[{"n": 0, "s": "r0"}, {"n": 1, "s": "r1"}, {"n": 2, "s": "r2"}]"#,
        r#"["w2"]"#,
        r#"[[0], [0, 1], [0, 1, 2]]"#,
        r#"8"#,
        r#"["1w0", "nullw1", "3w2"]"#,
        r#"["a0w0", "bqw1"]"#,
        r#"true"#,
        r#"["w1", {"n": 1, "s": "r1"}]"#,
        r#"[5, 7]"#,
        r#"r00:r0"#,
        r#"r11:r1"#,
        r#"r22:r2"#,
        r#"r33:r3"#,
        r#"2w04w16w2"#,
        r#"["r00:w0", "r11:w1", "r22:w2"]"#,
        r#"["w0w0", "w1w1", "w2w2"]"#,
        r#"[[0], [0, 1], [0, 1, 2]]"#,
        r#"["2a", "3b"]"#,
        r#"5"#,
        r#"no"#,
        r#"4"#,
        r#"30"#,
        r#"["r01:w1", "r12:w2", "r23:w3"]"#,
        r#"[{"n": 1, "s": "r0"}, {"n": 2, "s": "r1"}, {"n": 3, "s": "r2"}]"#,
        r#"["w2", "w3"]"#,
        r#"[[1], [1, 2], [1, 2, 3]]"#,
        r#"20"#,
        r#"["1w1", "nullw2", "3w3"]"#,
        r#"["a1w1", "bqw2"]"#,
        r#"true"#,
        r#"["w2", {"n": 2, "s": "r1"}]"#,
        r#"[5, 7]"#,
        r#"r01:r0"#,
        r#"r12:r1"#,
        r#"r23:r2"#,
        r#"r34:r3"#,
        r#"2w14w26w3"#,
        r#"["r01:w1", "r12:w2", "r23:w3"]"#,
        r#"["w1w1", "w2w2", "w3w3"]"#,
        r#"[[1], [1, 2], [1, 2, 3]]"#,
        r#"["2a", "3b"]"#,
        r#"6"#,
        r#"no"#,
        r#"6"#,
        r#"32"#,
    ]);
}

const ZIP_REVERSED: &str = r##"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, filter, for, some } from "std/iter"
import { zip, sum, push, reverse } from "std/array"

val run = (xs: Int32[], ys: Int32[], ss: String[], k: Int32): Null =>
  print(toString(zip(xs.reverse(), ys).map(([x, y]) => x * 100 + y).filter(v => v > k).sum()))
  print(toString(zip(ys.reverse(), xs.reverse()).map(([x, y]) => x * 100 + y).map(v => v + 1)))
  print(toString(zip(xs, xs.reverse()).some(([x, y]) => x == y)))
  print(toString(zip(ss.reverse(), ys.reverse()).map(([s, y]) => "${s}${y}").map(s => s)))
  print(toString(zip(xs.reverse().reverse(), ys).map(([x, y]) => x - y).sum()))
  print(toString(zip(xs.reverse(), xs.map(x => x + k)).map(([x, y]) => x - y).map(v => v)))
  val grow: Int32[] = [1, 2, 3]
  print(toString(zip(grow.reverse(), grow.map(x =>
    push(grow, x)
    return x
  )).map(([x, y]) => x * 10 + y).map(v => v)))
  var cur: Int32[] = [1, 2, 3]
  print(toString(zip(cur, cur.reverse()).map(([x, y]) =>
    cur = [9, 9]
    return x * 10 + y
  ).map(v => v)))
  print(toString(cur))
  var words: String[] = ["a", "b"]
  zip(words.reverse(), words).map(([a, b]) => "${a}${b}").for(s =>
    words = ["zz"]
    print(s)
  )
  return null

range(0, 2).for(k => run([1, 2, 3, 4], [5, 1, 7], ["a", "b", "c", "d"], k))
"##;

#[test]
fn zip_over_reversed_sides_and_reassigned_lists_matches() {
    assert_union_case(ZIP_REVERSED, &[
        r#"913"#,
        r#"[705, 104, 503]"#,
        r#"false"#,
        r#"["d7", "c1", "b5"]"#,
        r#"-7"#,
        r#"[3, 1, -1, -3]"#,
        r#"[31, 22, 13]"#,
        r#"[13, 22, 31]"#,
        r#"[9, 9]"#,
        r#"ba"#,
        r#"ab"#,
        r#"913"#,
        r#"[705, 104, 503]"#,
        r#"false"#,
        r#"["d7", "c1", "b5"]"#,
        r#"-7"#,
        r#"[2, 0, -2, -4]"#,
        r#"[31, 22, 13]"#,
        r#"[13, 22, 31]"#,
        r#"[9, 9]"#,
        r#"ba"#,
        r#"ab"#,
    ]);
}

#[test]
fn zip_feeding_any_chain_builds_no_pairs() {
    let ir = build_ir(r#"
import { print } from "std/io"
import { range, map, filter, reduce, some, every, find, for, zipWith } from "std/iter"
import { zip, sum, product, min, max, length, reverse } from "std/array"
import { join } from "std/string"
val summed = (xs: Int32[], ys: Int32[]): Int32 => zip(xs, ys).map(p => p[0] * p[1]).sum()
val multiplied = (xs: Int32[], ys: Int32[]): Int32 => zip(xs, ys).map(([x, y]) => x - y).product()
val least = (xs: Int32[], ys: Int32[]): Int32 | Null => zip(xs, ys).map(([x, y]) => x + y).min()
val counted = (xs: Int32[], ys: Int32[]): Int32 => zip(xs, ys).filter(([x, y]) => x < y).length()
val filtered = (xs: Int32[], ys: Int32[]): Int32 => zip(xs, ys).filter(([x, y]) => x < y).map(([x, y]) => x + y).sum()
val folded = (xs: Int32[], ys: Int32[]): Int32 => zip(xs, ys).filter(([x, y]) => x < y).reduce(0, (a, [x, y]) => a + x * y)
val any = (xs: Int32[], ys: Int32[]): Boolean => zip(xs, ys).some(([x, y]) => x > y)
val all = (xs: Int32[], ys: Int32[]): Boolean => zip(xs, ys).every(([x, y]) => x != y)
val found = (xs: Int32[], ys: Int32[]): Int32 | Null => zip(xs, ys).map(([x, y]) => x + y).find(v => v > 7)
val kept = (xs: Int32[], ys: Int32[]): Int32[] => zip(xs, ys).map(([x, y]) => x + y).filter(v => v > 2)
val withWith = (xs: Int32[], ys: Int32[]): Int32 => zipWith(xs, ys, (x, y) => x * 100 + y).sum()
val backwards = (xs: Int32[]): Int32 => zip(xs, xs.reverse()).map(([x, y]) => x * y).sum()
val joined = (xs: Int32[], ys: Int32[]): String => zip(xs, ys).map(([x, y]) => "${x}${y}").join(",")
val pairs = (xs: Int32[], ys: Int32[]): Int32 => zip(xs, ys).map(p => p).map(p => p[0]).sum()
val xs = range(0, 3).map(i => i)
print(summed(xs, xs))
print(multiplied(xs, xs))
print(least(xs, xs))
print(counted(xs, xs))
print(filtered(xs, xs))
print(folded(xs, xs))
print(any(xs, xs))
print(all(xs, xs))
print(found(xs, xs))
print(kept(xs, xs))
print(withWith(xs, xs))
print(backwards(xs))
print(joined(xs, xs))
print(pairs(xs, xs))
"#);
    for name in ["summed", "multiplied", "least", "counted", "filtered", "folded", "any", "all", "found", "kept", "withWith", "backwards", "joined"] {
        let f = ir_function(&ir, name);
        let built = ["zip$", "zipWith$", "reverse$"].iter().any(|c| f.contains(&format!("@\"{c}")));
        assert!(!built, "{name} builds a list it only reads:
{f}");
    }
    assert!(ir_function(&ir, "pairs").contains("@\"zip$"), "a pair that escapes must still be built");
}

#[test]
fn a_replaced_combinator_is_called_in_a_chain_over_zip() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let fixture = workspace_root().join(format!("target/lin_zip_mock_{id}.test.lin"));
    fs::write(&fixture, r#"import { expect, toBe, test, suite, run } from "std/test"
import { map, zipWith } from "std/iter"
import { zip, reverse, sum } from "std/array"

replace reverse = <T>(arr: T[]): T[] => arr
replace zipWith = <A, B, C>(a: A[] | Stream, b: B[], f: (A, B) => C): C[] => []

val xs: Int32[] = [1, 2, 3]

val s = suite("mocks win over the zip rewrite", [
  test("reverse", () => [expect(zip(xs, xs.reverse()).map(([x, y]) => x * y).sum()).toBe(14)]),
  test("zipWith", () => [expect(zipWith(xs, xs, (x, y) => x * 10 + y).sum()).toBe(0)])
])

run([s])
"#).unwrap();
    let out = lin_cmd()
        .args(["test", fixture.to_str().unwrap()])
        .current_dir(workspace_root())
        .output()
        .expect("failed to invoke lin test");
    let _ = fs::remove_file(&fixture);
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

const ZIP_ENDING_ARGS: &str = r##"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter, reduce, for } from "std/iter"
import { zip, push, length } from "std/array"

val go = (xs: Int32[], n: Int32, acc: Int32): Int32 =>
  if n == 0 then return acc
  return go(zip(xs, xs).map(([x, y]) => (x + y) % 3), n - 1, (acc + length(xs)) % 1000)

val grow = (xs: Int32[]): Int32 =>
  xs[0] = 100
  return 0

val seeded = (): String =>
  val xs: Int32[] = [1, 2, 3]
  val a = zip(xs, xs).reduce(grow(xs), (acc, [x, y]) => acc + x + y)
  val ys: Int32[] = [1, 2, 3]
  val b = zip(ys, ys).filter(([x, y]) => x > 1).reduce(grow(ys), (acc, [x, y]) => acc + x + y)
  val zs: Int32[] = [1, 2, 3]
  val c = zip(zs, zs).map(([x, y]) => x + y).reduce(grow(zs), (acc, v) => acc + v)
  return "${a} ${b} ${c} ${xs} ${ys} ${zs}"

print(toString(go([1, 2, 3], 3000000, 0)))
print(seeded())
"##;

#[test]
fn zip_keeps_tail_calls_and_builds_before_an_ending_argument_writes() {
    assert_union_case(ZIP_ENDING_ARGS, &[
        r#"0"#,
        r#"210 10 12 [100, 2, 3] [100, 2, 3] [100, 2, 3]"#,
    ]);
}

const ZIP_RECORDS: &str = r##"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, filter, reduce, for, some, find, zipWith } from "std/iter"
import { zip, sum, reverse, push, length } from "std/array"
import { fromJson } from "std/json"

type R = { "a": Int32, "s": String }
type S = { "a": Int32 }

val mk = (n: Int32): R[] => range(0, n).map((i: Int32): R => { "a": i, "s": "r${i}" })

val run = (k: Int32): Null =>
  val xs = mk(4)
  val ys = mk(3)
  zip(xs, ys).for(([x, y]) => x["a"] = x["a"] + 10)
  print(toString(xs))
  print(toString(zip(xs, ys).map(([x, y]) =>
    x["a"] = x["a"] + 100
    y["s"] = "${y["s"]}!"
    return x["a"]
  ).sum()))
  print("${xs} ${ys}")
  print(toString(zip(xs, xs).map(([x, y]) =>
    x["a"] = x["a"] + 1
    return y["a"]
  )))
  print(toString(zip(xs, ys).filter(([x, y]) => x["a"] > k).map(([x, y]) => y)))
  val kept = zip(xs, ys).map(([x, y]) => x)
  kept[0]["a"] = 999
  print("${kept} ${xs}")
  print(toString(zip(xs, ys).find(([x, y]) => y["a"] == 1)))
  print(toString(zip(xs, ys.reverse()).map(p => p[1]["s"]).map(s => s)))
  print(toString(zipWith(xs, ys, (x, y) => x["a"] + y["a"]).sum()))
  print(toString(zip(xs, ys).map(p => p[0]["a"] + k).filter(v => v > 1).length()))
  val wide: S[] = [...xs]
  zip(wide, xs).for(([w, x]) => w["a"] = w["a"] + x["a"])
  print("${toString(zip(wide, wide).map(([p, q]) => p["a"] + q["a"]).sum())} ${wide} ${xs}")
  val loose: AnyVal = [{ "a": k, "s": "j", "more": 1 }]
  match R[].fromJson(loose)
    is Error => print("bad")
    else => print("?")
  return null

range(0, 2).for(k => run(k))
"##;

#[test]
fn zip_over_record_lists_shares_the_records_with_the_callbacks() {
    assert_union_case(ZIP_RECORDS, &[
        r#"[{"a": 10, "s": "r0"}, {"a": 11, "s": "r1"}, {"a": 12, "s": "r2"}, {"a": 3, "s": "r3"}]"#,
        r#"333"#,
        r#"[{"a": 110, "s": "r0"}, {"a": 111, "s": "r1"}, {"a": 112, "s": "r2"}, {"a": 3, "s": "r3"}] [{"a": 0, "s": "r0!"}, {"a": 1, "s": "r1!"}, {"a": 2, "s": "r2!"}]"#,
        r#"[111, 112, 113, 4]"#,
        r#"[{"a": 0, "s": "r0!"}, {"a": 1, "s": "r1!"}, {"a": 2, "s": "r2!"}]"#,
        r#"[{"a": 999, "s": "r0"}, {"a": 112, "s": "r1"}, {"a": 113, "s": "r2"}] [{"a": 999, "s": "r0"}, {"a": 112, "s": "r1"}, {"a": 113, "s": "r2"}, {"a": 4, "s": "r3"}]"#,
        r#"[{"a": 112, "s": "r1"}, {"a": 1, "s": "r1!"}]"#,
        r#"["r2!", "r1!", "r0!"]"#,
        r#"1227"#,
        r#"3"#,
        r#"4912 [{"a": 1998}, {"a": 224}, {"a": 226}, {"a": 8}] [{"a": 999, "s": "r0"}, {"a": 112, "s": "r1"}, {"a": 113, "s": "r2"}, {"a": 4, "s": "r3"}]"#,
        r#"?"#,
        r#"[{"a": 10, "s": "r0"}, {"a": 11, "s": "r1"}, {"a": 12, "s": "r2"}, {"a": 3, "s": "r3"}]"#,
        r#"333"#,
        r#"[{"a": 110, "s": "r0"}, {"a": 111, "s": "r1"}, {"a": 112, "s": "r2"}, {"a": 3, "s": "r3"}] [{"a": 0, "s": "r0!"}, {"a": 1, "s": "r1!"}, {"a": 2, "s": "r2!"}]"#,
        r#"[111, 112, 113, 4]"#,
        r#"[{"a": 0, "s": "r0!"}, {"a": 1, "s": "r1!"}, {"a": 2, "s": "r2!"}]"#,
        r#"[{"a": 999, "s": "r0"}, {"a": 112, "s": "r1"}, {"a": 113, "s": "r2"}] [{"a": 999, "s": "r0"}, {"a": 112, "s": "r1"}, {"a": 113, "s": "r2"}, {"a": 4, "s": "r3"}]"#,
        r#"[{"a": 112, "s": "r1"}, {"a": 1, "s": "r1!"}]"#,
        r#"["r2!", "r1!", "r0!"]"#,
        r#"1227"#,
        r#"3"#,
        r#"4912 [{"a": 1998}, {"a": 224}, {"a": 226}, {"a": 8}] [{"a": 999, "s": "r0"}, {"a": 112, "s": "r1"}, {"a": 113, "s": "r2"}, {"a": 4, "s": "r3"}]"#,
        r#"?"#,
    ]);
}

#[test]
fn zip_over_record_lists_builds_no_pairs() {
    let ir = build_ir(r#"
import { print } from "std/io"
import { range, map, filter, for } from "std/iter"
import { zip, sum } from "std/array"
type R = { "a": Int32 }
val chained = (xs: R[], ys: R[]): Int32 => zip(xs, ys).map(p => p[1]["a"]).sum()
val lone = (xs: R[], ys: R[]): Int32[] => zip(xs, ys).map(p => p[1]["a"])
val filtered = (xs: R[], ys: R[]): Int32 => zip(xs, ys).filter(([a, b]) => a["a"] > 0).map(([a, b]) => b["a"]).sum()
val walked = (xs: R[], ys: R[]): Null => zip(xs, ys).for(([a, b]) => print(a["a"] + b["a"]))
val xs: R[] = range(0, 3).map((i: Int32): R => { "a": i })
print(chained(xs, xs))
print(lone(xs, xs))
print(filtered(xs, xs))
walked(xs, xs)
"#);
    for name in ["chained", "lone", "filtered", "walked"] {
        let f = ir_function(&ir, name);
        assert!(!f.contains("@std_array_zip") && !f.contains("@\"zip$"), "{name} builds the pairs:\n{f}");
    }
}

const ZIP_NESTED_CLOSURES: &str = r##"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter, reduce, range, some } from "std/iter"
import { zip, sum } from "std/array"
import { async, await } from "std/async"

type R = { "a": Int32, "s": String }

val a = [1, 2, 3, 4]
val b = [10, 20, 30]
val xs = [5, 6]

val rs: R[] = [{ "a": 1, "s": "x" }, { "a": 2, "s": "y" }]
val ws = ["u", "v", "w"]

val inside = (l: Int32[], r: Int32[]): Int32 => zip(l, r).map(p => zip(l, r).map(q => q[0] * p[1]).sum()).sum()

print(toString(zip(a, b).map(p => xs.map(q => q + p[1]).sum()).sum()))
print(toString(zip(a, b).map(p => xs.map(q => q + p[1]).sum())))
print(toString(zip(a, b).map(p => zip(a, b).map(q => q[0] * p[1]).sum()).sum()))
val fs = zip(a, b).map(p => () => p[0] + p[1])
print(toString(fs.map(f => f()).sum()))
print(toString(zip(a, b).filter(p => xs.some(q => q + p[0] == 7)).map(p => p[1]).sum()))
print(toString(zip(a, b).map(p =>
  val h = (z: Int32): Int32 => if z > 100 then z else h(z + p[0])
  return h(p[1])
).sum()))
print(toString(zip(a, b).map(p => a.reduce(0, (t, q) => t + xs.map(z => z * p[0] + q).sum())).sum()))
print(toString(inside(a, b)))
print(toString(zip(a, b).map(([x, y]) => xs.map(q => xs.map(r => q + r + x + y).sum()).sum())))
print(toString(zip(a, b).map(p => await(async(() => p[0] * p[1])))))

print(toString(zip(rs, ws).map(p => xs.map(q => "${p[0]["s"]}${p[1]}${q}"))))
val later = zip(rs, rs).map(p => () => "${p[0]["s"]}${p[1]["a"]}")
print(toString(later.map(f => f())))
print(toString(zip(rs, ws).map(([r, w]) => zip(rs, ws).map(q => "${q[0]["s"]}${r["s"]}${w}"))))
print(toString(zip(ws, rs).filter(p => xs.some(q => q > p[1]["a"])).map(p => p[0])))
print(toString(zip(rs, rs).map(p => await(async(() => "${p[0]["s"]}${p[1]["s"]}")))))
"##;

#[test]
fn a_function_nested_in_a_zip_callback_captures_the_pair_components() {
    assert_union_case(ZIP_NESTED_CLOSURES, &[
        r#"153"#,
        r#"[31, 51, 71]"#,
        r#"360"#,
        r#"66"#,
        r#"30"#,
        r#"305"#,
        r#"324"#,
        r#"360"#,
        r#"[88, 132, 176]"#,
        r#"[10, 40, 90]"#,
        r#"[["xu5", "xu6"], ["yv5", "yv6"]]"#,
        r#"["x1", "y2"]"#,
        r#"[["xxu", "yxu"], ["xyv", "yyv"]]"#,
        r#"["u", "v"]"#,
        r#"["xx", "yy"]"#,
    ]);
}
