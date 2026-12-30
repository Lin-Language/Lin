//! A value read through `frozen(...)` answers every read as it does unfrozen. Freezing repacks
//! record lists and sum lists, so a read that assumes the layout the type usually has is wrong there.

use super::*;

/// One kind of list element: its declarations, the element at index `i`, and an `Int32` read of
/// an element `x`.
struct Kind {
    name: &'static str,
    decls: &'static str,
    element: &'static str,
    item: &'static str,
    key: &'static str,
}

const KINDS: &[Kind] = &[
    Kind {
        name: "record",
        decls: r#"type E = { "n": Int32, "s": String, "b": Boolean }"#,
        element: "E",
        item: r#"{ "n": i, "s": "v${i}", "b": i % 2 == 0 }"#,
        key: r#"x["n"]"#,
    },
    Kind {
        name: "record holding a record list",
        decls: "type Call = { \"at\": Int32, \"up\": Boolean }\ntype E = { \"id\": String, \"calls\": Call[] }",
        element: "E",
        item: r#"{ "id": "t${i}", "calls": range(0, i + 1).map(j => { "at": j, "up": j % 2 == 0 }) }"#,
        key: r#"length(x["calls"].filter(c => c["up"])) + x["calls"].reduce(0, (a, c) => a + c["at"])"#,
    },
    Kind {
        name: "record holding a record",
        decls: "type In = { \"v\": Int32, \"w\": String }\ntype E = { \"in\": In, \"n\": Int32 }",
        element: "E",
        item: r#"{ "in": { "v": i * 3, "w": "w${i}" }, "n": i }"#,
        key: r#"x["in"]["v"]"#,
    },
    Kind {
        name: "record with a map, a nullable and a union field",
        decls: r#"type E = { "m": { String: Int32 }, "o": String | Null, "u": Int32 | String }"#,
        element: "E",
        item: r#"{ "m": { "a": i }, "o": if i % 2 == 0 then "o${i}" else null, "u": if i % 2 == 0 then i else "u" }"#,
        key: r#"(x["m"]["a"] ?? 0)"#,
    },
    Kind { name: "map", decls: "type E = { String: Int32 }", element: "E", item: r#"{ "a": i, "b": i * 2 }"#, key: r#"(x["a"] ?? 0)"# },
    Kind {
        name: "sum",
        decls: r#"type E = { "kind": "ci", "r": Int32 } | { "kind": "sq", "s": Int32, "t": String }"#,
        element: "E",
        item: r#"if i % 2 == 0 then { "kind": "ci", "r": i } else { "kind": "sq", "s": i, "t": "q${i}" }"#,
        key: r#"(if x["kind"] == "ci" then 1 else 2)"#,
    },
    Kind {
        name: "nullable record",
        decls: "type R = { \"n\": Int32, \"s\": String }\ntype E = R | Null",
        element: "E",
        item: r#"if i % 2 == 0 then { "n": i, "s": "s${i}" } else null"#,
        key: "(if x == null then 7 else x[\"n\"])",
    },
    Kind { name: "string", decls: "", element: "String", item: r#""s${i}""#, key: "length(x)" },
    Kind { name: "tuple", decls: "type E = [Int32, String]", element: "E", item: r#"[i, "p${i}"]"#, key: "x[0]" },
    Kind { name: "list of numbers", decls: "", element: "Int32[]", item: "range(0, i + 1).map(j => j)", key: "length(x)" },
    Kind {
        name: "list of records",
        decls: r#"type R = { "n": Int32, "s": String }"#,
        element: "R[]",
        item: r#"range(0, i + 1).map(j => { "n": j, "s": "r${j}" })"#,
        key: "length(x.filter(r => r[\"n\"] % 2 == 0))",
    },
    Kind {
        name: "map of record lists",
        decls: r#"type R = { "n": Int32 }"#,
        element: "{ String: R[] }",
        item: r#"{ "k": range(0, i + 1).map(j => { "n": j }) }"#,
        key: r#"length(x["k"] ?? [])"#,
    },
    Kind { name: "number", decls: "", element: "Int32", item: "i * 2", key: "x" },
    Kind { name: "float", decls: "", element: "Float64", item: "i.toFloat64()", key: "x.toInt32()" },
    Kind { name: "boolean", decls: "", element: "Boolean", item: "i % 2 == 0", key: "(if x then 1 else 0)" },
];

/// Every read of `xs`, one printed line each.
const READS: &str = r#"
val reads = (xs: E_T[]): Null =>
  print(length(xs))
  xs.for(x => print("${x} ${KEY}"))
  print(xs.map(x => x))
  print(xs.map(x => KEY))
  print(xs.filter(x => KEY % 2 == 0))
  print(xs.filter((x, i) => i > 1))
  print(xs.reduce(0, (acc, x) => acc + KEY))
  print(xs.reduce(xs[0], (best, x) => if KEY > 1 then x else best))
  print(xs.some(x => KEY == 2))
  print(xs.every(x => KEY >= 0))
  print(xs.find(x => KEY == 2))
  print(xs.findIndex((x, i) => KEY == 2))
  print(xs.flatMap(x => [x, x]))
  print(xs.map(x => x).filter(x => KEY > 0).map(x => x))
  print(xs.sortBy(x => 0 - KEY))
  print(xs.minBy(x => KEY))
  print(xs.maxBy(x => KEY))
  print(xs.groupBy(x => "${KEY}"))
  print(xs.countBy(x => "${KEY}"))
  print(xs.partition((x, i) => KEY % 2 == 0))
  print(xs.takeWhile((x, i) => i < 3))
  print(xs.slice(1, 3))
  print(xs.take(2))
  print(xs.drop(2))
  print(xs.reverse())
  print(xs.sliding(2))
  print(xs.chunk(2))
  print(xs.zip(xs))
  print(xs.unique())
  print(xs[0])
  print(xs[length(xs) - 1])
  print(xs.at(-1))
  print(xs.at(99))
  val kept: E_T[] = []
  xs.for(x => kept.push(x))
  print(kept)
  range(0, length(xs)).for(j => print(xs[j]))
  print([...xs, ...xs])
  print(xs == xs.slice(0, length(xs)))
  print(xs == xs.map(x => x))
  print("${xs}")
  print(toJson(xs))
"#;

const IMPORTS: &str = r#"import { print } from "std/io"
import { for, map, filter, reduce, some, every, find, flatMap, take, drop, takeWhile, sliding, range } from "std/iter"
import { length, push, slice, reverse, sortBy, minBy, maxBy, groupBy, countBy, partition, zip, unique, chunk, at, findIndex } from "std/array"
import { toJson } from "std/json"
import { toFloat64, toInt32 } from "std/number"
import { frozen, async, await, worker, request, close } from "std/async"
"#;

fn program(kind: &Kind, run: &str) -> String {
    let reads = READS.replace("E_T", kind.element).replace("KEY", kind.key);
    format!(
        "{IMPORTS}{decls}\nval make = (i: Int32): {element} => {item}\nval data: {element}[] = range(0, 5).map(i => make(i))\n{reads}\n{run}\n",
        decls = kind.decls,
        element = kind.element,
        item = kind.item,
    )
}

/// Run `run`, which prints the same reads `copies` times, the first of the value unfrozen.
fn assert_copies_agree(kind: &Kind, run_src: &str, copies: usize) {
    let out = run(&program(kind, run_src));
    assert_eq!(out.len() % copies, 0, "{}: {out:#?}", kind.name);
    let reference = &out[..out.len() / copies];
    for copy in out.chunks(reference.len()) {
        assert_eq!(copy, reference, "{}", kind.name);
    }
}

#[test]
fn test_every_read_of_a_frozen_list_matches_the_unfrozen_one() {
    for kind in KINDS {
        assert_copies_agree(kind, "reads(data)\nreads(frozen(data))", 2);
    }
}

#[test]
fn test_reads_of_a_list_held_by_a_frozen_value_match() {
    for kind in KINDS {
        let run_src = format!(
            "type H = {{ \"l\": {el}[], \"ls\": {el}[][] }}\nval held: H = {{ \"l\": data, \"ls\": [data] }}\nreads(data)\nval h = frozen(held)\nreads(h[\"l\"])\nreads(h[\"ls\"][0])\nreads(data)",
            el = kind.element
        );
        assert_copies_agree(kind, &run_src, 4);
    }
}

#[test]
fn test_reads_of_a_frozen_list_on_other_threads_match() {
    for kind in KINDS {
        let run_src = r#"reads(data)
val shared = frozen(data)
val done = async(() => reads(shared))
val d = await(done)
val w = worker((n: Int32): Int32 =>
  reads(shared)
  return n
, () => null)
val r = w.request(1)
close(w)"#;
        assert_copies_agree(kind, run_src, 3);
    }
}

#[test]
fn test_a_loop_over_a_record_list_taken_out_of_a_frozen_list_reads_it() {
    let out = run(r#"import { print } from "std/io"
import { map, filter, reduce, range } from "std/iter"
import { length } from "std/array"
import { frozen } from "std/async"

type Call = { "at": Int32, "up": Boolean }
type Trip = { "id": String, "calls": Call[] }

val all: Trip[] = range(0, 2).map(t => { "id": "t${t}", "calls": range(0, 3).map(c => { "at": c, "up": c != 1 }) })

val pickUps = (trips: Trip[], trip: Int32) =>
  val calls = trips[trip]["calls"]
  return length(calls.filter(call => call["up"]))

val summed = (calls: Call[]) =>
  val before = calls.reduce(0, (acc, call) => acc + call["at"])
  val first = calls[0]["at"]
  return "${before} ${first} ${calls[2]["at"]}"

print(pickUps(all, 1))
val shared = frozen(all)
print(pickUps(shared, 1))
print(summed(all[1]["calls"]))
print(summed(shared[1]["calls"]))
"#);
    assert_eq!(out, ["2", "2", "3 0 2", "3 0 2"]);
}

#[test]
fn test_number_lists_windows_shared_values_and_thread_results_read_frozen_data() {
    let out = run(r#"import { print } from "std/io"
import { map, filter, reduce, range, flatMap } from "std/iter"
import { length, sum, min, max, sortBy, slice, findIndex } from "std/array"
import { frozen, shared, get, async, await, worker, request, close } from "std/async"

type R = { "n": Int32, "s": String }
type H = { "ns": Int32[], "fs": Float64[], "rs": R[] }

val held: H = { "ns": [3, 1, 2, 5], "fs": [1.5, 0.5], "rs": range(0, 4).map(i => { "n": i, "s": "r${i}" }) }

val reads = (h: H): Null =>
  val ns = h["ns"]
  val rs = h["rs"]
  print("${ns.sum()} ${ns.min()} ${ns.max()} ${h["fs"].sum()}")
  print(ns.sortBy(x => x))
  print(ns.slice(1, 3))
  print(ns.findIndex((x, i) => x == 2))
  print(range(0, length(ns) - 1).map(i => ns[i] + ns[i + 1]))
  print(range(0, length(rs) - 1).map(i => rs[i]["n"] + rs[i + 1]["n"]))
  print(rs.slice(1, 3).map(r => r["s"]))
  print(rs.flatMap(r => [r["n"], r["n"]]).sum())
  print(rs.map(r => r["n"]).max())

reads(held)
val cold = frozen(held)
reads(cold)
val cell = shared(held)
reads(cell.get())
val later = async(() => cold)
val done = await(later)
if done is H then reads(done) else print("failed")
val w = worker((n: Int32): H => cold, () => null)
val reply = w.request(1)
if reply is H then reads(reply) else print("failed")
close(w)
"#);
    assert_eq!(out.len(), 45, "{out:#?}");
    for copy in out.chunks(9) {
        assert_eq!(copy, &out[..9]);
    }
}

#[test]
fn test_a_record_list_narrowed_from_any_val_is_read_as_records() {
    let out = run(r#"import { print } from "std/io"
import { map, filter, reduce, range } from "std/iter"
import { length, push } from "std/array"

type R = { "n": Int32 }

val summed = (rs: R[]) => rs.reduce(0, (acc, r) => acc + r["n"])
val kept = (rs: R[]) => length(rs.filter(r => r["n"] > 1))

val loose: AnyVal[] = []
range(0, 4).map(i => loose.push({ "n": i }))
val held: AnyVal = loose
if held is R[] then
  print(summed(held))
  print(kept(held))
  print(held.map(r => r["n"]))
else
  print("not records")
"#);
    assert_eq!(out, ["6", "2", "[0, 1, 2, 3]"]);
}

const WRITE_PRELUDE: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, for, filter, reduce } from "std/iter"
import { frozen, async, await, parallel, worker, request, close } from "std/async"
import { push, pop, set, insertAt, removeAt, slice, sort, reverse } from "std/array"
import { deepClone, merge } from "std/object"
import { shuffleInPlace, seed } from "std/random"
type P = { "x": Int32, "s": String }
type F = { "x": Int32 }
type A = { "kind": "a", "v": Int32 }
type B = { "kind": "b", "w": String }
"#;

const FROZEN_WRITE: &str = "cannot write to a frozen value";

/// For each `(type, value, write to v)`: the write fails on another thread and then on this one. It
/// is under a condition, so that only the runtime can find it.
fn assert_writes_fault(cases: &[(&str, &str, &str)]) {
    assert_writes_fault_with("", cases);
}

/// [`assert_writes_fault`] for writes that need `imports` of their own.
fn assert_writes_fault_with(imports: &str, cases: &[(&str, &str, &str)]) {
    for (ty, value, write) in cases {
        let source = format!(
            r#"{WRITE_PRELUDE}{imports}
val write = (v: {ty}, go: Boolean): Null =>
  if go then
    {write}
val main = (): Null =>
  val f: {ty} = frozen({value})
  val before = toString(f)
  print(toString(await(async(() => write(f, true)))))
  print(if toString(f) == before then "unchanged" else "CHANGED")
  write(f, true)
  print("WRITTEN")
main()
"#
        );
        let bin = compiled_ok(lin_cmd(), &source);
        let out = Command::new(&bin).output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{ty} {write}: {stdout}");
        assert!(stderr.contains(FROZEN_WRITE), "{ty} {write}: {stderr}");
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 2, "{ty} {write}: {stdout}");
        assert!(lines[0].contains(FROZEN_WRITE), "{ty} {write}: {stdout}");
        assert_eq!(lines[1], "unchanged", "{ty} {write}: {stdout}");
    }
}

#[test]
fn test_every_write_to_a_frozen_list_faults() {
    assert_writes_fault(&[
        ("Int32[]", "[1, 2, 3]", "v[0] = 9"),
        ("Int32[]", "[1, 2, 3]", "set(v, 1, 9)"),
        ("Int32[]", "[1, 2, 3]", "push(v, 9)"),
        ("Int32[]", "[1, 2, 3]", "print(toString(pop(v)))"),
        ("Int32[]", "[1, 2, 3]", "print(toString(removeAt(v, 0)))"),
        ("Int32[]", "[1, 2, 3]", "insertAt(v, 1, 9)"),
        ("Int32[]", "[1, 2, 3]", "print(toString(shuffleInPlace(seed(1), v)))"),
        ("String[]", r#"["a", "b"]"#, r#"v[0] = "z""#),
        ("String[]", r#"["a", "b"]"#, r#"push(v, "z")"#),
        ("P[]", r#"[{ "x": 1, "s": "a" }]"#, r#"v[0] = { "x": 2, "s": "b" }"#),
        ("P[]", r#"[{ "x": 1, "s": "a" }]"#, r#"push(v, { "x": 2, "s": "b" })"#),
        ("P[]", r#"[{ "x": 1, "s": "a" }]"#, r#"v[0]["s"] = "b""#),
        ("P[]", r#"range(0, 3).map(i => { "x": i, "s": "n${i}" })"#, r#"v.for(p => p["s"] = "z")"#),
        ("Int32[][]", "[[1], [2]]", "v[1][0] = 9"),
        ("Int32[][]", "[[1], [2]]", "push(v[1], 9)"),
        ("[Int32, String]", r#"[1, "a"]"#, "v[0] = 9"),
        ("AnyVal", "[1, 2, 3]", "v[0] = 9"),
        ("(A | B)[]", r#"[{ "kind": "a", "v": 1 }]"#, "val e = v[0]\n    if e[\"kind\"] == \"a\" then e[\"v\"] = 2"),
    ]);
}

#[test]
fn test_every_write_to_a_frozen_map_faults() {
    assert_writes_fault(&[
        ("{ String: Int32 }", r#"{ "a": 1 }"#, r#"v["a"] = 2"#),
        ("{ String: Int32 }", r#"{ "a": 1 }"#, r#"v["b"] = 2"#),
        ("{ String: String }", r#"{ "a": "x" }"#, r#"v["a"] = "${v["a"]}y""#),
        ("{ String: P }", r#"{ "k": { "x": 1, "s": "a" } }"#, "val e = v[\"k\"]\n    if e != null then e[\"s\"] = \"b\""),
        ("{ String: Int32[] }", r#"{ "k": [1] }"#, "val e = v[\"k\"]\n    if e != null then push(e, 2)"),
        ("{ String: Int32 }[]", r#"[{ "a": 1 }]"#, r#"v[0]["b"] = 2"#),
        ("{ Int32: Int32 }", "{ 1: 1 }", "v[1] = 2"),
        ("{ Int32: Int32 }", "{ 1: 1 }", "v[2] = 2"),
        ("{ Int32: String }", r#"{ 1: "a" }"#, r#"v[1] = "${v[1]}y""#),
        ("AnyVal", r#"{ "a": 1 }"#, r#"v["b"] = 2"#),
    ]);
}

#[test]
fn test_every_write_to_a_frozen_record_faults() {
    assert_writes_fault(&[
        ("P", r#"{ "x": 1, "s": "a" }"#, r#"v["s"] = "b""#),
        ("{ \"in\": P, \"l\": Int32[] }", r#"{ "in": { "x": 1, "s": "a" }, "l": [1] }"#, r#"v["in"]["s"] = "b""#),
        ("{ \"in\": P, \"l\": Int32[] }", r#"{ "in": { "x": 1, "s": "a" }, "l": [1] }"#, r#"push(v["l"], 2)"#),
        ("A | B", r#"{ "kind": "a", "v": 1 }"#, "if v[\"kind\"] == \"a\" then v[\"v\"] = 2"),
        ("F", r#"{ "x": 1 }"#, "val w: AnyVal = v\n    w[\"x\"] = 2"),
        ("P", r#"{ "x": 1, "s": "a" }"#, r#"v["x"] = 2"#),
        ("{ \"b\": Boolean }", r#"{ "b": true }"#, r#"v["b"] = false"#),
        ("P[]", r#"[{ "x": 1, "s": "a" }]"#, r#"v[0]["x"] = 2"#),
        ("Boolean[]", "[true, false]", "v[0] = false"),
        ("Boolean[][]", "[[true]]", "v[0][0] = false"),
    ]);
}

#[test]
fn test_a_write_to_a_value_that_is_certainly_frozen_is_a_compile_error() {
    let cases = [
        "val f = frozen([1, 2])\nf[0] = 3\n",
        "val f = frozen([1, 2])\npush(f, 3)\n",
        "val main = (): Null =>\n  val f = frozen([1, 2])\n  f.push(3)\nmain()\n",
        "val f = frozen([1, 2])\nprint(toString(pop(f)))\n",
        "val f = frozen([1, 2])\nprint(toString(removeAt(f, 0)))\n",
        "val f = frozen([1, 2])\ninsertAt(f, 0, 5)\n",
        "val f = frozen([1, 2])\nset(f, 0, 5)\n",
        "val f = frozen({ \"x\": 1 })\nf[\"x\"] = 3\n",
        "val f: { String: Int32 } = frozen({ \"a\": 1 })\nf[\"b\"] = 3\n",
        "val f = frozen([1, 2])\nval g = f\nval h = g\nh[0] = 3\n",
        "val f = frozen({ \"l\": [1, 2] })\nf[\"l\"].push(3)\n",
        "val f = frozen([[1, 2]])\nval row = f[0]\nrow[0] = 3\n",
        "val { l } = frozen({ \"l\": [1] })\nl[0] = 2\n",
        "val w = (a: Int32[]): Null => a[0] = 3\nval f = frozen([1, 2])\nw(f)\n",
        "val w = (a: Int32[]): Null => push(a, 3)\nval v = (b: Int32[]): Null =>\n  val c = b\n  w(c)\nval f = frozen([1, 2])\nv(f)\n",
        "val make = (): Int32[] => frozen([1, 2])\nval f = make()\nf[0] = 3\n",
        "val make = (b: Boolean): Int32[] =>\n  if b then return frozen([1])\n  return frozen([2])\nval f = make(true)\nf[0] = 3\n",
        "val main = (): Null =>\n  val a = [1, 2]\n  val f = frozen(a)\n  a[0] = 3\n  print(toString(f))\nmain()\n",
        "val main = (): Null =>\n  val f = frozen([1, 2])\n  print(toString(await(async((): Null => f[0] = 3))))\nmain()\n",
        "val f = frozen([1, 2])\nval main = (): Null =>\n  f[0] = 3\nmain()\n",
    ];
    for case in cases {
        let out = run_expect_err(&format!("{WRITE_PRELUDE}{case}"));
        assert!(out.contains("it is frozen"), "{case}: {out}");
    }
}

#[test]
fn test_a_write_to_a_value_that_is_only_perhaps_frozen_compiles() {
    let cases: [(&str, &[&str]); 9] = [
        ("val make = (b: Boolean): Int32[] => if b then frozen([1]) else [2]\nval f = make(false)\nf[0] = 3\nprint(toString(f))\n", &["[3]"]),
        ("val main = (): Null =>\n  var f = frozen([1])\n  f = [2]\n  f[0] = 3\n  print(toString(f))\nmain()\n", &["[3]"]),
        ("val w = (a: Int32[], go: Boolean): Null => if go then a[0] = 3\nval f = frozen([1, 2])\nw(f, false)\nprint(toString(f))\n", &["[1, 2]"]),
        ("val w = (a: Int32[], go: Boolean): Null =>\n  if !go then return null\n  a[0] = 3\nval f = frozen([1, 2])\nw(f, false)\nprint(toString(f))\n", &["[1, 2]"]),
        ("val w = (a: Int32[], n: Int32): Null => range(0, n).for(i => a[i] = 0)\nval f = frozen([1, 2])\nw(f, 0)\nprint(toString(f))\n", &["[1, 2]"]),
        ("val main = (): Null =>\n  val a = [1, 2]\n  a[0] = 3\n  val f = frozen(a)\n  print(toString(f))\nmain()\n", &["[3, 2]"]),
        ("val main = (): Null =>\n  val a = [1, 2]\n  val f = if a[0] == 5 then frozen(a) else []\n  a[0] = 3\n  print(toString(a))\nmain()\n", &["[3, 2]"]),
        ("val w = (a: Int32[], b: Int32[]): Null => b[0] = a[0]\nval f = frozen([1, 2])\nval g = [0]\nw(f, g)\nprint(toString(g))\n", &["[1]"]),
        ("val f = frozen([1, 2])\nval c = [...f]\nc.push(3)\nval s = slice(f, 0, 1)\ns[0] = 9\nprint(toString(c))\nprint(toString(s))\n", &["[1, 2, 3]", "[9]"]),
    ];
    for (case, expected) in cases {
        assert_eq!(run(&format!("{WRITE_PRELUDE}{case}")), expected, "{case}");
    }
}

#[test]
fn test_values_never_frozen_and_copies_of_frozen_ones_can_be_written() {
    let source = r#"val consts: Int32[] = [1, 2, 3]
val crec: P = { "x": 1, "s": "c" }
val cmap: { String: Int32 } = { "a": 1 }
val f1 = frozen([1, 2, 3])
val f2 = frozen({ "x": 1, "s": "f" })
val f3: { String: P } = frozen({ "k": { "x": 1, "s": "f" } })
val f4: P[] = frozen(range(0, 3).map((i): P => { "x": i, "s": "n${toString(i)}" }))
val f5: A | B = frozen({ "kind": "a", "v": 1 })
val lit = (): Int32[] => [1, 2, 3]
val litRecord = (): P => { "x": 1, "s": "lit" }
val main = (): Null =>
  consts[0] = 9
  push(consts, 4)
  crec["x"] = 7
  cmap["b"] = 2
  val a = lit()
  a[0] = 5
  val kept = frozen(lit())
  val b = lit()
  b[0] = 8
  val r = litRecord()
  val keptRecord = frozen(litRecord())
  r["s"] = "w"
  print("${consts} ${crec} ${cmap} ${a} ${kept} ${b} ${r} ${keptRecord}")
  val c = [...f1]
  push(c, 4)
  val d = deepClone(f2)
  d["x"] = 2
  val e = { ...f2 }
  e["s"] = "e"
  val g = deepClone(f3)
  g["z"] = { "x": 2, "s": "z" }
  val h = [...f4]
  h[0] = { "x": 9, "s": "h" }
  val i = deepClone(f4)
  push(i, { "x": 44, "s": "n3" })
  i[1]["x"] = 11
  i[2] = { "x": 12, "s": "m" }
  val j = merge(f3, { "q": { "x": 3, "s": "q" } })
  j["r"] = { "x": 4, "s": "r" }
  val k = deepClone(f5)
  if k["kind"] == "a" then k["v"] = 9
  val narrower: F = f2
  narrower["x"] = 7
  print("${c} ${d} ${e} ${g}")
  print("${h} ${i} ${j["r"]} ${k} ${narrower}")
  print("${f1} ${f2} ${f3} ${f4[1]} ${f5}")
  print("${f4 == f4} ${f2 == d} ${f4.filter(p => p["x"] > 0)} ${f4.reduce(0, (acc, p) => acc + p["x"])}")
  print("${sort(f1, (x1, x2) => x2 - x1)} ${reverse(f1)}")
  print(toString(await(async(() => "${f1} ${f2} ${f5}"))))
main()
"#;
    assert_eq!(run(&format!("{WRITE_PRELUDE}{source}")), [
        r#"[9, 2, 3, 4] {"x": 7, "s": "c"} {"a": 1, "b": 2} [5, 2, 3] [1, 2, 3] [8, 2, 3] {"x": 1, "s": "w"} {"x": 1, "s": "lit"}"#,
        r#"[1, 2, 3, 4] {"x": 2, "s": "f"} {"x": 1, "s": "e"} {"k": {"x": 1, "s": "f"}, "z": {"x": 2, "s": "z"}}"#,
        r#"[{"x": 9, "s": "h"}, {"x": 1, "s": "n1"}, {"x": 2, "s": "n2"}] [{"x": 0, "s": "n0"}, {"x": 11, "s": "n1"}, {"x": 12, "s": "m"}, {"x": 44, "s": "n3"}] {"x": 4, "s": "r"} {"kind": "a", "v": 9} {"x": 7}"#,
        r#"[1, 2, 3] {"x": 1, "s": "f"} {"k": {"x": 1, "s": "f"}} {"x": 1, "s": "n1"} {"kind": "a", "v": 1}"#,
        r#"true false [{"x": 1, "s": "n1"}, {"x": 2, "s": "n2"}] 3"#,
        "[3, 2, 1] [3, 2, 1]",
        r#"[1, 2, 3] {"x": 1, "s": "f"} {"kind": "a", "v": 1}"#,
    ]);
}

/// A thread writing to a frozen value faults; had it been given a copy, the write would succeed.
#[test]
fn test_every_way_to_a_thread_shares_a_frozen_value() {
    let source = r#"type R = { "p": P, "u": A | B, "fl": F }
val poke = (r: P, go: Boolean): Null => if go then r["s"] = "z"
val pokeF = (r: F, go: Boolean): Null => if go then
  val w: AnyVal = r
  w["x"] = 50
val pokeU = (u: A | B, go: Boolean): Null => if go then
  if u["kind"] == "a" then u["v"] = 50
val show = (e: AnyVal): Null => print(if e is Error then "shared" else "COPIED")
val main = (): Null =>
  val p = frozen({ "x": 1, "s": "a" })
  val fl = frozen({ "x": 1 })
  val u: A | B = frozen({ "kind": "a", "v": 1 })
  val wrap: R = { "p": p, "u": u, "fl": fl }
  val ps: P[] = [p, p]
  val fls: F[] = [fl]
  val us: (A | B)[] = [u]
  val tup: [P, F] = [p, fl]
  val m: { String: P } = { "k": p }
  val fn = (): P => p
  show(await(async(() => poke(wrap["p"], true))))
  show(await(async(() => pokeF(wrap["fl"], true))))
  show(await(async(() => pokeU(wrap["u"], true))))
  show(await(async(() => poke(ps[0], true))))
  show(await(async(() => pokeF(fls[0], true))))
  show(await(async(() => pokeU(us[0], true))))
  show(await(async(() => pokeU(u, true))))
  show(await(async(() => poke(tup[0], true))))
  show(await(async(() => pokeF(tup[1], true))))
  show(await(async(() => poke(fn(), true))))
  show(await(async((): Null =>
    val e = m["k"]
    if e != null then poke(e, true))))
  parallel([() => poke(ps[1], true), () => pokeF(fl, true)]).for(e => show(e))
  val w = worker((r: R): Null => pokeF(r["fl"], true), () => null)
  show(request(w, wrap))
  val w2 = worker((r: R): Null => pokeU(r["u"], true), () => null)
  show(request(w2, wrap))
  val w3 = worker((n: Int32): R => wrap, () => null)
  val back = request(w3, 1)
  if back is R then
    show(await(async(() => pokeU(back["u"], true))))
    show(await(async(() => pokeF(back["fl"], true))))
  close(w)
  close(w2)
  close(w3)
main()
"#;
    assert_eq!(run(&format!("{WRITE_PRELUDE}{source}")), ["shared"; 17]);
}

/// A record reached through a list made from a frozen list is the frozen record, as an unfrozen list
/// shares its records with the list made from it.
#[test]
fn test_a_record_reached_through_a_list_made_from_a_frozen_one_cannot_be_written() {
    const MADE: &str = r#"range(0, 4).map(i => { "x": i, "s": "n${i}" })"#;
    const LITERAL: &str = r#"[{ "x": 0, "s": "a" }, { "x": 1, "s": "b" }, { "x": 2, "s": "c" }]"#;
    let writes = [
        r#"v.slice(0, 2)[0]["x"] = 9"#,
        r#"v.take(2).for(r => r["x"] = 9)"#,
        r#"v.drop(1).for(r => r["s"] = "z")"#,
        r#"reverse(v)[0]["x"] = 9"#,
        r#"chunk(v, 2)[0][0]["x"] = 9"#,
        r#"v.sliding(2)[1][0]["x"] = 9"#,
        r#"pairwise(v)[0][1]["x"] = 9"#,
        r#"v.drop(1).take(1)[0]["x"] = 9"#,
        r#"reverse(v.slice(1, 3))[0]["x"] = 9"#,
        r#"concat(v.drop(1), v.take(1)).for(r => r["x"] = 9)"#,
        "val d = v.drop(1)\n    val e = d[0]\n    e[\"x\"] = 9",
        "val e = find(v.take(2), r => true)\n    if e != null then e[\"x\"] = 9",
        "val d = v.slice(0, 2)\n    val e = pop(d)\n    if e != null then e[\"x\"] = 9",
        "val d = v.take(2)\n    d.for(r => r[\"x\"] = 9)\n    print(toString(d))",
    ];
    let cases: Vec<(&str, &str, &str)> =
        [MADE, LITERAL].iter().flat_map(|value| writes.iter().map(move |w| ("P[]", *value, *w))).collect();
    let prelude = "import { concat, find, take, drop, sliding, pairwise } from \"std/iter\"\nimport { chunk } from \"std/array\"";
    assert_writes_fault_with(prelude, &cases);
}

/// The list made from a frozen one is an ordinary list; only the records in it are the frozen ones.
#[test]
fn test_a_list_made_from_a_frozen_one_can_be_written() {
    let source = r#"import { take, drop } from "std/iter"
val main = (): Null =>
  val f: P[] = frozen(range(0, 3).map((i): P => { "x": i, "s": "n${toString(i)}" }))
  val lists: P[][] = [f.slice(0, 3), f.take(3), f.drop(0), reverse(reverse(f))]
  range(0, length(lists)).for(j =>
    val d = lists[j]
    push(d, { "x": 7, "s": "p" })
    d[0] = { "x": 8, "s": "q" }
    d[0]["x"] = 9
    val last = pop(d)
    if last != null then last["x"] = 10
    print("${d} ${last}")
  )
  val own = { ...f[1] }
  own["x"] = 11
  val shallow = shallowClone(f[2])
  shallow["x"] = 13
  print(toString(shallow))
  val deep = deepClone(f.drop(1))
  deep[0]["x"] = 12
  print("${own} ${deep} ${f}")
main()
"#;
    let made = r#"[{"x": 9, "s": "q"}, {"x": 1, "s": "n1"}, {"x": 2, "s": "n2"}] {"x": 10, "s": "p"}"#;
    let mut want = vec![made.to_string(); 4];
    want.push(r#"{"x": 13, "s": "n2"}"#.to_string());
    want.push(r#"{"x": 11, "s": "n1"} [{"x": 12, "s": "n1"}, {"x": 2, "s": "n2"}] [{"x": 0, "s": "n0"}, {"x": 1, "s": "n1"}, {"x": 2, "s": "n2"}]"#.to_string());
    let source = format!("{WRITE_PRELUDE}import {{ length }} from \"std/array\"\nimport {{ shallowClone }} from \"std/object\"\n{source}");
    assert_eq!(run(&source), want);
    assert_eq!(run_no_opt(&source), want);
}

/// A conversion to a narrower record type makes a copy, which can be written, and it makes one from a
/// union as it does from the record type itself.
#[test]
fn test_a_narrower_copy_of_a_frozen_record_from_a_union_can_be_written() {
    let source = r#"type W = { "n": Int32, "m": Int32 }
type N = { "n": Int32 }
val pick = (b: Boolean): W | N =>
  val w: W = { "n": 1, "m": 2 }
  return w
val asVal = (): Null =>
  val u: W | N = frozen(pick(true))
  val n: N = u
  n["n"] = 5
  print("${n} ${u}")
val asVar = (): Null =>
  var u: W | N = frozen(pick(true))
  val n: N = u
  n["n"] = 5
  print("${n} ${u}")
val plain = (): Null =>
  val w: W = frozen({ "n": 1, "m": 2 })
  val n: N = w
  n["n"] = 5
  print("${n} ${w}")
val main = (): Null =>
  asVal()
  asVar()
  plain()
main()
"#;
    let want = [
        r#"{"n": 5} {"n": 1, "m": 2}"#,
        r#"{"n": 5} {"n": 1, "m": 2}"#,
        r#"{"n": 5} {"n": 1, "m": 2}"#,
    ];
    let source = format!("{WRITE_PRELUDE}{source}");
    assert_eq!(run(&source), want);
    assert_eq!(run_no_opt(&source), want);
}

/// A record held by a narrowed record can make the narrowing on its own.
#[test]
fn test_a_copy_narrowed_only_in_a_record_it_holds_can_be_written() {
    let source = r#"type W = { "n": Int32, "m": Int32 }
type N = { "n": Int32 }
type HW = { "r": W, "o": W | Null, "k": Int32 }
type HN = { "r": N, "o": N | Null, "k": Int32 }
val pick = (): HW | HN =>
  val h: HW = { "r": { "n": 1, "m": 2 }, "o": { "n": 3, "m": 4 }, "k": 5 }
  return h
val main = (): Null =>
  val u: HW | HN = frozen(pick())
  val h: HN = u
  h["k"] = 9
  h["r"]["n"] = 7
  val o = h["o"]
  if o != null then o["n"] = 8
  print("${h} ${u}")
main()
"#;
    let want = [r#"{"r": {"n": 7}, "o": {"n": 8}, "k": 9} {"r": {"n": 1, "m": 2}, "o": {"n": 3, "m": 4}, "k": 5}"#];
    assert_eq!(run(&format!("{WRITE_PRELUDE}{source}")), want);
}

/// The member of a union that is held as it is stays the frozen value.
#[test]
fn test_a_frozen_union_member_held_as_its_own_type_cannot_be_written() {
    let source = r#"type W = { "n": Int32, "m": Int32 }
type N = { "n": Int32 }
val pick = (): W | N =>
  val n: N = { "n": 1 }
  return n
val main = (): Null =>
  val u: W | N = frozen(pick())
  val n: N = u
  n["n"] = 5
  print("WRITTEN")
main()
"#;
    let stderr = run_failing_binary(&format!("{WRITE_PRELUDE}{source}"));
    assert!(stderr.contains(FROZEN_WRITE), "{stderr}");
}

#[test]
fn test_a_partial_application_of_a_writer_writes_nothing_until_completed() {
    let source = r#"val main = (): Null =>
  val f = frozen([1, 2])
  val p = push(f,)
  val q = set(f, 0,)
  print(toString(f))
  p(4)
main()
"#;
    let source = format!("{WRITE_PRELUDE}{source}");
    assert_eq!(run_failing_binary_stdout(&source).trim(), "[1, 2]");
    assert!(run_failing_binary(&source).contains(FROZEN_WRITE));
}

#[test]
fn test_freezing_a_frozen_value_again_leaves_it_as_it_is() {
    let source = r#"import { drop } from "std/iter"
val xs: Int32[] = [0, 1, 2, 3]
val main = (): Null =>
  print(toString(removeAt(xs, 0)))
  val f = frozen(xs)
  val records: P[] = frozen(range(0, 3).map((i): P => { "x": i, "s": "n" }))
  val reading = async(() => range(0, 20000).reduce(0, (acc, i) => acc + f[i % 3] + records[i % 3]["x"]))
  range(0, 2000).for(_ =>
    val g = frozen(f)
    val again = frozen(records)
    val part = frozen(records.drop(1))
  )
  print(toString(await(reading)))
  print("${f} ${records}")
main()
"#;
    assert_eq!(run(&format!("{WRITE_PRELUDE}{source}")), [
        "0",
        "59998",
        r#"[1, 2, 3] [{"x": 0, "s": "n"}, {"x": 1, "s": "n"}, {"x": 2, "s": "n"}]"#,
    ]);
}

/// What a frozen closure captured is frozen with it, in a copy of its own: the closure cannot write
/// it, and the lists, maps and records it was made from can still be written.
#[test]
fn test_a_frozen_closure_cannot_write_what_it_captured() {
    for (setup, write) in [
        ("val xs = [1]", "push(xs, 2)"),
        ("val xs = [\"a\"]", "xs[0] = \"b\""),
        ("val xs = [1]", "xs[0] = 5"),
        ("val xs = [[1]]", "push(xs[0], 2)"),
        ("val xs: { String: Int32 } = {}", "xs[\"k\"] = 2"),
        ("val xs: P = { \"x\": 1, \"s\": \"n\" }", "xs[\"s\"] = \"w\""),
        ("val xs = [1]\n  val inner = (): Null => push(xs, 2)", "inner()"),
    ] {
        let source = format!(
            r#"{WRITE_PRELUDE}
val main = (): Null =>
  {setup}
  val g = frozen((): Null => {write})
  val there = await(async(() => g()))
  print("${{there}}")
  g()
main()
"#
        );
        let stdout = run_failing_binary_stdout(&source);
        assert!(stdout.contains(FROZEN_WRITE), "{write} on a thread: {stdout}");
        let stderr = run_failing_binary(&source);
        assert!(stderr.contains(FROZEN_WRITE), "{write}: {stderr}");
    }
    let source = r#"val main = (): Null =>
  val xs = [1]
  val g = frozen((): Int32 => xs[0])
  push(xs, 2)
  print("${xs} ${g()}")
main()
"#;
    assert_eq!(run(&format!("{WRITE_PRELUDE}{source}")), ["[1, 2] 1"]);
}

/// A program that freezes a number list, so that every write to one is checked.
const COPY_PRELUDE: &str = r#"
import { arrayAllocateFilled, length } from "std/array"
import { frozen } from "std/async"
import { print } from "std/io"
import { for, range } from "std/iter"

val copy = (to: Int32[], from: Int32[], n: Int32): Null =>
  range(0, n).for(i => to[i] = from[i])
val table = frozen(arrayAllocateFilled(100, 3))
val from = arrayAllocateFilled(100, 7)
val to = arrayAllocateFilled(100, 0)
"#;

#[test]
fn test_a_copy_loop_of_a_program_that_freezes_numbers_is_vectorised() {
    let source = format!("{COPY_PRELUDE}range(0, 3).for(r => copy(to, from, length(to)))\nprint(\"${{to[99] + table[0]}}\")\n");
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_frozen_copy_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_frozen_copy_{id}"));
    let ll = ws.join(format!("target/lin_test_frozen_copy_{id}.ll"));
    fs::write(&src, source).unwrap();
    let built = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env_remove("LIN_SANITIZE")
        .env_remove("LIN_NO_OPT")
        .env_remove("LIN_VERIFY_FROZEN")
        .current_dir(&ws)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ir = fs::read_to_string(&ll).unwrap();
    for path in [&src, &bin, &ll] {
        let _ = fs::remove_file(path);
    }
    assert!(ir.contains("vector.body"), "the copy was not vectorised");
}

#[test]
fn test_a_loop_that_cannot_write_its_list_faults_as_a_single_write_does() {
    for (call, fault) in [
        ("copy(table, from, 100)", FROZEN_WRITE),
        // The mark is looked at before the index.
        ("copy(table, arrayAllocateFilled(200, 1), 200)", FROZEN_WRITE),
        ("copy(to, arrayAllocateFilled(200, 1), 200)", "out of bounds"),
    ] {
        let source = format!("{COPY_PRELUDE}copy(table, from, 0)\nprint(\"before\")\n{call}\nprint(\"WRITTEN\")\n");
        let bin = compiled_ok(lin_cmd(), &source);
        let out = Command::new(&bin).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{call}");
        assert!(stderr.contains(fault), "{call}: {stderr}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "before\n", "{call}");
    }
}

/// The writes of a loop over a counter, in each shape a loop takes.
#[test]
fn test_every_shape_of_loop_that_writes_a_frozen_list_faults() {
    const INTS: &str = "range(0, 40).map(i => i)";
    const FLAGS: &str = "range(0, 40).map(i => i % 2 == 0)";
    let two = "range(0, length(v)).for(i =>\n      own[i] = v[i]\n      v[i] = own[i] + 1\n    )";
    assert_writes_fault_with("import { length } from \"std/array\"", &[
        ("Int32[]", INTS, "range(0, length(v)).for(i => v[i] = 7)"),
        ("Int32[]", INTS, "range(0, length(v)).for(i => v[i] = v[i] * 3 + 1)"),
        ("Int32[]", INTS, "val own = range(0, 40).map(i => i)\n    range(0, length(v)).for(i => v[i] = own[i] + 1)"),
        ("Int32[]", INTS, &format!("val own = range(0, 40).map(i => 0)\n    {two}")),
        ("Int32[]", INTS, "var s = 0\n    range(0, length(v)).for(i =>\n      s = s + v[i]\n      v[i] = s\n    )\n    print(toString(s))"),
        ("Int32[]", INTS, "range(0, 4).for(y =>\n      range(0, 10).for(x => v[y * 10 + x] = y)\n    )"),
        ("Int64[]", INTS, "range(0, length(v)).for(i => v[i] = v[i] + 1)"),
        ("Float64[]", "range(0, 40).map(i => i * 1.5)", "range(0, length(v)).for(i => v[i] = v[i] * 2.0)"),
        ("Boolean[]", FLAGS, "range(0, length(v)).for(i => v[i] = true)"),
        ("Boolean[]", FLAGS, "val own = range(0, 40).map(i => true)\n    range(0, length(v)).for(i => v[i] = own[i])"),
        ("P[]", r#"range(0, 40).map(i => { "x": i, "s": "n" })"#, r#"range(0, length(v)).for(i => v[i]["x"] = 7)"#),
    ]);
}

/// Freezes only as the runtime decides, so that the checker cannot call a later write certain to fail.
const MAYBE: &str = "val maybe = <T>(value: T, go: Boolean): T => if go then frozen(value) else value\n";

/// Each `(declarations, run)`: `run` writes a frozen value by a route the checker cannot follow, so
/// the write has to keep its check.
#[test]
fn test_a_write_reaching_a_frozen_value_indirectly_faults() {
    let cases: &[(&str, &str)] = &[
        ("val w = (v: Int32[]): Null => v[0] = 9\nval xs = [1, 2]", "w(xs)\nprint(\"before\")\nval f = maybe(xs, true)\nw(xs)"),
        ("val make = (): Int32[] => [1, 2]\nval w = (v: Int32[]): Null => v[0] = 9", "w(make())\nval k = maybe(make(), true)\nprint(\"before\")\nw(k)"),
        ("val id = <T>(x: T): T => x\nval w = (v: Int32[]): Null => v[0] = 9", "val a = [1]\nval b = [2]\nval fa = maybe(id(a), true)\nw(b)\nprint(\"before\")\nw(id(a))"),
        ("type H = { \"xs\": Int32[] }\nval w = (h: H): Null => h[\"xs\"][0] = 9", "val inner = [1, 2]\nval h: H = { \"xs\": inner }\nw(h)\nval f = maybe({ \"held\": inner }, true)\nprint(\"before\")\nw(h)"),
        ("var shared = [1, 2]\nval w = (): Null => shared[0] = 9", "w()\nval f = maybe(shared, true)\nprint(\"before\")\nw()"),
        ("val xs = [1, 2]\nval ys = [3]", "val set_ = (i: Int32): Null => xs[i] = 9\nset_(0)\nval f = maybe([ys, xs], true)\nprint(\"before\")\nset_(0)"),
        ("val w = (v: Int32[]): Null => v[0] = 9\nval fs = [w]", "val a = [1]\nval f = maybe(a, true)\nprint(\"before\")\nfs.for(g => g(a))"),
        ("val xs = [1, 2]\nval w = (v: Int32[] = xs): Int32[] => v", "val g = w\nval f = maybe(g(), true)\nprint(\"before\")\nxs[0] = 9"),
        ("val w = (v: Int32[], n: Int32 = 9): Null => v[0] = n", "val a = [1]\nw(a)\nval f = maybe(a, true)\nprint(\"before\")\nw(a)"),
        ("val w = (v: Int32[], n: Int32): Null => v[0] = n", "val a = [1]\nval p = w(a,)\np(2)\nval f = maybe(a, true)\nprint(\"before\")\np(3)"),
        ("var held: Int32[] = [0]\nval w = (): Null => held[0] = 9", "val a = [1]\nw()\nheld = maybe(a, true)\nprint(\"before\")\nw()"),
        ("val xs = [1]\nval box: { String: Int32[] } = {}", "box[\"a\"] = xs\nval f = maybe(box, true)\nprint(\"before\")\nval w = (v: Int32[]): Null => v[0] = 9\nw(xs)"),
        ("val xs = [1]\nval ys = slice([xs], 0, 1)", "val f = maybe(ys, true)\nprint(\"before\")\nxs[0] = 9"),
        ("val xs = [1]\nval copy = [...[xs]]", "val f = maybe(copy, true)\nprint(\"before\")\nxs[0] = 9"),
        ("val xs = [1]\nval pick = (a: Int32[], b: Int32[], c: Boolean): Int32[] => if c then a else b", "val ys = [2]\nval f = maybe(pick(xs, ys, false), true)\nprint(\"before\")\nys[0] = 9"),
        ("val xs = [1]\nval lock = (v: AnyVal): AnyVal => maybe(v, true)", "val f = lock(xs)\nprint(\"before\")\nxs[0] = 9"),
        ("val xs = [1]\nval lock = frozen", "val f = lock(xs)\nprint(\"before\")\nxs[0] = 9"),
    ];
    for (declarations, run) in cases {
        let source = format!("{WRITE_PRELUDE}{MAYBE}{declarations}\n{run}\nprint(\"WRITTEN\")\n");
        let bin = compiled_ok(lin_cmd(), &source);
        let out = Command::new(&bin).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{declarations}\n{run}");
        assert!(stderr.contains(FROZEN_WRITE), "{declarations}\n{run}: {stderr}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "before\n", "{declarations}\n{run}");
    }
}

#[test]
fn test_a_write_in_one_module_to_a_list_frozen_in_another_faults() {
    let lib = "export val table = [1, 2, 3]\nexport val poke = (i: Int32): Null => table[i] = 9\nexport val put = (v: Int32[]): Null => v[0] = 9\n";
    for run in [
        "val f = maybe(table, true)\nprint(\"before\")\npoke(0)",
        "val mine = [1]\nput(mine)\nval f = maybe(mine, true)\nprint(\"before\")\nput(mine)",
        "val f = maybe(table, true)\nprint(\"before\")\nput(table)",
    ] {
        let main = format!("import {{ print }} from \"std/io\"\nimport {{ frozen }} from \"std/async\"\n{MAYBE}import {{ table, poke, put }} from \"./lib\"\n{run}\nprint(\"WRITTEN\")\n");
        let project = TempProject::new("frozen_modules", &[("lib.lin", lib), ("main.lin", &main)]);
        let bin = project.path("main");
        let built = lin_cmd().args(["build", &project.path("main.lin"), "-o", &bin]).output().unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        let out = Command::new(&bin).output().unwrap();
        assert!(!out.status.success(), "{run}");
        assert!(String::from_utf8_lossy(&out.stderr).contains(FROZEN_WRITE), "{run}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "before\n", "{run}");
    }
}

/// `LIN_VERIFY_FROZEN` keeps each check the analysis drops, so the trap it emits shows that one was.
#[test]
fn test_writes_to_values_which_are_never_frozen_lose_their_check() {
    let source = r#"import { frozen } from "std/async"
import { print } from "std/io"
import { arrayAllocateFilled, length } from "std/array"
import { range, for } from "std/iter"
type Queue = { "to": Int32[] }
val fill = (queue: Queue, n: Int32): Null =>
  range(0, n).for(i => queue["to"][(i * 7) % n] = i)
val table = frozen(arrayAllocateFilled(100, 3))
val queue: Queue = { "to": arrayAllocateFilled(100, 0) }
fill(queue, length(queue["to"]))
print("${queue["to"][7] + table[0]}")
"#;
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_frozen_flow_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_frozen_flow_{id}"));
    let ll = ws.join(format!("target/lin_test_frozen_flow_{id}.ll"));
    fs::write(&src, source).unwrap();
    let built = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_VERIFY_FROZEN", "1")
        .current_dir(&ws)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ir = fs::read_to_string(&ll).unwrap();
    let out = Command::new(&bin).output().unwrap();
    for path in [&src, &bin, &ll] {
        let _ = fs::remove_file(path);
    }
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "4\n");
    assert!(ir.contains("lin_fault_frozen_analysis"), "the write kept its check");
}
