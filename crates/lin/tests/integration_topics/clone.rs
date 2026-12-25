use super::*;

fn run_clone(src: &str, expected: &[&str]) {
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
}

const RECORDS: &str = r#"import { print } from "std/io"
import { push, length } from "std/array"
import { shallowClone, deepClone, keys } from "std/object"
import { toString } from "std/string"

type Item = { "name": String, "tags": String[], "stock": { String: Int32 } }

val main = () =>
  val item: Item = { "name": "a", "tags": ["t"], "stock": { "x": 1 } }
  val shallow = item.shallowClone()
  val deep = item.deepClone()
  shallow["name"] = "b"
  shallow["tags"].push("u")
  deep["tags"].push("v")
  deep["stock"]["y"] = 2
  print("${item["name"]} ${item["tags"].length()} ${item["stock"].keys().length()}")
  print("${shallow["name"]} ${shallow["tags"].length()} ${deep["tags"].length()} ${deep["stock"].keys().length()}")
  val items = [item, item]
  val s = items.shallowClone()
  val d = items.deepClone()
  s.push(item)
  d[0]["name"] = "first"
  s[0]["name"] = "shared"
  print("${items.length()} ${s.length()} ${d[0]["name"]} ${d[1]["name"]} ${items[0]["name"]}")

main()
"#;

#[test]
fn test_clone_of_records_and_lists() {
    run_clone(RECORDS, &["a 2 1", "b 2 2 2", "2 3 first a shared"]);
    assert!(!build_ir(RECORDS).contains("@lin_shallow_clone("), "a shallow clone of a record or list is its spread");
}

