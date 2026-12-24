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
