//! A spread that extends a sum list in place stores the new node itself.

use super::*;

const IMPORTS: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, map, range, reduce, concat } from "std/iter"
import { push, append, length } from "std/array"
"#;

const BODY: &str = r#"val ev = (x: E): Int32 => if x["t"] == "num" then x["v"] else -1
val evo = (x: E | Null): Int32 => if x is Null then -2 else ev(x)
val show = (xs: E[]): Null => print(xs.map(ev).toString())
val loop = (): Null =>
  var acc: E[] = []
  range(0, 3).for(i =>
    acc = [...acc, n(i)]
  )
  return show(acc)
val fold = (): Null => show(range(0, 3).reduce([], (a: E[], i) => [...a, n(i)]))
val held = (): Null =>
  var acc: E[] = []
  var keep: E[] = []
  range(0, 3).for(i =>
    val x = n(i)
    keep.push(x)
    acc = [...acc, x]
  )
  show(acc)
  return show(keep)
val other = (): Null =>
  val src: E[] = [n(7), n(8)]
  var acc: E[] = []
  range(0, 3).for(i =>
    acc = [...acc, src[0]]
    acc = [...acc, acc[0], src[1]]
  )
  show(acc)
  return show(src)
val two = (): Null =>
  var acc: E[] = []
  range(0, 3).for(i =>
    acc = [...acc, n(i), n(i + 10)]
  )
  return show(acc)
val front = (): Null =>
  var acc: E[] = []
  range(0, 3).for(i =>
    acc = [n(i), ...acc]
  )
  return show(acc)
val maybe = (): Null =>
  var acc: (E | Null)[] = []
  range(0, 3).for(i =>
    val x: E | Null = if i == 1 then null else n(i)
    acc = [...acc, x, n(i + 10)]
  )
  return print(acc.map(evo).toString())
val pushed = (): Null =>
  val acc: E[] = []
  range(0, 3).for(i => acc.push(n(i)))
  return show(acc)
val appended = (): Null =>
  var acc: E[] = []
  range(0, 3).for(i =>
    acc = acc.append(n(i))
  )
  show(acc)
  return show(range(0, 3).reduce([], (a: E[], i) => append(a, n(i))))
val joined = (): Null =>
  var acc: E[] = []
  range(0, 3).for(i =>
    acc = acc.concat([n(i)])
  )
  return show(acc)
val byKey = (): Null =>
  var acc: { String: E } = {}
  var seen: { String: E } = {}
  range(0, 3).for(i =>
    acc = { ...acc, "k${i}": n(i) }
    seen = { ...seen, "k${i}": n(i), "first": acc["k0"] ?? n(99) }
  )
  print(evo(acc["k2"]).toString())
  return print(evo(seen["first"]).toString())
loop()
fold()
held()
other()
two()
front()
maybe()
pushed()
appended()
joined()
byKey()
"#;

const EXPECTED: &[&str] = &[
    "[0, 1, 2]",
    "[0, 1, 2]",
    "[0, 1, 2]",
    "[0, 1, 2]",
    "[7, 7, 8, 7, 7, 8, 7, 7, 8]",
    "[7, 8]",
    "[0, 10, 1, 11, 2, 12]",
    "[2, 1, 0]",
    "[0, 10, -2, 11, 2, 12]",
    "[0, 1, 2]",
    "[0, 1, 2]",
    "[0, 1, 2]",
    "[0, 1, 2]",
    "2",
    "0",
];

fn assert_extends(decls: &str) {
    let source = format!("{IMPORTS}{decls}{BODY}");
    assert_eq!(run(&source), EXPECTED);
    if let Some(out) = run_asan_case(&source, true, true) {
        assert_eq!(out, EXPECTED);
    }
}

#[test]
fn test_a_recursive_sum_list_extended_in_place_holds_the_new_nodes() {
    assert_extends(
        r#"type E = { "t": "num", "v": Int32 } | { "t": "all", "k": E[] }
val n = (v: Int32): E => { "t": "num", "v": v }
"#,
    );
}

#[test]
fn test_a_plain_sum_list_extended_in_place_holds_the_new_nodes() {
    assert_extends(
        r#"type E = { "t": "num", "v": Int32 } | { "t": "str", "s": String }
val n = (v: Int32): E => { "t": "num", "v": v }
"#,
    );
}