#[test]
fn test_clone_of_maps_keeps_key_order_and_key_kind() {
    run_clone(
        r#"import { print } from "std/io"
import { push, length } from "std/array"
import { shallowClone, deepClone, keys } from "std/object"

val main = () =>
  var names: { String: Int32[] } = {}
  names["z"] = [1]
  names["a"] = [2]
  var numbers: { Int32: String } = {}
  numbers[9] = "nine"
  numbers[2] = "two"
  val s = names.shallowClone()
  val d = names.deepClone()
  s["m"] = [3]
  (s["z"] ?? []).push(4)
  (d["a"] ?? []).push(5)
  print("${names.keys()} ${s.keys()} ${d.keys()}")
  print("${names["z"]} ${names["a"]} ${d["a"]} ${d["z"]}")
  val n = numbers.deepClone()
  val m = numbers.shallowClone()
  n[1] = "one"
  m[3] = "three"
  print("${numbers.keys()} ${n.keys()} ${m.keys()} ${n[9]}")

main()
"#,
        &[r#"["z", "a"] ["z", "a", "m"] ["z", "a"]"#, "[1, 4] [2] [2, 5] [1]", "[9, 2] [9, 2, 1] [9, 2, 3] nine"],
    );
}

#[test]
fn test_clone_of_frozen_values_can_be_changed() {
    run_clone(
        r#"import { print } from "std/io"
import { push } from "std/array"
import { shallowClone, deepClone } from "std/object"
import { frozen } from "std/async"

type Config = { "hosts": String[], "limits": { String: Int32[] }, "counts": Int32[] }

val main = () =>
  val config: Config = frozen({ "hosts": ["a"], "limits": { "x": [1] }, "counts": [1, 2] })
  val d = config.deepClone()
  d["hosts"].push("b")
  (d["limits"]["x"] ?? []).push(2)
  d["limits"]["y"] = [3]
  d["counts"][0] = 7
  val s = config.shallowClone()
  s["hosts"] = ["c"]
  print("${d["hosts"]} ${d["limits"]["x"]} ${d["counts"]}")
  print("${config["hosts"]} ${config["limits"]["x"]} ${config["counts"]} ${s["hosts"]}")

main()
"#,
        &[r#"["a", "b"] [1, 2] [7, 2]"#, r#"["a"] [1] [1, 2] ["c"]"#],
    );
}

#[test]
fn test_clone_of_dynamic_union_and_generic_values() {
    run_clone(
        r#"import { print } from "std/io"
import { push, length } from "std/array"
import { shallowClone, deepClone } from "std/object"
import { shared, get, set } from "std/async"
import { toString } from "std/string"

type Circle = { "kind": "circle", "points": Int32[] }
type Square = { "kind": "square", "sides": Int32[] }
type Shape = Circle | Square

val copy = <T>(x: T): T => x.deepClone()

val points = (s: Shape): Int32[] =>
  return match s
    is Circle => s["points"]
    is Square => s["sides"]

val main = () =>
  var any: AnyVal = { "a": [1, { "b": [2] }] }
  val deep = any.deepClone()
  val shallow = any.shallowClone()
  deep["a"][1]["b"].push(3)
  shallow["c"] = 4
  print("${any} ${deep} ${shallow}")
  val either: Int32[] | String = [1]
  val other = either.deepClone()
  if other is Int32[] then other.push(2)
  print("${either} ${other}")
  val text: Int32[] | String = "s"
  print("${text.deepClone()} ${text.shallowClone()} ${5.deepClone()} ${true.shallowClone()} ${"q".deepClone()}")
  val shape: Shape = { "kind": "circle", "points": [1] }
  val sc = shape.deepClone()
  points(sc).push(2)
  val sh = shape.shallowClone()
  print("${points(shape).length()} ${points(sc).length()} ${points(sh).length()}")
  val generic = copy([[1]])
  val original = [[1]]
  val again = copy(original)
  again[0].push(2)
  print("${generic} ${original} ${again}")
  val pair: [String, Int32[]] = ["p", [1]]
  val pd = pair.deepClone()
  val ps = pair.shallowClone()
  pd[1].push(2)
  ps[1].push(3)
  print("${pair} ${pd} ${ps}")
  val bytes: UInt8[] = [1, 2]
  val bd = bytes.deepClone()
  bd.push(3)
  val floats: Float64[] = [1.5]
  val fd = floats.deepClone()
  fd[0] = 2.5
  print("${bytes} ${bd} ${floats} ${fd}")
  val handle = shared(1)
  val held = [handle]
  val hc = held.deepClone()
  hc[0].set(2)
  print("${handle.get()}")

main()
"#,
        &[
            r#"{"a": [1, {"b": [2]}]} {"a": [1, {"b": [2, 3]}]} {"a": [1, {"b": [2]}], "c": 4}"#,
            "[1] [1, 2]",
            "s s 5 true q",
            "1 2 1",
            "[[1]] [[1]] [[1, 2]]",
            r#"["p", [1, 3]] ["p", [1, 2]] ["p", [1, 3]]"#,
            "[1, 2] [1, 2, 3] [1.5] [2.5]",
            "2",
        ],
    );
}

#[test]
fn test_deep_clone_makes_two_of_a_value_reached_twice() {
    run_clone(
        r#"import { print } from "std/io"
import { push } from "std/array"
import { deepClone } from "std/object"

type Pair = { "left": Int32[], "right": Int32[] }

val main = () =>
  val both = [1]
  val pair: Pair = { "left": both, "right": both }
  val d = pair.deepClone()
  d["left"].push(2)
  print("${d} ${pair}")
  val d2 = [both, both].deepClone()
  d2[0].push(3)
  print("${d2}")

main()
"#,
        &[r#"{"left": [1, 2], "right": [1]} {"left": [1], "right": [1]}"#, "[[1, 3], [1]]"],
    );
}

#[test]
fn test_deep_clone_of_a_very_deep_value() {
    run_clone(
        r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { push, length } from "std/array"
import { deepClone } from "std/object"

type Node = { "next": Node | Null, "n": Int32 }

val main = () =>
  var list: AnyVal = []
  range(0, 100000).for(i =>
    var outer: AnyVal = []
    outer.push(list)
    list = outer
  )
  val copy = list.deepClone()
  print("${copy.length()}")
  var chain: Node = { "next": null, "n": 0 }
  range(1, 100001).for(i => chain = { "next": chain, "n": i })
  val c = chain.deepClone()
  var at: Node | Null = c
  var seen = 0
  range(0, 100001).for(i =>
    if at != null then
      seen = seen + 1
      at = at["next"]
  )
  print("${seen}")

main()
"#,
        &["1", "100001"],
    );
}

#[test]
fn test_deep_clone_of_a_value_that_contains_itself_faults() {
    for build in [
        "var a: AnyVal = []\n  a.push(a)",
        "var a: { String: AnyVal } = {}\n  a[\"self\"] = [a]",
        "var a: Node = { \"next\": null }\n  a[\"next\"] = a",
    ] {
        let err = run_failing_binary(&format!(
            r#"import {{ print }} from "std/io"
import {{ push }} from "std/array"
import {{ deepClone }} from "std/object"

type Node = {{ "next": Node | Null }}

val main = () =>
  {build}
  val copy = a.deepClone()
  print("copied")

main()
"#
        ));
        assert!(err.contains("a value that contains itself cannot be copied"), "{build}: {err}");
    }
}

#[test]
fn test_deep_clone_of_uncopyable_types_is_a_compile_error() {
    for (value, held) in [
        ("(x: Int32) => x", "(Int32) => Int32"),
        ("{ \"run\": [(x: Int32) => x] }", "(Int32) => Int32"),
        ("iterOf([1])", "Iterator"),
        ("[async(() => 1)]", "Promise"),
    ] {
        let err = run_expect_err(&format!(
            r#"import {{ deepClone }} from "std/object"
import {{ iterOf }} from "std/iter"
import {{ async }} from "std/async"

val main = () =>
  val v = {value}
  val c = v.deepClone()

main()
"#
        ));
        assert!(err.contains("cannot deep clone a value of type") && err.contains(held), "{value}: {err}");
    }
}

#[test]
fn test_user_functions_named_like_the_clones_still_compile() {
    let out = run(r#"import { print } from "std/io"

val deepClone = (x: Int32): Int32 => x + 1
val shallowClone = (x: Int32): Int32 => x + 2

val main = () =>
  print("${1.deepClone()} ${1.shallowClone()}")

main()
"#);
    assert_eq!(out, ["2 3"]);
}

#[test]
fn test_clones_do_not_leak() {
    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ push, length }} from "std/array"
import {{ toString }} from "std/string"
import {{ shallowClone, deepClone }} from "std/object"

type Item = {{ "name": String, "tags": String[] }}

val once = (i: Int32): Int32 =>
  val item: Item = {{ "name": "n${{toString(i)}}", "tags": ["t"] }}
  val list = [item]
  var map: {{ String: Item[] }} = {{}}
  map["k"] = list
  var any: AnyVal = {{ "a": [map] }}
  val pair: [String, Int32[]] = [item["name"], [i]]
  val a = list.deepClone()
  val b = map.deepClone()
  val c = any.deepClone()
  val d = item.shallowClone()
  val e = any.shallowClone()
  val f = pair.shallowClone()
  val g = list.shallowClone()
  val h = map.shallowClone()
  return a.length() + d["tags"].length() + f[1].length() + g.length()

var t = 0
range(0, {n}).for(i => t = t + once(i % 10))
print(toString(t))
"#
        )
    };
    run_clone(&prog(10), &["40"]);
    assert_no_per_call_leak(prog, "clones");
}
