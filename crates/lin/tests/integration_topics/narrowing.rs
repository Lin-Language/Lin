//! Narrowing of index places (`a["o"]`, `m[k]`, `xs[i]`) must not outlive a write through another
//! name for the same container, nor cross a function-literal boundary (issue #1022).

use super::*;

const PRELUDE: &str = r##"import { print } from "std/io"
import { length, push } from "std/array"
import { for, range, while } from "std/iter"
import { async, await } from "std/async"
type O = { "o": String | Null }
val need = (s: String): Int32 => length(s)
"##;

macro_rules! refused {
    ($name:ident, $body:expr) => {
        #[test]
        fn $name() {
            let src = format!("{PRELUDE}{}", $body);
            let (ok, msg) = check_source(&src);
            assert!(!ok, "a stale narrowing was accepted:\n{src}");
        }
    };
}

refused!(test_narrowing_dropped_after_assign_through_alias, r##"val a: O = { "o": null }
val b = a
a["o"] = "hello"
b["o"] = null
print("${need(a["o"])}")
"##);

refused!(test_narrowing_dropped_after_not_null_test_and_alias_write, r##"val a: O = { "o": "x" }
val b = a
if a["o"] != null then
  b["o"] = null
  print("${need(a["o"])}")
"##);

refused!(test_narrowing_dropped_after_is_test_and_alias_write, r##"val a: O = { "o": "x" }
val b = a
if a["o"] is String then
  b["o"] = null
  print("${need(a["o"])}")
"##);

refused!(test_narrowing_dropped_after_match_and_alias_write, r##"val a: O = { "o": "x" }
val b = a
match a["o"]
  is String =>
    b["o"] = null
    print("${need(a["o"])}")
  else => print("null")
"##);

refused!(test_narrowing_dropped_after_and_chain_with_call, r##"val a: O = { "o": "x" }
val b = a
val clob = (): Boolean =>
  b["o"] = null
  return true
if a["o"] != null && clob() && need(a["o"]) > 0 then print("in") else print("out")
"##);

refused!(test_narrowing_dropped_after_early_return_and_alias_write, r##"val f = (a: O, b: O): Int32 =>
  if a["o"] == null then return 0
  b["o"] = null
  return need(a["o"])
val a: O = { "o": "x" }
print("${f(a, a)}")
"##);

refused!(test_narrowing_dropped_for_parameters_that_alias, r##"val f = (a: O, b: O): Int32 =>
  a["o"] = "hi"
  b["o"] = null
  return need(a["o"])
val a: O = { "o": "x" }
print("${f(a, a)}")
"##);

refused!(test_narrowing_dropped_for_global_in_function, r##"val g: O = { "o": "x" }
val h = g
val f = (): Int32 =>
  if g["o"] == null then return 0
  h["o"] = null
  return need(g["o"])
print("${f()}")
"##);

refused!(test_narrowing_dropped_when_alias_stores_other_union_member, r##"type U = { "o": String | Int32 }
val a: U = { "o": "x" }
val b = a
if a["o"] is String then
  b["o"] = 42
  print("${need(a["o"])}")
"##);

refused!(test_narrowing_dropped_for_nullable_int_field, r##"type U = { "o": Int32 | Null }
val a: U = { "o": null }
val b = a
a["o"] = 5
b["o"] = null
val v = a["o"]
print("${v + 1}")
"##);

refused!(test_narrowing_dropped_after_write_through_array_element, r##"val a: O = { "o": "x" }
val arr: O[] = [a]
if a["o"] != null then
  arr[0]["o"] = null
  print("${need(a["o"])}")
"##);

refused!(test_narrowing_dropped_after_write_through_map_element, r##"val a: O = { "o": "x" }
val m: { String: O } = { "k": a }
val k = "k"
if a["o"] != null then
  val e = m[k]
  if e != null then e["o"] = null
  print("${need(a["o"])}")
"##);

refused!(test_narrowing_dropped_for_map_key_variable_and_alias_write, r##"type M = { String: String | Null }
val m: M = {}
val n = m
val k = "k"
m[k] = "abc"
n["k"] = null
print("${need(m[k])}")
"##);

refused!(test_narrowing_dropped_for_array_element_and_alias_write, r##"val xs: (String | Null)[] = ["x"]
val ys = xs
val i = 0
if xs[i] != null then
  ys[0] = null
  print("${need(xs[i])}")
"##);

refused!(test_narrowing_dropped_for_nested_path_and_inner_write, r##"type P = { "in": O }
val p: P = { "in": { "o": "x" } }
val i = p["in"]
if p["in"]["o"] != null then
  i["o"] = null
  print("${need(p["in"]["o"])}")
"##);

refused!(test_narrowing_dropped_for_nested_path_and_replaced_container, r##"type P = { "in": O }
val p: P = { "in": { "o": "x" } }
val q = p
if p["in"]["o"] != null then
  q["in"] = { "o": null }
  print("${need(p["in"]["o"])}")
"##);

refused!(test_narrowing_dropped_for_recursive_record_child_write, r##"type P = { "x": String | Null, "kids": P[] }
val p: P = { "x": "x", "kids": [] }
push(p["kids"], p)
if p["x"] != null then
  val q = p["kids"]
  q[0]["x"] = null
  print("${need(p["x"])}")
"##);

refused!(test_narrowing_not_carried_into_later_closure, r##"val a: O = { "o": "x" }
val b = a
if a["o"] != null then
  val f = (): Int32 => need(a["o"])
  b["o"] = null
  print("${f()}")
"##);

refused!(test_narrowing_not_carried_into_returned_closure, r##"val a: O = { "o": "x" }
val mk = (): (() => Int32) =>
  if a["o"] != null then return () => need(a["o"])
  return () => 0
val f = mk()
a["o"] = null
print("${f()}")
"##);

refused!(test_narrowing_not_carried_into_loop_callback, r##"val a: O = { "o": "x" }
val b = a
val xs = [1, 2]
if a["o"] != null then
  xs.for(i =>
    print("${need(a["o"])}")
    b["o"] = null
  )
"##);

refused!(test_narrowing_not_carried_into_while_callback, r##"val a: O = { "o": "x" }
val clob = (): Null =>
  a["o"] = null
  return null
var i = 0
if a["o"] != null then
  while(() =>
    print("${need(a["o"])}")
    clob()
    i = i + 1
    return i < 2
  )
"##);

refused!(test_narrowing_not_carried_into_async_thunk, r##"val a: O = { "o": "x" }
val b = a
if a["o"] != null then
  val p = async(() => need(a["o"]))
  b["o"] = null
  print("${await(p)}")
"##);

refused!(test_narrowing_not_carried_into_inline_while_after_assignment, r##"val a: O = { "o": "x" }
val b = a
var i = 0
a["o"] = "yy"
while(() =>
  print("${need(a["o"])}")
  b["o"] = null
  i = i + 1
  return i < 2
)
"##);

refused!(test_narrowing_dropped_by_call_in_assignment_value, r##"val m: { String: Int32 | Null } = { "a": 1 }
val clob = (): Int32 =>
  m["a"] = null
  return 1
if m["a"] != null then m["a"] = clob() + m["a"]
print("${m}")
"##);

refused!(test_narrowing_dropped_by_call_in_assignment_key, r##"val xs: (Int32 | Null)[] = [1, 2]
val clob = (): Int32 =>
  xs[0] = null
  return 0
if xs[0] != null then xs[clob()] = xs[0] + 1
print("${xs}")
"##);

fn run_prelude(body: &str) -> Vec<String> {
    run(&format!("{PRELUDE}{body}"))
}

#[test]
fn test_narrowing_survives_alias_write_of_non_null_value() {
    let out = run_prelude(r##"val a: O = { "o": "x" }
val b = a
if a["o"] != null then
  b["o"] = "yyy"
  print("${need(a["o"])}")
"##);
    assert_eq!(out, vec!["3"]);
}

#[test]
fn test_narrowing_survives_alias_write_to_another_key() {
    let out = run_prelude(r##"type T = { "o": String | Null, "p": String | Null }
val a: T = { "o": "x", "p": "y" }
val b = a
if a["o"] != null then
  b["p"] = null
  print("${need(a["o"])}")
"##);
    assert_eq!(out, vec!["1"]);
}

#[test]
fn test_map_narrowing_survives_write_to_array() {
    let out = run_prelude(r##"val m: { String: String | Null } = { "k": "abc" }
val xs: (String | Null)[] = ["x"]
if m["k"] != null then
  xs[0] = null
  print("${need(m["k"])}")
"##);
    assert_eq!(out, vec!["3"]);
}

#[test]
fn test_narrowing_used_before_the_alias_write() {
    let out = run_prelude(r##"val a: O = { "o": "x" }
val b = a
if a["o"] != null then
  val n = need(a["o"])
  b["o"] = null
  print("${n}")
"##);
    assert_eq!(out, vec!["1"]);
}

#[test]
fn test_value_read_once_survives_alias_write() {
    let out = run_prelude(r##"val a: O = { "o": "x" }
val b = a
val o = a["o"]
b["o"] = null
if o != null then print("${need(o)}") else print("null")
"##);
    assert_eq!(out, vec!["1"]);
}

#[test]
fn test_assignment_value_reads_the_fact_its_own_write_drops_later() {
    let out = run(r##"import { print } from "std/io"
val m: { String: Int32 | Null } = { "a": 1 }
if m["a"] != null then m["a"] = m["a"] + 1
print("${m}")
"##);
    assert_eq!(out, vec![r##"{"a": 2}"##.to_string()]);
}

#[test]
fn test_array_assignment_value_reads_the_fact_its_own_write_drops_later() {
    let out = run(r##"import { print } from "std/io"
val f = (xs: (Int32 | Null)[], i: Int32): Null =>
  if xs[i] != null then xs[i] = xs[i] + 1
  return null
val ys: (Int32 | Null)[] = [1]
f(ys, 0)
print("${ys}")
"##);
    assert_eq!(out, vec!["[2]".to_string()]);
}

#[test]
fn test_refusal_names_the_dropping_write_and_suggests_reading_once() {
    let src = format!("{PRELUDE}{}", r##"val a: O = { "o": null }
val b = a
a["o"] = "hello"
b["o"] = null
print("${need(a["o"])}")
"##);
    let (ok, msg) = check_source(&src);
    assert!(!ok);
    assert!(msg.contains("this write may set the value to `Null` through another name"), "{msg}");
    assert!(msg.contains("read the value once"), "{msg}");
    assert!(msg.contains("val o = a[\"o\"]"), "{msg}");
}
