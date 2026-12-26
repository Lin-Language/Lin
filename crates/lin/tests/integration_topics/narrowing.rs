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

// A write through another name in a later operand is possible, not certain: the read tests the value.
#[test]
fn test_narrowing_after_and_chain_with_call_is_checked_at_run_time() {
    let src = format!("{PRELUDE}{}", r##"val a: O = { "o": "x" }
val b = a
val clob = (): Boolean =>
  b["o"] = null
  return true
if a["o"] != null && clob() && need(a["o"]) > 0 then print("in") else print("out")
"##);
    let out = run_expect_err(&src);
    assert!(out.contains("`a[\"o\"]` was tested, then changed"), "{out}");
}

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

// A structural `is` on a value with one matching record member keeps the value as that record (#1030).

const SAME: &str = r##"import { print } from "std/io"
import { length } from "std/array"
type User = { "name": String | Null }
type Named = { "name": String }
val need = (s: String): Int32 => length(s)
"##;

fn run_same(body: &str) -> Vec<String> {
    run(&format!("{SAME}{body}"))
}

fn refused_same(body: &str) -> String {
    let (ok, msg) = check_source(&format!("{SAME}{body}"));
    assert!(!ok, "accepted:\n{body}");
    msg
}

#[test]
fn test_is_on_a_map_reads_the_map() {
    let out = run(r##"import { print } from "std/io"
type Named = { "name": String }
val m: { String: String | Null } = { "name": "Al" }
match m
  is Named => print("in ${m["name"]}")
  else => print("else")
"##);
    assert_eq!(out, vec!["in Al"]);
}

#[test]
fn test_is_on_a_map_write_reaches_the_map() {
    let out = run(r##"import { print } from "std/io"
type Named = { "name": String }
val m: { String: String | Null } = { "name": "Al" }
match m
  is Named =>
    m["name"] = "viaMap"
    print("in ${m["name"]}")
  else => print("else")
print("after ${m["name"]}")
"##);
    assert_eq!(out, vec!["in viaMap", "after viaMap"]);
}

#[test]
fn test_nested_nullable_record_field_tightened_on_a_plain_record() {
    let out = run(r##"import { print } from "std/io"
type In = { "a": Int32 | Null }
type InS = { "a": Int32 }
type R = { "p": Int32, "x": In | Null, "ys": (String | Null)[] }
type T = { "x": InS, "ys": String[] }
val r0: R = { "p": 1, "x": { "a": 3 }, "ys": ["e"] }
val g = (r: R): Null =>
  match r
    is T =>
      val v: Int32 = r["x"]["a"] + 1
      print("${v} ${r["ys"]}")
    else => print("else")
  return null
g(r0)
"##);
    assert_eq!(out, vec!["4 [\"e\"]"]);
}

#[test]
fn test_sum_field_tightened_to_one_variant_on_a_plain_record() {
    let out = run(r##"import { print } from "std/io"
type Circle = { "k": "c", "r": Int32 }
type Sq = { "k": "s", "w": Int32 }
type Shape = Circle | Sq
type R = { "p": Int32, "x": Shape, "q": Int32 }
type T = { "x": Circle }
val r0: R = { "p": 1, "x": { "k": "c", "r": 6 }, "q": 2 }
val g = (r: R): Null =>
  match r
    is T =>
      val v = r["x"]
      print("${v["r"]}")
    else => print("else")
  return null
g(r0)
"##);
    assert_eq!(out, vec!["6"]);
}

#[test]
fn test_field_read_as_the_tested_type_through_the_value() {
    let out = run_same(r##"val user: User | Int32 = { "name": "Al" }
match user
  is Named =>
    val n: String = user["name"]
    print("${n} ${need(user["name"])}")
  else => print("else")
"##);
    assert_eq!(out, vec!["Al 2"]);
}

#[test]
fn test_write_through_the_value_changes_the_real_record() {
    let out = run_same(r##"val w0: User = { "name": "Al" }
val any: User | Int32 = w0
match any
  is Named =>
    any["name"] = "Zed"
    print("in ${need(any["name"])}")
  else => print("else")
print("after ${w0["name"]}")
"##);
    assert_eq!(out, vec!["in 3", "after Zed"]);
}

#[test]
fn test_write_on_a_plain_record_keeps_the_record() {
    let out = run_same(r##"val user: User = { "name": "Al" }
match user
  is Named =>
    val n: String = user["name"]
    user["name"] = "Bob"
    print("${n} ${need(user["name"])}")
  else => print("else")
print("after ${user["name"]}")
"##);
    assert_eq!(out, vec!["Al 3", "after Bob"]);
}

#[test]
fn test_write_through_a_closure_reaches_the_record() {
    let out = run_same(r##"val w0: User = { "name": "Al" }
val any: User | Int32 = w0
match any
  is Named =>
    val f = (): Null =>
      any["name"] = "viaClosure"
      return null
    f()
  else => print("else")
print("after ${w0["name"]}")
"##);
    assert_eq!(out, vec!["after viaClosure"]);
}

#[test]
fn test_write_in_a_loop_reaches_the_record() {
    let out = run_same(r##"import { for, range } from "std/iter"
val w0: User = { "name": "a" }
val any: User | Int32 = w0
match any
  is Named =>
    range(0, 3).for(i => any["name"] = "n${i}")
  else => print("else")
print("after ${w0["name"]}")
"##);
    assert_eq!(out, vec!["after n2"]);
}

#[test]
fn test_var_value_reads_and_writes() {
    let out = run_same(r##"var u: User | Int32 = { "name": "Al" }
match u
  is Named =>
    u["name"] = "viaVar"
    print("${need(u["name"])}")
  else => print("else")
print("after ${u["name"]}")
"##);
    assert_eq!(out, vec!["6", "after viaVar"]);
}

#[test]
fn test_reassigning_the_var_drops_the_fact() {
    let msg = refused_same(r##"var u: User | Int32 = { "name": "Al" }
match u
  is Named =>
    u = { "name": null }
    print("${need(u["name"])}")
  else => print("else")
"##);
    assert!(msg.contains("String | Null"), "{msg}");
}

#[test]
fn test_write_through_another_name_drops_the_fact() {
    let msg = refused_same(r##"val w0: User = { "name": "Al" }
val any: User | Int32 = w0
match any
  is Named =>
    w0["name"] = null
    print("${need(any["name"])}")
  else => print("else")
"##);
    assert!(msg.contains("through another name"), "{msg}");
}

#[test]
fn test_write_of_a_value_inside_the_fact_keeps_it() {
    let out = run_same(r##"val w0: User = { "name": "Al" }
val any: User | Int32 = w0
match any
  is Named =>
    w0["name"] = "Cy"
    print("${need(any["name"])}")
  else => print("else")
"##);
    assert_eq!(out, vec!["2"]);
}

#[test]
fn test_write_to_another_field_keeps_the_fact() {
    let out = run(r##"import { print } from "std/io"
import { length } from "std/array"
type U2 = { "name": String | Null, "age": Int32 | Null }
type N2 = { "name": String, "age": Int32 }
val u: U2 | String = { "name": "Al", "age": 3 }
match u
  is N2 =>
    u["age"] = 4
    print("${length(u["name"])} ${u["age"] + 1}")
  else => print("else")
"##);
    assert_eq!(out, vec!["2 5"]);
}

#[test]
fn test_call_to_a_user_function_drops_the_fact_and_the_error_names_it() {
    let msg = refused_same(r##"val touch = (): Null => null
val user: User | Int32 = { "name": "Al" }
match user
  is Named =>
    touch()
    print("${need(user["name"])}")
  else => print("else")
"##);
    assert!(msg.contains("this call may change the value"), "{msg}");
}

#[test]
fn test_read_only_library_calls_keep_the_facts() {
    let out = run_same(r##"val user: User | Int32 = { "name": "Al" }
match user
  is Named =>
    print("hi")
    print("${length(user["name"])}")
    print("${need(user["name"])}")
  else => print("else")
"##);
    assert_eq!(out, vec!["hi", "2", "2"]);
}

#[test]
fn test_whole_value_converts_while_the_facts_hold() {
    let out = run_same(r##"val greet = (n: Named): Int32 => need(n["name"])
val user: User | Int32 = { "name": "Al" }
match user
  is Named =>
    val n: Named = user
    print("${greet(user)} ${n["name"]}")
  else => print("else")
"##);
    assert_eq!(out, vec!["2 Al"]);
}

#[test]
fn test_whole_value_is_refused_after_a_user_call_and_names_it() {
    let msg = refused_same(r##"val greet = (n: Named): Int32 => need(n["name"])
val user: User | Int32 = { "name": "Al" }
match user
  is Named =>
    print("${greet(user)}")
    print("${greet(user)}")
  else => print("else")
"##);
    assert!(msg.contains("this call may change the value"), "{msg}");
}

#[test]
fn test_if_and_early_return_and_and_keep_the_facts() {
    let out = run_same(r##"val f = (u: User | Int32): Int32 =>
  if !(u is Named) then return -1
  return need(u["name"])
val g = (u: User | Int32): Int32 => if u is Named && u["name"] != "x" then need(u["name"]) else 0
val h = (u: User | Int32): Int32 => if u is Named then need(u["name"]) else 0
print("${f({ "name": "Al" })} ${f({ "name": null })} ${f(3)} ${g({ "name": "Bob" })} ${h({ "name": "Cy" })}")
"##);
    assert_eq!(out, vec!["2 -1 -1 3 2"]);
}

#[test]
fn test_when_guard_sees_the_facts() {
    let out = run_same(r##"val u: User | Int32 = { "name": "Al" }
val r = match u
  is Named when length(u["name"]) > 1 => 1
  else => 0
print("${r}")
"##);
    assert_eq!(out, vec!["1"]);
}

#[test]
fn test_union_with_error_and_null() {
    let out = run_same(r##"val r: User | Error | Null = { "name": "Al" }
match r
  is Named =>
    r["name"] = "viaErr"
    print("in ${need(r["name"])}")
  is Error => print("err")
  else => print("else")
match r
  is User => print("after ${r["name"]}")
  else => print("else")
val n: User | Int32 | Null = { "name": "Al" }
match n
  is Named =>
    n["name"] = "viaNull"
    print("in ${need(n["name"])}")
  else => print("else")
match n
  is User => print("after ${n["name"]}")
  else => print("else")
"##);
    assert_eq!(out, vec!["in 6", "after viaErr", "in 7", "after viaNull"]);
}

#[test]
fn test_write_through_an_exact_member_of_a_boxed_union_reaches_the_record() {
    let out = run(r##"import { print } from "std/io"
type P = { "x": Int32, "y": Int32 }
val a: P | Int32 = { "x": 1, "y": 2 }
match a
  is P =>
    a["x"] = 5
    print("in ${a["x"]}")
  else => print("else")
match a
  is P => print("after ${a["x"]}")
  else => print("else")
"##);
    assert_eq!(out, vec!["in 5", "after 5"]);
}

#[test]
fn test_write_through_a_member_of_two_record_types_reaches_the_record() {
    let out = run_same(r##"type Other = { "id": Int32 }
val r: User | Other = { "name": "Al" }
match r
  is User =>
    r["name"] = "written"
    print("in ${r["name"]}")
  else => print("else")
match r
  is User => print("after ${r["name"]}")
  else => print("else")
"##);
    assert_eq!(out, vec!["in written", "after written"]);
}

#[test]
fn test_write_through_an_anyval_narrowing_reaches_the_value() {
    let out = run_same(r##"val f = (v: AnyVal): Null =>
  match v
    is Named =>
      v["name"] = "viaAny"
      print("in ${v["name"]}")
    else => print("else")
  return null
val w0: User = { "name": "Al" }
f(w0)
print("after ${w0["name"]}")
"##);
    assert_eq!(out, vec!["in viaAny", "after viaAny"]);
}

#[test]
fn test_nested_field_facts_and_writes() {
    let out = run(r##"import { print } from "std/io"
type In = { "a": Int32 | Null }
type InS = { "a": Int32 }
type R = { "x": In | Null, "q": Int32 }
type T = { "x": InS }
val r: R | String = { "x": { "a": 3 }, "q": 1 }
match r
  is T =>
    val n: Int32 = r["x"]["a"] + 1
    r["x"]["a"] = 9
    print("${n} ${r["x"]["a"] + 1}")
  else => print("else")
match r
  is R => print("after ${r["x"]["a"]}")
  else => print("else")
"##);
    assert_eq!(out, vec!["4 10", "after 9"]);
}

macro_rules! field_pair {
    ($name:ident, $r:expr, $t:expr, $lit:expr, $read:expr, $expect:expr) => {
        #[test]
        fn $name() {
            let src = format!(
                "import {{ print }} from \"std/io\"\ntype R = {{ \"p\": Int32, \"x\": {}, \"q\": Int32 }}\ntype T = {{ \"x\": {} }}\nval r: R | String = {{ \"p\": 1, \"x\": {}, \"q\": 2 }}\nmatch r\n  is T =>\n    print(\"${{{}}}\")\n  else => print(\"else\")\n",
                $r, $t, $lit, $read
            );
            assert_eq!(run(&src), vec![$expect.to_string()]);
        }
    };
}

field_pair!(test_field_pair_string_or_int, "String | Int32", "String", "\"str\"", "r[\"x\"]", "str");
field_pair!(test_field_pair_int_or_string, "Int32 | String", "Int32", "7", "r[\"x\"] + 1", "8");
field_pair!(test_field_pair_int_or_null, "Int32 | Null", "Int32", "8", "r[\"x\"] + 1", "9");
field_pair!(test_field_pair_float_or_null, "Float64 | Null", "Float64", "2.5", "r[\"x\"] + 1.0", "3.5");
field_pair!(test_field_pair_int64_or_string, "Int64 | String", "Int64", "9i64", "r[\"x\"] + 1", "10");
field_pair!(test_field_pair_literal, "String", "\"a\" | \"b\"", "\"a\"", "r[\"x\"]", "a");
field_pair!(test_field_pair_bool_or_null, "Boolean | Null", "Boolean", "true", "r[\"x\"]", "true");
field_pair!(test_field_pair_three_members, "String | Int32 | Null", "String", "\"s3\"", "r[\"x\"]", "s3");
field_pair!(test_field_pair_array_or_null, "String[] | Null", "String[]", "[\"e\"]", "r[\"x\"]", "[\"e\"]");
field_pair!(test_field_pair_float32_or_int, "Float32 | Int32", "Float32", "1.5", "r[\"x\"]", "1.5");

#[test]
fn test_a_replaced_library_function_drops_the_facts() {
    let body = r##"import { join } from "std/string"
val user: User | Int32 = { "name": "Al" }
match user
  is Named =>
    print(join(["a"], ","))
    print("${need(user["name"])}")
  else => print("else")
"##;
    assert_eq!(run_same(body), vec!["a", "2"]);
    let msg = refused_same(&format!("{body}replace join = (a: String[], sep: String): String => \"m\"\n"));
    assert!(msg.contains("this call may change the value"), "{msg}");
}

#[test]
fn test_write_through_a_narrowed_array_element_keeps_the_borrowed_array_alive() {
    let out = run_rc_exact(r##"import { print } from "std/io"
import { for } from "std/iter"
type Leg = { "origin": String, "destination": String }
type Transfer = Leg & { "duration": Int32 }
type TimetableLeg = Leg & { "tripId": String, "n": Int32 }
type AnyLeg = Transfer | TimetableLeg
type Journey = { "legs": AnyLeg[], "dep": Int32 }
val setDefaultTrip = (results: Journey[]): Null =>
  results.for(journey =>
    journey["legs"].for(leg =>
      match leg
        is TimetableLeg =>
          leg["tripId"] = "1"
        else =>
          null
    )
  )
val leg: TimetableLeg = { "origin": "a", "destination": "b", "tripId": "x", "n": 1 }
val js: Journey[] = [{ "legs": [leg, leg], "dep": 1 }]
setDefaultTrip(js)
print("${js[0]["legs"][1]["tripId"]}")
"##);
    assert_eq!(out, vec!["1"]);
}

#[test]
fn test_writes_through_anyval_map_and_union_narrowings_pass_the_exact_verifier() {
    let out = run_rc_exact(r##"import { print } from "std/io"
type User = { "name": String | Null }
type Named = { "name": String }
type Other = { "id": Int32 }
val viaAny = (v: AnyVal): Null =>
  match v
    is Named =>
      v["name"] = "any"
    else => null
  return null
val m: { String: String | Null } = { "name": "Al" }
match m
  is Named => m["name"] = "map"
  else => print("else")
val r: User | Other = { "name": "Al" }
match r
  is User => r["name"] = "union"
  else => print("else")
val w: User = { "name": "Al" }
viaAny(w)
print("${w["name"]} ${m["name"]}")
match r
  is User => print("${r["name"]}")
  else => print("else")
"##);
    assert_eq!(out, vec!["any map", "union"]);
}

#[test]
fn test_a_null_test_fact_survives_a_read_only_library_call() {
    let out = run_same(r##"val u: User = { "name": "Al" }
if u["name"] != null then
  print("hi")
  print("${need(u["name"])}")
"##);
    assert_eq!(out, vec!["hi", "2"]);
}

#[test]
fn test_an_assignment_fact_ends_at_any_call() {
    let msg = refused_same(r##"val u: User = { "name": null }
u["name"] = "Al"
print("hi")
print("${need(u["name"])}")
"##);
    assert!(msg.contains("String | Null"), "{msg}");
}

#[test]
fn test_is_on_an_inline_record_parameter_keeps_the_callers_record() {
    let out = run(r##"import { print } from "std/io"
import { length } from "std/array"
type User = { "name": String | Null }
type Wide = { "name": String | Null, "age": Int32 }
type Named = { "name": String }
val need = (s: String): Int32 => length(s)
val f = (u: { "name": String | Null }): Int32 =>
  match u
    is Named =>
      u["name"] = "Bob"
      val n: String = u["name"]
      return need(u["name"]) + need(n)
    else => return -1
val g = (u: { "name": String | Null } | Int32): Int32 =>
  match u
    is Named =>
      u["name"] = "Zed"
      return need(u["name"])
    else => return -1
val exact: User = { "name": "Al" }
val wide: Wide = { "name": "Al", "age": 3 }
val wide2: Wide = { "name": null, "age": 3 }
print("${f(exact)} ${exact["name"]}")
print("${f(wide)} ${wide["name"]}")
print("${f(wide2)} ${wide2["name"]} ${wide2["age"]}")
print("${g(exact)} ${exact["name"]}")
print("${g(wide)} ${wide["name"]}")
"##);
    assert_eq!(out, vec!["6 Bob", "6 Bob", "-1 null 3", "3 Zed", "3 Zed"]);
}

/// #1037: `val v = value` inside a structural `is` arm of a boxed value shares the stored record when
/// `v` is written, whatever layout the box holds.
#[test]
fn test_val_alias_of_a_narrowed_boxed_value_shares_it() {
    let src = r##"import { print } from "std/io"
type User = { "name": String | Null }
type Named = { "name": String }
type Wide = { "name": String, "age": Int32 }
val wd: Wide = { "name": "Al", "age": 1 }
val viaAny = (w: AnyVal): Null =>
  match w
    is Named =>
      val v = w
      v["name"] = "Fy"
      print("${v["name"]} ${w["name"]}")
    else => print("else")
  return null
viaAny(wd)
print(wd["name"])
val several = (w: Wide | User): Null =>
  match w
    is Named =>
      val v = w
      v["name"] = "Hu"
      print("${v["name"]} ${w["name"]}")
    else => print("else")
  return null
several(wd)
print(wd["name"])
val lit: User | Int32 = { "name": "Al" }
match lit
  is Named =>
    val v = lit
    v["name"] = "Bob"
    print("${v["name"]} ${lit["name"]}")
  else => print("else")
"##;
    assert_eq!(run(src), &["Fy Fy", "Fy", "Hu Hu", "Hu", "Bob Bob"]);
}

/// #1037: a record that flows into a union holds the caller's own record, at every place a value flows
/// in, so narrowing to a member and writing through an alias of it reaches the caller's record.
#[test]
fn test_record_boxed_into_a_union_stays_the_callers_record() {
    let hd = r##"import { print } from "std/io"
import { push, set } from "std/array"
import { map } from "std/iter"
type User = { "name": String, "age": Int32 }
type Named = { "name": String }
type H = { "f": Named | Int32 }
val acc: User = { "name": "Al", "age": 3 }
val tail = (e: Named | Int32): Null =>
  match e
    is Named =>
      val v = e
      v["name"] = "Bob"
      print("${v["name"]} ${e["name"]} ${acc["name"]}")
    else => print("else")
  return null
"##;
    let sites = [
        "val e: Named | Int32 = acc\ntail(e)\n",
        "val a: (Named | Int32)[] = [acc]\ntail(a[0])\n",
        "val a: (Named | Int32)[] = []\npush(a, acc)\ntail(a[0])\n",
        "val a: (Named | Int32)[] = []\na.push(acc)\ntail(a[0])\n",
        "val a: (Named | Int32)[] = [1]\nset(a, 0, acc)\ntail(a[0])\n",
        "val h: H = { \"f\": acc }\ntail(h[\"f\"])\n",
        "val h: H = { \"f\": 1 }\nh[\"f\"] = acc\ntail(h[\"f\"])\n",
        "val mk = (): Named | Int32 => acc\ntail(mk())\n",
        "var x: Named | Int32 = 1\nx = acc\ntail(x)\n",
        "val c = acc[\"age\"] > 1\nval e: Named | Int32 = if c then acc else 1\ntail(e)\n",
        "val a: (Named | Int32)[] = [1].map((i): Named | Int32 => acc)\ntail(a[0])\n",
    ];
    for site in sites {
        assert_eq!(run(&format!("{hd}{site}")), &["Bob Bob Bob"], "{site}");
    }
}

/// #1037: a write that would go to a copy of the narrowed value is a compile error.
#[test]
fn test_write_to_a_copy_of_a_narrowed_value_is_refused() {
    let err = run_expect_err(r##"import { print } from "std/io"
type User = { "name": String | Null }
type Named = { "name": String }
val rename = (n: Named): Null =>
  n["name"] = "Bob"
  return null
val user: User | Int32 = { "name": "Al" }
match user
  is Named => rename(user)
  else => print("else")
"##);
    assert!(err.contains("would not reach"), "{err}");
}

/// #1037: a record handed to a union parameter whose named member it fits stays the caller's record, so a
/// write through the parameter reaches it.
#[test]
fn test_write_through_a_union_parameter_reaches_the_callers_record() {
    let out = run(r##"import { print } from "std/io"
type User = { "name": String, "age": Int32 }
type Named = { "name": String }
val user: User = { "name": "Al", "age": 3 }
val ru = (x: Named | Int32): Null =>
  match x
    is Named => x["name"] = "Bob"
    else => null
  return null
ru(user)
print(user["name"])
"##);
    assert_eq!(out, &["Bob"]);
}

// #1208: a list of records an `is` test proves is converted where it goes into a union too.
#[test]
fn test_a_list_of_records_proven_by_is_is_converted_into_a_union() {
    let out = run(r#"
import { print } from "std/io"
import { push } from "std/array"
type R = { "x": Int32, "k": String }
type W = { "x": Int32, "k": String | Null }
type H = { "f": R[] | Int32 }
val w: W = { "x": 1, "k": "a" }
val l: W[] = [w]
val give = (v: AnyVal): R[] | Int32 =>
  if v is R[] then return v
  return 0
val take = (u: R[] | Int32) => u
val f = (v: AnyVal) =>
  if v is R[] then
    val u: R[] | Int32 = v
    val h: H = { "f": v }
    val a: (R[] | Int32)[] = [v]
    val m: { String: R[] | Int32 } = {}
    m["z"] = v
    a.push(v)
    val t = take(v)
    val r = give(v)
    w["k"] = null
    print("${u} ${h} ${a} ${m} ${t} ${r}")
f(l)
"#);
    let c = r#"[{"x": 1, "k": "a"}]"#;
    assert_eq!(out, [format!(r#"{c} {{"f": {c}}} [{c}, {c}] {{"z": {c}}} {c} {c}"#)]);
}

// #1208: a list or map declared wider than an `is` test asks for is copied, so that what its owner
// stores later never reaches the narrowed name.
#[test]
fn test_a_container_declared_wider_than_the_is_test_is_copied() {
    // (the owner's type, the type tested, what the owner stores afterwards)
    let cases = [
        ("{ String: Int32 | String }", "{ String: Int32 }", r#"m["q"] = "s""#),
        ("{ String: W }", "{ String: R }", r#"m["q"] = w"#),
        ("{ String: W[] }", "{ String: R[] }", r#"m["q"] = [w]"#),
        ("{ String: { String: W } }", "{ String: { String: R } }", r#"m["q"] = { "a": w }"#),
        ("{ String: W | Int32 }", "{ String: R | Int32 }", r#"m["q"] = w"#),
        ("(String | Int32)[]", "String[]", "m.push(5)"),
        ("(String | Int32)[][]", "String[][]", "m.push([5])"),
        ("{ String: String | Int32 }[]", "{ String: String }[]", r#"m.push({ "q": 5 })"#),
    ];
    for (owner, tested, store) in cases {
        let empty = if owner.ends_with(']') { "[]" } else { "{}" };
        let program = |held: &str, target: &str| {
            format!(
                r#"
import {{ print }} from "std/io"
import {{ push }} from "std/array"
type R = {{ "x": Int32, "k": String }}
type W = {{ "x": Int32, "k": String | Null }}
val w: W = {{ "x": 1, "k": null }}
val m: {owner} = {empty}
val f = (v: AnyVal) =>
  if v is {tested} then
    val u: {target} = {held}
    {store}
    print("${{u}}")
f(m)
"#
            )
        };
        assert_eq!(run(&program("v", tested)), [empty], "{owner} as {tested}");
        assert_eq!(run(&program("v", &format!("{tested} | Null"))), [empty], "{owner} as {tested} | Null");
    }
}

// What no shape describes (a discriminated union, a tuple, a container in a record held in a map) is
// copied, so a write by the typed owner afterwards is not seen.
#[test]
fn test_an_owner_write_after_the_test_is_not_seen_where_a_shape_cannot_tell() {
    // (the owner's type, the type tested, the owner's value, the owner's write, the read)
    let cases = [
        ("{ String: A | B | C }", "{ String: A | B }", r#"{ "q": a }"#, r#"m["q"] = c"#, r#"u["q"]"#),
        ("(A | B | C)[]", "(A | B)[]", "[a]", "m.push(c)", "u"),
        ("{ String: (A | B | C)[] }", "{ String: (A | B)[] }", r#"{ "q": [a] }"#, r#"m["q"] = [c]"#, "u"),
        ("[(String | Int32)[], Int32]", "[String[], Int32]", r#"[["s"], 1]"#, "val o = m[0]\n    o.push(5)", "u[0]"),
        ("[{ String: String | Int32 }, Int32]", "[{ String: String }, Int32]", r#"[{ "q": "s" }, 1]"#, "val o = m[0]\n    o[\"q\"] = 5", "u[0]"),
        (r#"[{ "f": String | Int32 }, Int32]"#, r#"[{ "f": String }, Int32]"#, r#"[{ "f": "s" }, 1]"#, "val o = m[0]\n    o[\"f\"] = 5", "u[0]"),
        (r#"[[{ "f": String | Int32 }, Int32], Int32]"#, r#"[[{ "f": String }, Int32], Int32]"#, r#"[[{ "f": "s" }, 1], 2]"#, "val t = m[0]\n    val o = t[0]\n    o[\"f\"] = 5", "u[0]"),
        (r#"{ String: { "f": (String | Int32)[] } }"#, r#"{ String: { "f": String[] } }"#, r#"{ "q": { "f": ["s"] } }"#, "val o = m[\"q\"]\n    if o != null then o[\"f\"].push(5)", "u"),
        (r#"{ "a": (String | Int32)[] }"#, "{ String: String[] }", r#"{ "a": ["s"] }"#, "m[\"a\"].push(5)", "u"),
    ];
    // `is [..]` written out is a list pattern, so the type tested is named.
    for (owner, tested, value, write, read) in cases {
        let program = format!(
            r#"
import {{ print }} from "std/io"
import {{ push }} from "std/array"
type A = {{ "t": "a", "s": String }}
type B = {{ "t": "b", "n": Int32 }}
type C = {{ "t": "c", "s": Int32 }}
val a: A = {{ "t": "a", "s": "s" }}
val c: C = {{ "t": "c", "s": 5 }}
type Tested = {tested}
val m: {owner} = {value}
val f = (v: AnyVal) =>
  if v is Tested then
    val u: Tested = v
    print("${{{read}}}")
    {write}
    print("${{{read}}}")
f(m)
"#
        );
        let out = run(&program);
        assert_eq!(out.len(), 2, "{owner} as {tested}: {out:?}");
        assert_eq!(out[0], out[1], "{owner} as {tested}");
    }
}

// A record entry that is parsed data can change under its owner, so it is copied too.
#[test]
fn test_parsed_records_in_a_map_are_copied_by_the_is_test() {
    let program = |body: &str| {
        format!(
            r#"
import {{ print }} from "std/io"
type R = {{ "x": Int32, "k": String }}
val inner: AnyVal = {{ "x": 1, "k": "a" }}
val data: AnyVal = {{ "q": inner }}
val f = (v: AnyVal) =>
  if v is {{ String: R }} then
    val u: {{ String: R }} = v
{body}
f(data)
"#
        )
    };
    assert_eq!(run(&program("    inner[\"k\"] = null\n    print(\"${u}\")")), [r#"{"q": {"x": 1, "k": "a"}}"#]);
    let err = run_expecting_fault(&program("    u[\"n\"] = { \"x\": 2, \"k\": \"b\" }"));
    assert!(err.contains("fromJson"), "{err}");
    let err = run_expecting_fault(&program("    val r = u[\"q\"]\n    if r != null then r[\"x\"] = 9"));
    assert!(err.contains("fromJson"), "{err}");
}

// A container that accepts no more than the test asks for is shared, and stays writable.
#[test]
fn test_a_container_that_fits_the_is_test_is_shared() {
    let out = run(r#"
import { print } from "std/io"
import { push } from "std/array"
type R = { "x": Int32, "k": String }
val typed: { String: R } = { "q": { "x": 1, "k": "a" } }
val strs: String[] = ["a"]
val shapeless: AnyVal = { "a": 1 }
val f = (v: AnyVal) =>
  if v is { String: R } then
    val u: { String: R } = v
    u["n"] = { "x": 2, "k": "b" }
val g = (v: AnyVal) =>
  if v is String[] then
    val u: String[] = v
    u.push("z")
val h = (v: AnyVal) =>
  if v is { String: Int32 } then
    val u: { String: Int32 } = v
    u["b"] = 2
f(typed)
g(strs)
h(shapeless)
print("${typed} ${strs} ${shapeless}")
"#);
    assert_eq!(out, [r#"{"q": {"x": 1, "k": "a"}, "n": {"x": 2, "k": "b"}} ["a", "z"] {"a": 1, "b": 2}"#]);
}

// Read back at the very type it was declared with, a container is the owner's own: writes through
// either name are seen by both.
#[test]
fn test_a_value_tested_at_its_declared_type_is_shared_and_writable() {
    let out = run(r#"
import { print } from "std/io"
import { push, set } from "std/array"
type A = { "t": "a", "x": Int32 }
type B = { "t": "b", "y": String }
val any = (v: AnyVal): AnyVal => v

val xs: (A | B)[] = [{ "t": "a", "x": 1 }]
val a = any(xs)
if a is (A | B)[] then
  val t: (A | B)[] = a
  t.push({ "t": "b", "y": "z" })
  t[0] = { "t": "b", "y": "w" }
print(xs)

val m: { String: A | B } = {}
val b = any(m)
if b is { String: A | B } then
  val t: { String: A | B } = b
  t["k"] = { "t": "a", "x": 2 }
print(m)

val ts: [(Int32 | String)[], Int32] = [[1], 2]
val c = any(ts)
if c is [(Int32 | String)[], Int32] then
  val u: [(Int32 | String)[], Int32] = c
  val inner = u[0]
  inner.push("s")
print(ts)
"#);
    assert_eq!(out, [
        r#"[{"t": "b", "y": "w"}, {"t": "b", "y": "z"}]"#,
        r#"{"k": {"t": "a", "x": 2}}"#,
        r#"[[1, "s"], 2]"#,
    ]);
}

// Every write that changes a list in place faults on a read-only copy, whatever its storage.
#[test]
fn test_a_write_to_a_copied_list_is_never_lost() {
    for (narrow, wide, seed, new) in [
        ("Int8", "Int8 | String", "1", "2"),
        ("UInt16", "UInt16 | String", "1", "2"),
        ("Int32", "Int32 | String", "1", "2"),
        ("Float64", "Float64 | String", "1.5", "2.5"),
        ("Boolean", "Boolean | String", "true", "false"),
        ("String", "String | Int32", r#""a""#, r#""b""#),
    ] {
        let swap = "val u = t[0]\n  t[0] = t[0]\n  t[0] = u";
        for write in ["t.push(e)", "t[0] = e", "t.set(0, e)", swap] {
            let err = run_expecting_fault(&format!(
                r#"
import {{ push, set }} from "std/array"
val any = (v: AnyVal): AnyVal => v
val xs: ({wide})[] = [{seed}]
val a = any(xs)
if a is ({narrow})[] then
  val t: ({narrow})[] = a
  val e: {narrow} = {new}
  {write}
"#
            ));
            assert!(err.contains("fromJson"), "{narrow} {write}: {err}");
        }
    }
}

// `if m[k] == null then m[k] = v` leaves `m[k]` non-null on both paths (#1169).
#[test]
fn test_get_or_create_narrows_after_the_paths_meet() {
    let src = r#"import { print } from "std/io"
import { push } from "std/array"
type R = { "n": Int32 }
type Shape = { "kind": "ci", "r": Int32 } | { "kind": "sq", "s": Int32 }

val area = (s: Shape | Null): Int32 =>
  return match s
    is Null => -1
    else => 1

val run = (m: { String: Int32[] }, rs: { Int32: R }, nest: { String: { String: Int32 } }, o: { "m": { String: Int32 | String } }, shapes: { String: Shape }, k: String, i: Int32): Null =>
  if m[k] == null then m[k] = []
  m[k].push(1)
  if m[k] is Null then m[k] = []
  m[k].push(2)
  match m[k]
    is Null => m[k] = []
    else => null
  m[k].push(3)
  if rs[i] == null then rs[i] = { "n": 0 }
  rs[i]["n"] = rs[i]["n"] + 5
  if nest[k] == null then nest[k] = {}
  if nest[k][k] == null then nest[k][k] = 0
  nest[k][k] = nest[k][k] + 2
  if o["m"][k] == null then o["m"][k] = "a"
  val v: Int32 | String = o["m"][k]
  if shapes[k] == null then shapes[k] = { "kind": "sq", "s": 2 }
  val s: Shape = shapes[k]
  print("${m[k]} ${rs[i]} ${nest[k]} ${v} ${area(shapes[k])} ${area(s)} ${m[k] ?? []}")

run({}, {}, {}, { "m": {} }, {}, "x", 4)
"#;
    assert_eq!(run(src), vec!["[1, 2, 3] {\"n\": 5} {\"x\": 2} a 1 1 [1, 2, 3]"]);
}

macro_rules! still_nullable {
    ($name:ident, $body:expr) => {
        #[test]
        fn $name() {
            let src = format!(
                "import {{ print }} from \"std/io\"\nimport {{ push }} from \"std/array\"\ntype M = {{ String: Int32[] | Null }}\nval f = (m: M, k: String, j: String): Null =>\n{}\n",
                $body
            );
            let (ok, msg) = check_source(&src);
            assert!(!ok, "a narrowing that no longer holds was accepted:\n{src}");
            assert!(msg.contains("Null"), "expected a nullability error, got: {msg}");
        }
    };
}

still_nullable!(test_call_after_get_or_create_drops_it, "  if m[k] == null then m[k] = []\n  f(m, k, j)\n  m[k].push(1)");
still_nullable!(test_alias_write_after_get_or_create_drops_it, "  val n = m\n  if m[k] == null then m[k] = []\n  if j == \"y\" then n[k] = null\n  m[k].push(1)");
still_nullable!(test_rekeying_after_get_or_create_drops_it, "  var q = k\n  if m[q] == null then m[q] = []\n  q = j\n  m[q].push(1)");
still_nullable!(test_closure_after_get_or_create_does_not_see_it, "  if m[k] == null then m[k] = []\n  val c = (): Null => m[k].push(1)\n  c()");
still_nullable!(test_assignment_on_one_path_only_does_not_narrow, "  if j == \"y\" then m[k] = []\n  m[k].push(1)");
still_nullable!(test_assignment_in_one_match_arm_does_not_narrow, "  match j\n    is \"y\" => m[k] = []\n    else => null\n  m[k].push(1)");
still_nullable!(test_right_of_and_does_not_narrow_what_follows, "  val y = j == \"y\" && m[k] != null\n  m[k].push(1)");
still_nullable!(test_default_of_coalesce_does_not_narrow_what_follows, "  val y = m[j] ?? (m[k] = [1])\n  m[k].push(1)");
still_nullable!(test_call_in_a_match_guard_drops_it_for_later_arms, "  if m[k] == null then m[k] = []\n  match j\n    is \"y\" when f(m, k, j) == null => null\n    else => m[k].push(1)");

const UNION_PRELUDE: &str = r##"import { print } from "std/io"
type C = { "kind": "c", "r": Int32 }
type Q = { "kind": "q", "w": Int32 }
type S = C | Q
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex | Null }
type Ex = Num | Neg
"##;

// #1225: a narrowed union read from a map passed the map's box on as a sum node.
#[test]
fn test_a_write_through_a_narrowed_union_map_read_reaches_the_map() {
    for value in ["S", "S | Null"] {
        let src = format!(
            r##"{UNION_PRELUDE}val setS = (s: S): Null => match s
  is C => s["r"] = 9
  is Q => s["w"] = 9
val m: {{ String: {value} }} = {{ "b": {{ "kind": "q", "w": 1 }} }}
if m["b"] != null then setS(m["b"])
print(m)
"##
        );
        let want = [r#"{"b": {"kind": "q", "w": 9}}"#];
        if let Some(out) = run_asan_case(&src, true, true) {
            assert_eq!(out, want, "{value}");
        }
    }
}

// A test may not change the storage of a list its owner declared wider.
#[test]
fn test_a_test_leaves_the_owner_able_to_write() {
    for (owner, tested, value, write, expected) in [
        (r#"{ "xs": (Int32 | String)[] }"#, r#"{ "xs": Int32[] }"#, r#"{ "xs": [1] }"#, r#"m["xs"][0] = "s""#, r#"{"xs": ["s"]}"#),
        ("{ String: (Int32 | String)[] }", "{ String: Int32[] }", r#"{ "q": [1] }"#, r#"m["q"] = ["s"]"#, r#"{"q": ["s"]}"#),
        ("[(Int32 | String)[], Int32]", "[Int32[], Int32]", "[[1], 2]", "val o = m[0]\no.push(\"s\")", r#"[[1, "s"], 2]"#),
    ] {
        let out = run(&format!(
            r#"
import {{ print }} from "std/io"
import {{ push }} from "std/array"
val any = (v: AnyVal): AnyVal => v
val m: {owner} = {value}
val a = any(m)
print(a is {tested})
{write}
print(m)
"#
        ));
        assert_eq!(out[1], expected, "{owner} is {tested}");
    }
}

// #1225
#[test]
fn test_a_narrowed_union_map_read_is_read_as_itself_by_a_callee() {
    let src = format!(
        r##"{UNION_PRELUDE}val show = (s: S): Null =>
  match s
    is C => print("c ${{s["r"]}}")
    is Q => print("q ${{s["w"]}}")
val m: {{ String: S | Null }} = {{ "b": {{ "kind": "q", "w": 1 }} }}
val d: {{ String: {{ String: S | Null }} }} = {{ "a": m }}
if m["b"] != null then show(m["b"])
val i = d["a"]
if i != null && i["b"] != null then show(i["b"])
"##
    );
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, ["q 1", "q 1"]);
    }
}

#[test]
fn test_writes_through_narrowed_unions_reach_the_container() {
    let mut src = format!(
        r##"{UNION_PRELUDE}val setS = (s: S): Null =>
  match s
    is C => s["r"] = s["r"] + 1
    is Q => s["w"] = s["w"] + 1
val touchS = (s: S): Boolean =>
  setS(s)
  return true
val setE = (e: Ex): Null =>
  match e
    is Num => e["v"] = e["v"] + 1
    is Neg => e["x"] = {{ "k": "num", "v": 7 }}
val touchE = (e: Ex): Boolean =>
  setE(e)
  return true
val mkS = (): S => {{ "kind": "c", "r": 1 }}
val mkE = (): Ex => {{ "k": "neg", "x": {{ "k": "num", "v": 1 }} }}
val mkN = (): Ex => {{ "k": "num", "v": 1 }}
"##
    );
    let mut want = Vec::new();
    let values = [
        ("sum", "S", "mkS()", "S", r#"{"kind": "c", "r": 2}"#),
        ("rec", "Ex", "mkE()", "E", r#"{"k": "neg", "x": {"k": "num", "v": 7}}"#),
        ("num", "Ex", "mkN()", "E", r#"{"k": "num", "v": 2}"#),
    ];
    for (vn, ty, mk, suffix, after) in values {
        let (w, t) = (format!("set{suffix}"), format!("touch{suffix}"));
        for nullable in ["", " | Null"] {
            for place in ["map", "field", "nested"] {
                if place == "field" && nullable.is_empty() {
                    continue;
                }
                let v = format!("{ty}{nullable}");
                let (decl, p, shown) = match place {
                    "map" => (format!(r#"val o: {{ String: {v} }} = {{ "b": {mk} }}"#), r#"o["b"]"#, format!(r#"{{"b": {after}}}"#)),
                    "field" => (format!(r#"val o: {{ "b": {v} }} = {{ "b": {mk} }}"#), r#"o["b"]"#, format!(r#"{{"b": {after}}}"#)),
                    _ => (
                        format!(r#"val o: {{ String: {{ String: {v} }} }} = {{ "a": {{ "b": {mk} }} }}"#),
                        r#"o["a"]["b"]"#,
                        format!(r#"{{"a": {{"b": {after}}}}}"#),
                    ),
                };
                let facts: [(&str, Vec<String>); 8] = [
                    ("iff", vec![format!("if {p} != null then {w}({p})")]),
                    ("bound", vec![format!("val y = {p}"), format!("if y != null then {w}(y)")]),
                    ("early", vec![format!("if {p} == null then return null"), format!("{w}({p})")]),
                    ("match", vec![format!("match {p}"), "  is Null => null".into(), format!("  else => {w}({p})")]),
                    ("and", vec![format!(r#"if {p} != null && {t}({p}) then print("t")"#)]),
                    ("coal", vec![format!("val y = {p} ?? {mk}"), format!("{w}(y)")]),
                    ("assign", vec![format!("{p} = {mk}"), format!("{w}({p})")]),
                    ("create", vec![format!("if {p} == null then {p} = {mk}"), format!("{w}({p})")]),
                ];
                for (fact, mut body) in facts {
                    // Storing into a `| Null` sum field corrupts it, with or without a narrowing.
                    if place == "field" && fact == "assign" && ty == "Ex" {
                        continue;
                    }
                    if place == "nested" && (fact == "assign" || fact == "create") {
                        let inner: Vec<String> = body.iter().map(|l| l.replace(r#"o["a"]["b"]"#, r#"i["b"]"#)).collect();
                        body = vec![r#"val i = o["a"]"#.into(), "if i == null then return null".into()];
                        body.extend(inner);
                    }
                    let name = format!("{vn}{}_{place}_{fact}", if nullable.is_empty() { "" } else { "N" });
                    src.push_str(&format!("val {name} = (): Null =>\n  {decl}\n"));
                    for line in body {
                        src.push_str(&format!("  {line}\n"));
                    }
                    src.push_str(&format!("  print(\"{name} ${{o}}\")\n{name}()\n"));
                    if fact == "and" {
                        want.push("t".to_string());
                    }
                    want.push(format!("{name} {shown}"));
                }
            }
        }
    }
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, want);
    }
}

// #1236: a tuple converted from `AnyVal` is shared only where it was declared with that very type.
#[test]
fn test_a_tuple_converted_from_anyval_is_a_copy_unless_declared_so() {
    // (the owner's type, its value, the type converted to, the owner's write, the read, whether shared)
    let cases = [
        ("[String | Int32, Int32]", r#"["ab", 1]"#, "[String, Int32]", "m[0] = 5", "u", false),
        ("[(String | Int32)[], Int32]", r#"[["ab"], 1]"#, "[String[], Int32]", "val o = m[0]\n  o[0] = 5", "u", false),
        ("[[String | Int32, Int32], Int32]", r#"[["ab", 1], 2]"#, "[[String, Int32], Int32]", "val o = m[0]\n  o[0] = 5", "u", false),
        ("AnyVal", r#"["ab", 1]"#, "[String, Int32]", "m[0] = 5", "u", false),
        ("[String, Int32]", r#"["ab", 1]"#, "[String, Int32]", r#"m[0] = "cd""#, "u", true),
        ("[String[], Int32]", r#"[["ab"], 1]"#, "[String[], Int32]", r#"val o = m[0]
  o[0] = "cd""#, "u", true),
    ];
    for (owner, value, target, write, read, shared) in cases {
        for site in [format!("val u: {target} = v\n  g(u)"), "g(v)".to_string()] {
            let out = run(&format!(
                r#"
import {{ print }} from "std/io"
val m: {owner} = {value}
val g = (u: {target}): Null =>
  print("${{{read}}}")
  {write}
  print("${{{read}}}")
val f = (v: AnyVal): Null =>
  {site}
f(m)
"#
            ));
            assert_eq!(out[0] != out[1], shared, "{owner} as {target}: {out:?}");
        }
    }
}

#[test]
fn test_a_converted_tuple_may_be_null_or_returned() {
    let out = run(r#"
import { print } from "std/io"
val m: [String | Int32, Int32] = ["ab", 1]
val back = (v: AnyVal): [String, Int32] => v
val maybe = (v: AnyVal): [String, Int32] | Null => v
val a = back(m)
val b = maybe(m)
val none = maybe(null)
m[0] = 5
print("${a} ${b} ${none}")
"#);
    assert_eq!(out, [r#"["ab", 1] ["ab", 1] null"#]);
}

// #1237: a record an `is` test narrows is shared only where it was declared with that very type, so
// a later write by a wider owner never reaches the narrowed name.
#[test]
fn test_a_record_declared_wider_than_the_is_test_is_copied() {
    // (the owner's type, the type tested, the owner's value, the owner's write, the read)
    let cases = [
        ("W", "R", r#"{ "f": "s" }"#, r#"m["f"] = 5"#, "u"),
        (r#"{ "r": W }"#, r#"{ "r": R }"#, r#"{ "r": { "f": "s" } }"#, r#"m["r"]["f"] = 5"#, "u"),
        (r#"{ "a": { "b": W } }"#, r#"{ "a": { "b": R } }"#, r#"{ "a": { "b": { "f": "s" } } }"#, r#"m["a"]["b"]["f"] = 5"#, "u"),
        ("[W, Int32]", "[R, Int32]", r#"[{ "f": "s" }, 1]"#, "val o = m[0]\n    o[\"f\"] = 5", "u[0]"),
        (r#"{ "p": [W, Int32] }"#, r#"{ "p": [R, Int32] }"#, r#"{ "p": [{ "f": "s" }, 1] }"#, "val o = m[\"p\"][0]\n    o[\"f\"] = 5", "u"),
        (r#"{ "p": { "f": [String | Int32, Int32] } }"#, r#"{ "p": { "f": [String, Int32] } }"#, r#"{ "p": { "f": ["s", 1] } }"#, "val o = m[\"p\"]\n    o[\"f\"] = [5, 1]", "u"),
    ];
    for (owner, tested, value, write, read) in cases {
        let out = run(&format!(
            r#"
import {{ print }} from "std/io"
type W = {{ "f": String | Int32 }}
type R = {{ "f": String }}
type Owner = {owner}
type Tested = {tested}
val m: Owner = {value}
val f = (v: AnyVal) =>
  if v is Tested then
    val u: Tested = v
    print("${{{read}}}")
    {write}
    print("${{{read}}}")
f(m)
"#
        ));
        assert_eq!(out.len(), 2, "{owner} as {tested}: {out:?}");
        assert_eq!(out[0], out[1], "{owner} as {tested}");
    }
}

#[test]
fn test_a_write_to_a_copied_record_faults() {
    let cases = [
        ("W", "R", r#"{ "f": "s" }"#, r#"u["f"] = "t""#),
        (r#"{ "r": W }"#, r#"{ "r": R }"#, r#"{ "r": { "f": "s" } }"#, r#"u["r"]["f"] = "t""#),
        (r#"{ "a": { "b": W } }"#, r#"{ "a": { "b": R } }"#, r#"{ "a": { "b": { "f": "s" } } }"#, r#"u["a"]["b"]["f"] = "t""#),
        ("AnyVal", "R", r#"{ "f": "s" }"#, r#"u["f"] = "t""#),
    ];
    for (owner, tested, value, write) in cases {
        let err = run_expecting_fault(&format!(
            r#"
type W = {{ "f": String | Int32 }}
type R = {{ "f": String }}
type Owner = {owner}
type Tested = {tested}
val m: Owner = {value}
val f = (v: AnyVal) =>
  if v is Tested then
    val u: Tested = v
    {write}
f(m)
"#
        ));
        assert!(err.contains("fromJson"), "{owner} as {tested}: {err}");
    }
}

#[test]
fn test_a_record_declared_with_the_tested_type_is_shared() {
    let out = run(r#"
import { print } from "std/io"
type R = { "f": String }
type Tested = { "r": R }
val m: Tested = { "r": { "f": "s" } }
val f = (v: AnyVal) =>
  if v is Tested then
    val u: Tested = v
    u["r"]["f"] = "t"
    print("${m}")
f(m)
"#);
    assert_eq!(out, [r#"{"r": {"f": "t"}}"#]);
}

// #1240: a list converted from `AnyVal` is shared only where its owner cannot put into it what the
// target does not allow.
#[test]
fn test_a_list_converted_from_anyval_is_copied_when_declared_wider() {
    // (the owner's type, its value, the type converted to, the owner's write, the read, whether shared)
    let cases = [
        ("(String | Int32)[]", r#"["ab"]"#, "String[]", "m[0] = 5", "u", false),
        ("(String | Int32)[][]", r#"[["ab"]]"#, "String[][]", "val o = m[0]\n  o[0] = 5", "u", false),
        ("(Boolean | Int32)[]", "[true]", "Boolean[]", "m[0] = 5", "u", false),
        ("(Int32 | Null | String)[]", "[1]", "(Int32 | Null)[]", r#"m[0] = "s""#, "u", false),
        ("String[]", r#"["a"]"#, r#""a"[]"#, r#"m[0] = "b""#, "u", false),
        ("W[]", r#"[{ "f": "s" }]"#, "R[]", "val o = m[0]\n  o[\"f\"] = 5", "u", false),
        ("{ \"f\": (String | Int32)[] }[]", r#"[{ "f": ["s"] }]"#, "{ \"f\": String[] }[]", "val o = m[0]\n  o[\"f\"] = [5]", "u", false),
        ("String[]", r#"["ab"]"#, "String[]", r#"m[0] = "cd""#, "u", true),
        ("String[]", r#"["ab"]"#, "(String | Int32)[]", r#"m[0] = "cd""#, "u", true),
        ("AnyVal", r#"["ab"]"#, "String[]", r#"m[0] = "cd""#, "u", true),
    ];
    for (owner, value, target, write, read, shared) in cases {
        for site in [format!("val u: {target} = v\n  g(u)"), "g(v)".to_string()] {
            let out = run(&format!(
                r#"
import {{ print }} from "std/io"
type W = {{ "f": String | Int32 }}
type R = {{ "f": String }}
val m: {owner} = {value}
val g = (u: {target}): Null =>
  print("${{{read}}}")
  {write}
  print("${{{read}}}")
val f = (v: AnyVal): Null =>
  {site}
f(m)
"#
            ));
            assert_eq!(out[0] != out[1], shared, "{owner} as {target}: {out:?}");
        }
    }
}

#[test]
fn test_a_write_to_a_converted_copy_faults() {
    let cases = [
        ("(String | Int32)[]", r#"["ab"]"#, "String[]", r#"u.push("c")"#),
        ("(String | Int32)[]", r#"["ab"]"#, "String[]", r#"u[0] = "c""#),
        ("(Boolean | Int32)[]", "[true]", "Boolean[]", "u[0] = false"),
        ("[String | Int32, Int32]", r#"["ab", 1]"#, "[String, Int32]", r#"u[0] = "c""#),
        ("[(String | Int32)[], Int32]", r#"[["ab"], 1]"#, "[String[], Int32]", "val o = u[0]\n  o.push(\"c\")"),
    ];
    for (owner, value, target, write) in cases {
        let err = run_expecting_fault(&format!(
            r#"
import {{ push }} from "std/array"
val m: {owner} = {value}
val f = (v: AnyVal): Null =>
  val u: {target} = v
  {write}
f(m)
"#
        ));
        assert!(err.contains("fromJson"), "{owner} as {target}: {err}");
    }
}

#[test]
fn test_a_field_of_an_anyval_proven_by_is_has_its_declared_type() {
    let out = run(
        r##"
import { print } from "std/io"
type F = { "a": Int32 }
type N = { "f": F | Null, "g": F | Int32, "l": Int32[] | Int32, "in": { "f": F | Null }, "r": F, "xs": Int32[], "m": { String: F } }
val show = (r: F | Null): Null => print("${r}")
val ret = (u: AnyVal): F | Int32 =>
  if u is N then return u["g"]
  return 0
val f = (u: AnyVal): Null =>
  if u is N then
    val r: F | Null = u["f"]
    val g: F | Int32 = u["g"]
    val l: Int32[] | Int32 = u["l"]
    val n: F | Null = u["in"]["f"]
    val x: F = u["r"]
    val xs: Int32[] = u["xs"]
    val m: F | Null = u["m"]["k"]
    print("${r} ${g} ${l} ${n} ${x} ${xs} ${m}")
    show(u["f"])
    u["f"].show()
    show(u["in"]["f"])
  return null
val h = (u: AnyVal): Null =>
  match u
    is N =>
      val r: F | Null = u["f"]
      show(r)
      show(u["f"])
    else => print("no")
  if u is N && u["l"] != null then
    val l: Int32[] | Int32 = u["l"]
    print("${l}")
  return null
val d: AnyVal = { "f": { "a": 1 }, "g": 2, "l": [3], "in": { "f": null }, "r": { "a": 4 }, "xs": [5], "m": { "k": { "a": 6 } } }
f(d)
h(d)
print("${ret(d)}")
"##,
    );
    assert_eq!(out.join("\n"), r##"{"a": 1} 2 [3] null {"a": 4} [5] {"a": 6}
{"a": 1}
{"a": 1}
null
{"a": 1}
{"a": 1}
[3]
2"##);
}

#[test]
fn test_a_field_of_an_anyval_is_not_typed_where_nothing_proves_it() {
    let prelude = "type F = { \"a\": Int32 }\ntype N = { \"f\": F | Null }\n";
    for body in [
        "  if u is N || c then\n    val r: F | Null = u[\"f\"]\n",
        "  if u is N then\n    val r: F = u[\"f\"]\n",
        "  val r: F | Null = u[\"f\"]\n",
    ] {
        let (ok, out) = check_source(&format!("{prelude}val f = (u: AnyVal, c: Boolean): Null =>\n{body}  return null\n"));
        assert!(!ok && out.contains("is not converted to"), "{body}: {out}");
    }
}

#[test]
fn test_a_write_of_a_wider_value_through_an_is_name_is_refused_for_a_type_recursive_through_a_list() {
    for children in ["S[] | Int32", "{ String: S } | Int32", "S[]"] {
        let src = format!(
            "type S = {{ \"t\": \"s\", \"f\": Null | \"a\", \"k\": {children} }}\ntype W = {{ \"t\": \"s\", \"f\": Null | \"a\" | Boolean, \"k\": {children} }}\nval f = (u: S): Null =>\n  match u\n    is W => u[\"f\"] = true\n    else => null\n  return null\n"
        );
        let (ok, out) = check_source(&src);
        assert!(!ok && out.contains("got Boolean"), "{children}: {out}");
    }
}

// A value declared with exactly the target type is shared, however recursive the type is.
#[test]
fn test_a_recursive_value_of_exactly_the_tested_type_is_shared() {
    let p = "type P = { \"t\": \"p\", \"n\": Int32, \"k\": U | Null }\ntype Q = { \"t\": \"q\" }\ntype U = P | Q";
    // (declarations, type, value, a write through `x`)
    let cases = [
        (p, "P", r#"{ "t": "p", "n": 1, "k": null }"#, r#"x["n"] = 7"#),
        (p, "U[]", r#"[{ "t": "q" }]"#, r#"x.push({ "t": "q" })"#),
        ("type E = { \"n\": Int32, \"next\": E | Null }", "E[]", "[]", r#"x.push({ "n": 7, "next": null })"#),
        ("type N = [N[], Int32]", "N[]", "[[[], 1]]", "x.push([[], 7])"),
        ("type E = { \"n\": Int32, \"c\": E[] }", "[E, Int32]", r#"[{ "n": 1, "c": [] }, 2]"#, "x[1] = 7"),
        ("type E = { \"n\": Int32, \"c\": { String: E } }", "{ String: E }", "{}", r#"x["b"] = { "n": 7, "c": {} }"#),
    ];
    for (decls, ty, value, write) in cases {
        let out = run(&format!(
            r#"
import {{ print }} from "std/io"
import {{ push }} from "std/array"
{decls}
type T = {ty}
val s: {ty} = {value}
val f = (v: AnyVal): Null =>
  if v is T then
    val x: {ty} = v
    {write}
  return null
print("${{s}}")
f(s)
print("${{s}}")
"#
        ));
        assert_ne!(out[0], out[1], "{ty}: {out:?}");
    }
}

// A record held as a map whose owner was declared to hold more is copied, so the owner's later
// writes never put another kind of value under the narrowed name.
#[test]
fn test_a_wider_owners_write_does_not_reach_a_recursive_record_narrowed_from_any_val() {
    // (field of the owner, field tested, initial value, the owner's write, a read, its result)
    let cases = [
        ("Int32 | String", "Int32", "1", r#"s["n"] = "boom""#, r#"x["n"] + 1"#, "2"),
        ("Int32 | Float64", "Int32", "1", r#"s["n"] = 2.5"#, r#"x["n"] + 1"#, "2"),
        ("Int32 | Null", "Int32", "1", r#"s["n"] = null"#, r#"x["n"] + 1"#, "2"),
        ("String | Null", "String", r#""a""#, r#"s["n"] = null"#, r#"x["n"].length()"#, "1"),
        ("(Int32 | String)[]", "String[]", r#"["a"]"#, r#"s["n"] = [5]"#, r#"x["n"][0].length()"#, "1"),
    ];
    for (wide, narrow, init, write, read, expected) in cases {
        let out = run(&format!(
            r#"
import {{ print }} from "std/io"
import {{ length }} from "std/array"
type Q = {{ "t": "q" }}
type W = {{ "t": "p", "k": UW | Null, "n": {wide} }}
type UW = W | Q
type N = {{ "t": "p", "k": UN | Null, "n": {narrow} }}
type UN = N | Q
val s: W = {{ "t": "p", "k": null, "n": {init} }}
val poke = (u: AnyVal): Null =>
  {write}
  return null
val f = (v: AnyVal): Null =>
  if v is N then
    val x: N = v
    poke(null)
    print("${{{read}}}")
  return null
f(s)
"#
        ));
        assert_eq!(out, vec![expected.to_string()], "{wide} as {narrow}");
    }
}

// #1242: a record list converted to a type with other field types is a read-only copy whose fields
// are converted, not reinterpreted.
#[test]
fn test_a_record_list_converted_to_other_field_types_is_a_converted_read_only_copy() {
    let cases = [
        ("Int32", "Float64", "7", r#"r["f"] + 0.5"#, "7.5"),
        ("Float64", "Int32", "7.0", r#"r["f"] + 1"#, "8"),
        ("Int32", "Int64", "-7", r#"r["f"] + 1"#, "-6"),
        ("UInt8", "Float64", "200", r#"r["f"] + 0.5"#, "200.5"),
        (r#"{ "a": Int32 }"#, r#"{ "a": Float64 }"#, r#"{ "a": 7 }"#, r#"r["f"]["a"] + 0.5"#, "7.5"),
        (r#"{ "a": Float64 }"#, r#"{ "a": Int32 }"#, r#"{ "a": 7.0 }"#, r#"r["f"]["a"] + 1"#, "8"),
    ];
    for (held, target, value, read, expected) in cases {
        let program = |write: &str| {
            format!(
                r#"
import {{ print }} from "std/io"
import {{ push }} from "std/array"
type W = {{ "f": {held} }}
type T = {{ "f": {target} }}
val s: W[] = [{{ "f": {value} }}]
val a: AnyVal = s
val u: T[] = a
{write}
val r = u[0]
print("${{{read}}}")
"#
            )
        };
        assert_eq!(run(&program("")), vec![expected.to_string()], "{held} as {target}");
        for write in ["u.push(u[0])", "u[0] = u[0]"] {
            let err = run_failing_binary(&program(write));
            assert!(err.contains("cannot write to this copy"), "{held} as {target}, {write}: {err}");
        }
    }
}

#[test]
fn test_a_record_list_of_the_same_field_types_stays_shared() {
    let out = run(r#"
import { print } from "std/io"
import { push } from "std/array"
type W = { "f": Int32 | String }
val s: W[] = [{ "f": 1 }]
val a: AnyVal = s
val u: W[] = a
u.push({ "f": "b" })
print("${s}")
"#);
    assert_eq!(out, vec![r#"[{"f": 1}, {"f": "b"}]"#]);
}

#[test]
fn test_a_field_read_from_a_type_parameter_is_taken_at_the_type_it_is_given() {
    let src = r##"
import { print } from "std/io"
import { toString } from "std/string"
type N6 = { "f": String }
type N9 = { "g": N6 | Int32 }
type M = { "a": N9 }
val tested = <X>(x: X): String =>
  if x is N9 then
    val r: N6 | Int32 = x["g"]
    return toString(r)
  return "no"
val nested = <X>(x: X): String =>
  if x is M then
    val r: N6 | Int32 = x["a"]["g"]
    return toString(r)
  return "no"
val aliased = <X>(x: X): String =>
  val y = x
  if y is N9 then
    val r: N6 | Int32 = y["g"]
    return toString(r)
  return "no"
val passed = <X>(x: X): String =>
  val show = (r: N6 | Int32): String => toString(r)
  if x is N9 then return show(x["g"])
  return "no"
val returned = <X>(x: X): N6 | Int32 =>
  if x is N9 then return x["g"]
  return 0
val untested = <X>(x: X): String =>
  val r: N6 = x["g"]
  r["f"] = "w"
  return toString(x)
val g = (u: AnyVal, deep: AnyVal): Null =>
  print(tested(u))
  print(nested(deep))
  print(aliased(u))
  print(passed(u))
  print(toString(returned(u)))
  return null
g({ "g": { "f": "d" } }, { "a": { "g": { "f": "n" } } })
val typed = { "g": { "f": "s" } }
print(untested(typed))
"##;
    let expected = r##"{"f": "d"}
{"f": "n"}
{"f": "d"}
{"f": "d"}
{"f": "d"}
{"g": {"f": "w"}}"##;
    assert_eq!(run(src).join("\n"), expected);
}

// #1273: a name bound to an `AnyVal` an `is` test has proven is usable as the proven type too.
#[test]
fn test_a_name_bound_to_a_tested_anyval_keeps_the_proof() {
    let src = r##"import { print } from "std/io"
import { merge } from "std/object"

type T = { String: AnyVal }
val total = (m: { String: Int32 }): Int32 => m["a"] ?? 0

val v: AnyVal = { "a": 1 }
if v is T then
  val a = v
  val b = a
  var c = v
  print(merge(a, { "z": 1 }))
  print(merge(b, { "y": 2 }))
  print(merge(c, { "x": 3 }))
  val held = () => merge(a, { "w": 4 })
  print(held())

val f = <X>(x: AnyVal): Int32 =>
  if x is { String: Int32 } then
    val y = x
    return total(y)
  return 0
print(f(v))
"##;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, [r#"{"a": 1, "z": 1}"#, r#"{"a": 1, "y": 2}"#, r#"{"a": 1, "x": 3}"#, r#"{"a": 1, "w": 4}"#, "1"]);
    }
}

#[test]
fn test_a_reassigned_copy_of_a_tested_anyval_loses_the_proof() {
    for body in [
        "  var a = v\n  a = 5\n  print(merge(a, { \"z\": 1 }))\n",
        "  var a = v\n  val set = () =>\n    a = 5\n  set()\n  print(merge(a, { \"z\": 1 }))\n",
        "  var a = v\n  for(range(0, 2), i =>\n    print(merge(a, { \"z\": i }))\n    a = 5\n  )\n",
        "  var a = v\n  if true then a = 5\n  print(merge(a, { \"z\": 1 }))\n",
    ] {
        let src = format!(
            "import {{ print }} from \"std/io\"\nimport {{ merge }} from \"std/object\"\nimport {{ for, range }} from \"std/iter\"\ntype T = {{ String: AnyVal }}\nval v: AnyVal = {{ \"a\": 1 }}\nif v is T then\n{body}"
        );
        let (ok, err) = check_source(&src);
        assert!(!ok, "{body}");
        assert!(err.contains("Argument 1 has type AnyVal"), "{body}\n{err}");
    }
}

// The proof an early return leaves is recorded in the scope that declares the name.
#[test]
fn test_a_closure_captures_an_anyval_proven_by_an_early_return() {
    let src = r##"import { print } from "std/io"
import { merge } from "std/object"

type T = { String: AnyVal }
val early = (w: AnyVal): Null =>
  val a: AnyVal = w
  if !(a is T) then return null
  val held = () => merge(a, { "v": 5 })
  print(held())
  return null
early({ "a": 1 })
"##;
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, [r#"{"a": 1, "v": 5}"#]);
    }
}

// #1279: a nullable record narrowed by `is` and bound to a record laid out otherwise is converted,
// not read through the other layout.
#[test]
fn test_a_narrowed_nullable_record_is_copied_into_another_record_type() {
    let out = run(r##"
import { print } from "std/io"
import { toString } from "std/string"
type S = { "f": "b" | String }
type N = { "f": "b" }
type T = { "f": Int32 | String, "k": S[] }
type M = { "f": Int32, "k": S[] }
val s: S = { "f": "b" }
val show = (c: N): Null => print(c["f"])
val f = (u: S | Null): Null =>
  if u is N then
    val c: N = u
    print(c["f"])
    show(u)
  if u is N && toString(u) != "" then
    val d: N = u
    print(d["f"])
  match u
    is N =>
      val e: N = u
      print(e["f"])
    else => print("none")
  if !(u is N) then return null
  val last: N = u
  print(last["f"])
  return null
val g = (u: T | Null): Null =>
  if u is M then
    val c: M = u
    print(toString(c))
  return null
f(s)
f(null)
g({ "f": 1, "k": [] })
"##);
    assert_eq!(
        out,
        ["b", "b", "b", "b", "b", "none", r#"{"f": 1, "k": []}"#]
    );
}

#[test]
fn test_a_narrowed_record_is_bound_passed_and_returned_from_any_union() {
    let binds: String = ["String", "Int32", "E", "O"]
        .iter()
        .map(|other| {
            format!(
                "val from{other} = (u: S | {other}): Null =>\n  if u is N then\n    val c: N = u\n    print(c[\"f\"])\n    pass(u)\n  return null\nfrom{other}(s)\n"
            )
        })
        .collect();
    let out = run(&format!(
        r#"
import {{ print }} from "std/io"
type O = {{ "o": Int32 }}
type E = {{ "type": "error", "message": String }}
type S = {{ "f": "b" | String }}
type N = {{ "f": "b" }}
val s: S = {{ "f": "b" }}
val pass = (c: N): Null => print(c["f"])
{binds}
val fromAny = (u: AnyVal): Null =>
  if u is N then
    val c: N = u
    print(c["f"])
    pass(u)
  return null
fromAny(s)
val back = (u: S | Null): N =>
  if u is N then return u
  return {{ "f": "b" }}
pass(back(s))
"#
    ));
    assert_eq!(out, vec!["b"; 11]);
}

/// A program that puts `xs`, a `String[]`, behind `AnyVal` by `body`, then writes through `place`.
fn write_through_anyval(body: &str, place: &str, write: &str) -> String {
    format!(
        r#"import {{ print }} from "std/io"
import {{ push, insertAt, length }} from "std/array"
import {{ map }} from "std/iter"
type L = AnyVal[]
type M = {{ String: AnyVal }}
val xs: String[] = ["a", "b"]
{body}
val v = {place}
match v
  is L => {write}
  else => print("no match")
print("${{v}} ${{xs}}")
"#
    )
}

const FIELD_L: &str = "match o\n  is M => o[\"l\"]\n  else => null";

#[test]
fn test_a_string_list_behind_anyval_refuses_another_value() {
    let routes: &[(&str, &str)] = &[
        ("val a: AnyVal = xs", "a"),
        ("val box: { \"v\": AnyVal } = { \"v\": xs }", "box[\"v\"]"),
        ("val box: { \"v\": AnyVal } = { \"v\": 0 }\nbox[\"v\"] = xs", "box[\"v\"]"),
        ("val o: AnyVal = { \"l\": xs }", FIELD_L),
        ("val m: { String: AnyVal } = { \"l\": xs }", "m[\"l\"]"),
        ("val m: { String: AnyVal } = {}\nm[\"l\"] = xs", "m[\"l\"]"),
        ("val r = { \"l\": xs }\nval box: { String: AnyVal } = { ...r }", "box[\"l\"]"),
        ("val w: AnyVal[] = [0]\nw[0] = xs", "w[0]"),
        ("val w: AnyVal[] = [...[xs]]", "w[0]"),
        ("val a: AnyVal = if length(xs) > 0 then xs else 1", "a"),
        ("type R = { \"l\": String[] | Null }\nval r: R = { \"l\": xs }\nval o: AnyVal = r", FIELD_L),
        (
            "type A = { \"kind\": \"a\", \"l\": String[] }\ntype B = { \"kind\": \"b\", \"n\": Int32 }\nval s: A | B = if length(xs) > 0 then { \"kind\": \"a\", \"l\": xs } else { \"kind\": \"b\", \"n\": 1 }\nval o: AnyVal = s",
            FIELD_L,
        ),
    ];
    for (body, place) in routes {
        let err = run_expecting_fault(&write_through_anyval(body, place, "v.push(1)"));
        assert!(err.contains("is not of the list's element type"), "{body}: {err}");
    }
    for write in ["v[0] = 1", "v.insertAt(0, 1)"] {
        let err = run_expecting_fault(&write_through_anyval("val box: { \"v\": AnyVal } = { \"v\": xs }", "box[\"v\"]", write));
        assert!(err.contains("is not of the list's element type"), "{write}: {err}");
    }
}

/// A literal written where it is stored has no `String[]` holder and takes any value.
#[test]
fn test_a_fresh_literal_behind_anyval_takes_any_value() {
    let routes: &[(&str, &str)] = &[
        ("val o: AnyVal = { \"l\": [\"a\"] }", FIELD_L),
        ("val box: { \"v\": AnyVal } = { \"v\": [\"a\"] }", "box[\"v\"]"),
        ("val m: { String: AnyVal } = { \"l\": [\"a\"] }", "m[\"l\"]"),
        ("val w: AnyVal[] = []\nw.push([\"a\"])", "w[0]"),
        ("val w: AnyVal[] = [...[[\"a\"]]]", "w[0]"),
        ("val a: AnyVal = if length(xs) > 0 then [\"a\"] else 1", "a"),
    ];
    for (body, place) in routes {
        assert_eq!(run(&write_through_anyval(body, place, "v.push(1)")), [r#"["a", 1] ["a", "b"]"#], "{body}");
    }
}

#[test]
fn test_a_typed_list_or_map_in_an_anyval_field_refuses_another_value() {
    for (declared, init, narrowed, write, refused) in [
        ("Boolean[]", "[true]", "L", "v.push(1)", "list"),
        ("String[][]", "[[\"a\"]]", "L", "v.push(1)", "list"),
        ("(String | Null)[]", "[\"a\", null]", "L", "v.push(1)", "list"),
        ("{ String: String }", "{ \"a\": \"b\" }", "M", "v[\"a\"] = 1", "map"),
    ] {
        let source = write_through_anyval("val box: { \"v\": AnyVal } = { \"v\": xs }", "box[\"v\"]", write)
            .replace("val xs: String[] = [\"a\", \"b\"]", &format!("val xs: {declared} = {init}"))
            .replace("is L =>", &format!("is {narrowed} =>"));
        let err = run_expecting_fault(&source);
        assert!(err.contains(&format!("is not of the {refused}'s element type")), "{declared}: {err}");
    }
}

#[test]
fn test_unread_if_storing_a_record_in_a_nullable_slot() {
    let src = r#"import { print } from "std/io"
type R = { "n": Int32 }
type Shape = { "kind": "ci", "r": Int32 } | { "kind": "sq", "s": Int32 }

val run = (rs: { Int32: R }, boxed: { Int32: Int32[] }, i: Int32): Null =>
  match boxed[i]
    is Null => boxed[i] = []
    else => null
  if rs[i] == null then rs[i] = { "n": 0 }
  print(rs[i])

run({}, {}, 4)
"#;
    assert_eq!(run_rc_exact(src).len(), 1);
}

#[test]
fn test_unread_match_storing_a_record_in_a_nullable_slot() {
    let src = r#"import { print } from "std/io"
type R = { "n": Int32 }
type Shape = { "kind": "ci", "r": Int32 } | { "kind": "sq", "s": Int32 }

val run = (rs: { Int32: R }, boxed: { Int32: Int32[] }, i: Int32): Null =>
  match boxed[i]
    is Null => boxed[i] = []
    else => null
  match rs[i]
    is Null => rs[i] = { "n": 0 }
    else => null
  print(rs[i])

run({}, {}, 4)
"#;
    assert_eq!(run_rc_exact(src).len(), 1);
}

#[test]
fn test_unread_if_storing_a_sum_in_a_nullable_slot() {
    let src = r#"import { print } from "std/io"
type R = { "n": Int32 }
type Shape = { "kind": "ci", "r": Int32 } | { "kind": "sq", "s": Int32 }

val run = (rs: { Int32: Shape }, boxed: { Int32: Int32[] }, i: Int32): Null =>
  match boxed[i]
    is Null => boxed[i] = []
    else => null
  if rs[i] == null then rs[i] = { "kind": "sq", "s": 2 }
  print(rs[i])

run({}, {}, 4)
"#;
    assert_eq!(run_rc_exact(src).len(), 1);
}

#[test]
fn test_unread_match_storing_a_sum_in_a_nullable_slot() {
    let src = r#"import { print } from "std/io"
type R = { "n": Int32 }
type Shape = { "kind": "ci", "r": Int32 } | { "kind": "sq", "s": Int32 }

val run = (rs: { Int32: Shape }, boxed: { Int32: Int32[] }, i: Int32): Null =>
  match boxed[i]
    is Null => boxed[i] = []
    else => null
  match rs[i]
    is Null => rs[i] = { "kind": "sq", "s": 2 }
    else => null
  print(rs[i])

run({}, {}, 4)
"#;
    assert_eq!(run_rc_exact(src).len(), 1);
}

#[test]
fn test_unread_if_storing_a_array_in_a_nullable_slot() {
    let src = r#"import { print } from "std/io"
type R = { "n": Int32 }
type Shape = { "kind": "ci", "r": Int32 } | { "kind": "sq", "s": Int32 }

val run = (rs: { Int32: Int32[] }, boxed: { Int32: Int32[] }, i: Int32): Null =>
  match boxed[i]
    is Null => boxed[i] = []
    else => null
  if rs[i] == null then rs[i] = [7]
  print(rs[i])

run({}, {}, 4)
"#;
    assert_eq!(run_rc_exact(src).len(), 1);
}

#[test]
fn test_unread_match_storing_a_array_in_a_nullable_slot() {
    let src = r#"import { print } from "std/io"
type R = { "n": Int32 }
type Shape = { "kind": "ci", "r": Int32 } | { "kind": "sq", "s": Int32 }

val run = (rs: { Int32: Int32[] }, boxed: { Int32: Int32[] }, i: Int32): Null =>
  match boxed[i]
    is Null => boxed[i] = []
    else => null
  match rs[i]
    is Null => rs[i] = [7]
    else => null
  print(rs[i])

run({}, {}, 4)
"#;
    assert_eq!(run_rc_exact(src).len(), 1);
}

#[test]
fn test_unread_if_storing_a_string_in_a_nullable_slot() {
    let src = r#"import { print } from "std/io"
type R = { "n": Int32 }
type Shape = { "kind": "ci", "r": Int32 } | { "kind": "sq", "s": Int32 }

val run = (rs: { Int32: String }, boxed: { Int32: Int32[] }, i: Int32): Null =>
  match boxed[i]
    is Null => boxed[i] = []
    else => null
  if rs[i] == null then rs[i] = "a${i}"
  print(rs[i])

run({}, {}, 4)
"#;
    assert_eq!(run_rc_exact(src).len(), 1);
}

#[test]
fn test_unread_match_storing_a_string_in_a_nullable_slot() {
    let src = r#"import { print } from "std/io"
type R = { "n": Int32 }
type Shape = { "kind": "ci", "r": Int32 } | { "kind": "sq", "s": Int32 }

val run = (rs: { Int32: String }, boxed: { Int32: Int32[] }, i: Int32): Null =>
  match boxed[i]
    is Null => boxed[i] = []
    else => null
  match rs[i]
    is Null => rs[i] = "a${i}"
    else => null
  print(rs[i])

run({}, {}, 4)
"#;
    assert_eq!(run_rc_exact(src).len(), 1);
}

#[test]
fn test_unread_if_storing_a_map_in_a_nullable_slot() {
    let src = r#"import { print } from "std/io"
type R = { "n": Int32 }
type Shape = { "kind": "ci", "r": Int32 } | { "kind": "sq", "s": Int32 }

val run = (rs: { Int32: { String: Int32 } }, boxed: { Int32: Int32[] }, i: Int32): Null =>
  match boxed[i]
    is Null => boxed[i] = []
    else => null
  if rs[i] == null then rs[i] = {}
  print(rs[i])

run({}, {}, 4)
"#;
    assert_eq!(run_rc_exact(src).len(), 1);
}

#[test]
fn test_unread_match_storing_a_map_in_a_nullable_slot() {
    let src = r#"import { print } from "std/io"
type R = { "n": Int32 }
type Shape = { "kind": "ci", "r": Int32 } | { "kind": "sq", "s": Int32 }

val run = (rs: { Int32: { String: Int32 } }, boxed: { Int32: Int32[] }, i: Int32): Null =>
  match boxed[i]
    is Null => boxed[i] = []
    else => null
  match rs[i]
    is Null => rs[i] = {}
    else => null
  print(rs[i])

run({}, {}, 4)
"#;
    assert_eq!(run_rc_exact(src).len(), 1);
}

#[test]
fn test_is_a_union_member_is_told_by_its_fields_without_walking_it() {
    let src = r#"import { print } from "std/io"
type Call = { "stop": String, "time": Int32 }
type Ride = { "calls": Call[] }
type Walk = { "duration": Int32 }
type Leg = Ride | Walk
val byIs = (leg: Leg): Int32 =>
  match leg
    is Ride => 1
    else => 0
print("${byIs({ "calls": [{ "stop": "a", "time": 1 }] })} ${byIs({ "duration": 4 })}")
"#;
    let ir = build_ir(src);
    assert!(ir.contains("lin_value_has_field"), "the fields should decide the test");
    assert!(ir.contains("lin_matches_schema"), "a value with both members' fields still walks");
    assert_eq!(run(src), vec!["1 0"]);
}

/// Overlapping members, a member every value of which is another, optional fields, a field kind,
/// literal members and a value carrying fields its type does not declare: each answers as the walk
/// of the same value held as `AnyVal`.
#[test]
fn test_is_on_a_union_of_records_answers_as_the_walk_of_the_value() {
    let src = r#"import { print } from "std/io"
type A = { "n": Int32 }
type B = { "n": Int32, "s": String }
type C = { "s": Boolean }
type D = { "o": Int32 | Null, "c": Int32[] }
type E = { "k": "e", "n": String }
type U = A | B | C | D | E | String | Null
type Opt = { "n": Int32 | Null }
type Text = { "s": String }
val typed = (v: U): String =>
  val a = if v is A then "A" else "-"
  val b = if v is B then "B" else "-"
  val c = if v is C then "C" else "-"
  val d = if v is D then "D" else "-"
  val e = if v is E then "E" else "-"
  val o = if v is Opt then "O" else "-"
  val t = if v is Text then "T" else "-"
  return "${a}${b}${c}${d}${e}${o}${t}"
val walked = (v: AnyVal): String =>
  val a = if v is A then "A" else "-"
  val b = if v is B then "B" else "-"
  val c = if v is C then "C" else "-"
  val d = if v is D then "D" else "-"
  val e = if v is E then "E" else "-"
  val o = if v is Opt then "O" else "-"
  val t = if v is Text then "T" else "-"
  return "${a}${b}${c}${d}${e}${o}${t}"
val both = (v: U): Null => print("${typed(v)} ${walked(v)}")
val a: A = { "n": 1 }
val b: B = { "n": 1, "s": "x" }
val c: C = { "s": true }
val d: D = { "c": [1] }
val e: E = { "k": "e", "n": "x" }
both(a)
both(b)
both(c)
both(d)
both(e)
both("s")
both(null)
val wide = { "c": [1], "n": "text", "s": 3 }
both(wide)
"#;
    assert_eq!(
        run(src),
        vec![
            "A----O- A----O-",
            "AB---OT AB---OT",
            "--C--O- --C--O-",
            "---D-O- ---D-O-",
            "----E-- ----E--",
            "------- -------",
            "------- -------",
            "---D--- ---D---",
        ]
    );
}

/// A successful `is` leaves a list it walked matched at that element type, so a later test for
/// another is false. A test its fields decide must not skip that: an empty list would otherwise be
/// read at two element types.
#[test]
fn test_is_told_by_fields_still_holds_a_list_to_one_element_type() {
    let shapes = [
        ("E[]", "[]", "v[\"c\"]"),
        (r#"{ "n": E[] }"#, r#"{ "n": [] }"#, "v[\"c\"][\"n\"]"),
        (r#"{ "n": E[] }[]"#, r#"[{ "n": [] }]"#, "v[\"c\"][0][\"n\"]"),
        ("E[][]", "[[]]", "v[\"c\"][0]"),
    ];
    for (container, empty, list) in shapes {
        for (first, second, value) in [("String", "Int32", "\"x\""), ("Int32", "String", "1")] {
            let member = container.replace('E', first);
            let other = container.replace('E', second);
            let written = list.replace("v[", "a[").replacen("a[\"c\"]", "a", 1);
            let read = list.replace("v[", "b[").replacen("b[\"c\"]", "b", 1);
            let src = format!(
                r#"import {{ print }} from "std/io"
import {{ push }} from "std/array"
type M = {{ "c": {member} }}
type W = {{ "d": Int32 }}
type U = M | W
type T = {{ "c": {other} }}
val both = (a: {member}, v: AnyVal): Null =>
  if v is T then
    val b = v["c"]
    {written}.push({value})
    print({read})
  else print("not T")
  return null
val typed = (v: U): Null =>
  if v is M then both(v["c"], v) else print("not M")
  return null
val s: M = {{ "c": {empty} }}
typed(s)
"#
            );
            assert_eq!(run(&src), vec!["not T"], "{member}");
        }
    }
}

const LAYOUT_TESTS: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, range, for } from "std/iter"
import { push } from "std/array"

type Trip = { "origin": String, "trip": String, "calls": Int32[] }
type Walk = { "origin": String, "duration": Int32, "start": Int32 }
type Leg = Trip | Walk

val kind = (leg: Leg): String =>
  return match leg
    is Walk => "walk ${toString(leg["duration"])}"
    is Trip => "trip ${leg["trip"]}"

val tests = (leg: Leg): String => "${toString(leg is Walk)} ${toString(leg is Trip)} ${kind(leg)}"

val main = (): Null =>
  val trip: Trip = { "origin": "a", "trip": "t1", "calls": [1] }
  val walk: Walk = { "origin": "b", "duration": 5, "start": 0 }
  val wider = { "origin": "c", "duration": 6, "start": 1, "note": "n" }
  val reordered = { "start": 2, "duration": 7, "origin": "d" }
  val both = { "origin": "e", "trip": "t2", "calls": [2], "duration": 8, "start": 3 }
  val legs: Leg[] = [trip, walk, wider, reordered, both]
  val any: AnyVal = { "origin": "f", "duration": 9, "start": 4 }
  match any
    is Walk => legs.push(any)
    else => print("no")
  legs.for(leg => print(tests(leg)))

main()
"#;

/// A record laid out as a member of the union is told by its layout; any other is looked into, with the
/// same answers.
#[test]
fn test_a_record_is_told_by_its_layout() {
    let expected = [
        "false true trip t1",
        "true false walk 5",
        "true false walk 6",
        "true false walk 7",
        "true true walk 8",
        "true false walk 9",
    ];
    assert_eq!(run(LAYOUT_TESTS), expected);
    if let Some(asan) = run_asan_case_full(LAYOUT_TESTS, None, true, true, true) {
        assert_eq!(asan, expected);
    }
    let ir = build_ir(LAYOUT_TESTS);
    assert!(ir.contains("layout_hit"), "no layout is compared:\n{ir}");
}

const UNION_FIELD_READS: &str = r#"import { print } from "std/io"
import { toString, join } from "std/string"
import { range, map, for } from "std/iter"
import { push, pop, length } from "std/array"

type In = { "v": String }
type A = { "name": String, "n": Int32, "tags": String[], "in": In, "by": { String: Int32 }, "a": Int32 }
type B = { "name": String, "n": Int32, "tags": String[], "in": In, "by": { String: Int32 }, "b": String }
type U = A | B

val make = (i: Int32): U =>
  val a: A = { "name": "a${toString(i)}", "n": i, "tags": ["t${toString(i)}"], "in": { "v": "i${toString(i)}" }, "by": { "k": i }, "a": 1 }
  val b: B = { "name": "b${toString(i)}", "n": i, "tags": ["u${toString(i)}"], "in": { "v": "j${toString(i)}" }, "by": { "k": i }, "b": "x" }
  if i % 2 == 0 then
    return a
  return b

val show = (u: U, us: U[]): String =>
  val name = u["name"]
  val tags = u["tags"]
  val inner = u["in"]
  val by = u["by"]
  u["name"] = "${name}!"
  u["tags"] = ["gone"]
  u["in"] = { "v": "gone" }
  u["by"] = { "k": 100 }
  if length(us) > 0 then
    us.pop()
  tags.push("kept")
  return "${toString(u["n"])} ${name} ${tags.join(",")} ${inner["v"]} ${toString(by["k"])} now ${u["name"]} ${u["tags"].join(",")} ${u["in"]["v"]}"

val read = (u: U): String =>
  return "${toString(u["n"])} ${u["name"]} ${u["tags"].join(",")} ${u["in"]["v"]} ${toString(u["by"]["k"])}"

val main = (): Null =>
  val us = range(0, 4).map(i => make(i))
  print(show(us[3], us))
  print(show(us[0], us))
  print(show(make(7), []))
  val by: { String: Int32 } = { "k": 9 }
  val wider = { "name": "w", "n": 9, "tags": ["z"], "in": { "v": "y" }, "by": by, "a": 2, "more": true }
  print(read(wider))
  val any: AnyVal = { "name": "d", "n": 8, "tags": ["q"], "in": { "v": "r" }, "by": { "k": 8 }, "b": "c" }
  match any
    is B => print(read(any))
    else => print("no")

main()
"#;

/// A field every member of a union declares alike is loaded from its slot, and what was read outlives
/// a write to the record and the record's place in its list.
#[test]
fn test_a_union_field_is_loaded_from_its_slot() {
    let expected = [
        "3 b3 u3,kept j3 3 now b3! gone gone",
        "0 a0 t0,kept i0 0 now a0! gone gone",
        "7 b7 u7,kept j7 7 now b7! gone gone",
        "9 w z y 9",
        "8 d q r 8",
    ];
    assert_eq!(run(UNION_FIELD_READS), expected);
    if let Some(asan) = run_asan_case_full(UNION_FIELD_READS, None, true, true, true) {
        assert_eq!(asan, expected);
    }
    let ir = build_ir(UNION_FIELD_READS);
    assert!(ir.contains("%ufield"), "no field is loaded from its slot:\n{ir}");
}

/// Every test of a `&&`/`||` chain narrows the operands after it, however the chain is bracketed.
#[test]
fn test_earlier_tests_of_a_chain_narrow_the_later_operands() {
    let out = run(r##"import { print } from "std/io"
import { length } from "std/array"
val recent = (always: Boolean, last: Int64 | Null, time: Int64): Boolean =>
  !always && last != null && time - last < 100
val flagged = (flag: Boolean, last: Int64 | Null): Boolean =>
  flag && last != null && last > 0
val before = (flag: Boolean, x: Int32 | Null): Boolean =>
  x != null && flag && x < 5
val either = (flag: Boolean, x: Int32 | String): Boolean =>
  x is Int32 && flag && x + 1 > 2
val text = (flag: Boolean, s: String | Null): Boolean =>
  flag || s == null || s.length() > 2
print("${recent(false, 1, 2)} ${recent(false, null, 2)} ${recent(true, 1, 2)}")
print("${flagged(true, 3)} ${flagged(true, null)}")
print("${before(true, 3)} ${before(true, null)}")
print("${either(true, 3)} ${either(true, "a")}")
print("${text(false, "abc")} ${text(false, "a")} ${text(false, null)}")
"##);
    assert_eq!(out, vec!["true false false", "true false", "true false", "true false", "true false true"]);
}

refused!(test_chain_narrowing_dropped_by_call_between_operands, r##"var x: Int32 | Null = 1
val clear = (): Boolean =>
  x = null
  return true
val f = (flag: Boolean): Boolean => flag && x != null && clear() && x + 1 > 0
print("${f(true)}")
"##);

/// An error literal in one branch of an `if` is checked against the return type, whatever the other
/// members of that type are.
#[test]
fn test_literal_tagged_record_in_an_if_branch_beside_null() {
    let out = run(r##"import { print } from "std/io"
type Stop = { "kind": "stop", "name": String }
type Wrapped = { "inner": { "kind": "w" }, "n": Int32 }
val check = (day: Int32): Null | Error =>
  return if day < 0 then
    { "type": "error", "message": "not covered" }
  else
    null
val stop = (n: Int32): Stop | Null => if n > 0 then { "kind": "stop", "name": "x" } else null
val mirrored = (n: Int32): Null | Error => if n > 0 then null else { "type": "error", "message": "low" }
val wrapped = (n: Int32): Wrapped | Null => if n > 0 then { "inner": { "kind": "w" }, "n": n } else null
val chained = (n: Int32): Stop | Error | Null =>
  if n > 0 then { "kind": "stop", "name": "y" } else if n < 0 then { "type": "error", "message": "neg" } else null
print("${check(-1)}")
print("${check(1)}")
print("${stop(1)} ${stop(0)}")
print("${mirrored(0)}")
print("${wrapped(2)}")
print("${chained(1)} ${chained(-1)} ${chained(0)}")
"##);
    assert_eq!(out.len(), 6, "{out:?}");
    assert!(out[0].contains("not covered"), "{out:?}");
    assert_eq!(out[1], "null");
}

refused!(test_chain_narrowing_of_a_field_dropped_by_call_between_operands, r##"val o: O = { "o": "a" }
val clear = (): Boolean =>
  o["o"] = null
  return true
val f = (): Boolean => o["o"] != null && clear() && need(o["o"]) > 0
print("${f()}")
"##);

/// `is Error` narrows `message` to a String, so it is false of a document whose `message` is not one.
#[test]
fn test_is_error_needs_a_string_message() {
    let output = run(
        r#"
import { print } from "std/io"
import { parseBody } from "std/http"
import { toString, toUpper } from "std/string"

type User = { "name": String }

val asked = (s: String): String =>
  val d = parseBody({ "body": s })
  return if d is Error then "error ${toUpper(d["message"])}" else "data ${d is Error} ${d has Error}"

val matched = (s: String): String =>
  return match parseBody({ "body": s })
    is Error => "error"
    else => "data"

val generic = <T>(x: T | Error): String =>
  if x is Error then return "error ${toUpper(x["message"])}"
  return "data"

val named = (r: User | Error): String =>
  return match r
    is Error => "error ${toUpper(r["message"])}"
    is User => "user ${r["name"]}"

val cases = (): Null =>
  print(asked("{\"type\":\"error\",\"message\":{\"a\":1}}"))
  print(asked("{\"type\":\"error\",\"message\":5}"))
  print(asked("{\"type\":\"error\",\"message\":null}"))
  print(asked("{\"type\":\"error\"}"))
  print(asked("{\"type\":\"error\",\"message\":\"m\"}"))
  print(matched("{\"type\":\"error\",\"message\":[1]}"))
  print(generic(parseBody({ "body": "{\"type\":\"error\",\"message\":true}" })))
  print(generic(parseBody({ "body": "{\"type\":\"error\",\"message\":\"m\"}" })))
  val bad: Error = { "type": "error", "message": "own" }
  print(named(bad))
  print(named({ "name": "ann" }))

cases()
"#,
    );
    assert_eq!(
        output,
        [
            "data false true", "data false true", "data false true", "data false false", "error M", "data", "data", "error M",
            "error OWN", "user ann",
        ]
    );
}

/// `is` on a declared record holds every field to its type, on its own or as a `match` arm.
#[test]
fn test_is_a_record_checks_every_field_type() {
    let output = run(
        r#"
import { print } from "std/io"
import { parseBody } from "std/http"

type C = { "type": "c", "message": String, "n": Int32, "flag": Boolean, "xs": Int32[], "in": { "a": String }, "o": Int32 | Null }

val asked = (s: String): Null =>
  val d = parseBody({ "body": s })
  val arm = match d
    is C => "C"
    else => "-"
  print("${d is C} ${arm}")

val cases = (): Null =>
  asked("{\"type\":\"c\",\"message\":\"m\",\"n\":1,\"flag\":true,\"xs\":[1],\"in\":{\"a\":\"s\"}}")
  asked("{\"type\":\"c\",\"message\":5,\"n\":1,\"flag\":true,\"xs\":[1],\"in\":{\"a\":\"s\"}}")
  asked("{\"type\":\"c\",\"message\":\"m\",\"n\":1.5,\"flag\":true,\"xs\":[1],\"in\":{\"a\":\"s\"}}")
  asked("{\"type\":\"c\",\"message\":\"m\",\"n\":1,\"flag\":1,\"xs\":[1],\"in\":{\"a\":\"s\"}}")
  asked("{\"type\":\"c\",\"message\":\"m\",\"n\":1,\"flag\":true,\"xs\":[\"1\"],\"in\":{\"a\":\"s\"}}")
  asked("{\"type\":\"c\",\"message\":\"m\",\"n\":1,\"flag\":true,\"xs\":[1],\"in\":{\"a\":1}}")
  asked("{\"type\":\"c\",\"message\":\"m\",\"n\":1,\"flag\":true,\"xs\":[1],\"in\":{\"a\":\"s\"},\"o\":\"2\"}")

cases()
"#,
    );
    assert_eq!(output, ["true C", "false -", "false -", "false -", "false -", "false -", "false -"]);
}

/// The test of `message` is left out where the static type answers it.
#[test]
fn test_is_error_adds_no_test_to_a_typed_union() {
    let ir = build_ir(
        r#"
import { print } from "std/io"
import { parseBody } from "std/http"

type User = { "name": String }

val typed = (r: User | Error): String => if r is Error then r["message"] else r["name"]

val counts = (r: { String: Int64 } | Error): String => if r is Error then r["message"] else "counts"

val parsed = (s: String): String =>
  val d = parseBody({ "body": s })
  return if d is Error then d["message"] else "data"

print(typed({ "name": "ann" }))
print(counts({ "a": 1 }))
print(parsed("{}"))
"#,
    );
    for name in ["typed", "counts"] {
        assert!(!ir_function(&ir, name).contains("@lin_value_field_is_string("), "{name} has a typed union");
    }
    assert!(ir_function(&ir, "parsed").contains("@lin_value_field_is_string("), "parsed data");
}

/// `is` and `== null` asked of an element of a union list copy its tag out of the slot: whatever the
/// list is stored as, and whatever is written to the slot before the answer is used.
#[test]
fn test_the_tag_of_a_list_element_is_read_in_place() {
    let program = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
import { push, length } from "std/array"
import { frozen, shared } from "std/async"
type C = { "a": Int32 }
type V = C | String | Float64 | Int32[] | Int32 | Null
type E = String | Float64
val kinds = (xs: V[][], k: Int32, i: Int32): String =>
  var out = ""
  if xs[k][i] == null then out = "${out} null"
  if xs[k][i] != null then out = "${out} some"
  if xs[k][i] is Int32 then out = "${out} int"
  if xs[k][i] is String then out = "${out} string"
  if xs[k][i] is Float64 then out = "${out} float"
  if xs[k][i] is Int32[] then out = "${out} list"
  if xs[k][i] is C then out = "${out} record"
  if xs[k][i] is E then out = "${out} either"
  return out
val rows = (): V[][] =>
  val mixed: V[] = [null, "s", 1.5, [1, 2], 7, { "a": 1 }]
  val numbers: V[] = [4, 5]
  val records: V[] = [{ "a": 2 }]
  val maybe: V[] = [null, { "a": 3 }]
  return [mixed, numbers, records, maybe]
val all = (xs: V[][]): Null => range(0, xs.length()).for(k => range(0, xs[k].length()).for(i => print(kinds(xs, k, i))))
val overwritten = (xs: V[]): String =>
  val before = xs[0]
  xs[0] = "now"
  val empty = before == null
  val number = before is Int32
  xs[0] = null
  return "${empty} ${number} ${xs[0] == null}"

all(rows())
all(frozen(rows()))
print(overwritten([5]))
print(overwritten([null]))
"#;
    let row = [
        " null", " some string either", " some float either", " some list", " some int", " some record",
        " some int", " some int", " some record", " null", " some record",
    ];
    let mut expected: Vec<&str> = row.iter().chain(row.iter()).copied().collect();
    expected.extend(["false true true", "true false true"]);
    assert_eq!(run_rc_exact(program), expected);
    if let Some(out) = run_asan_case(program, true, true) {
        assert_eq!(out, expected);
    }
    assert!(build_ir(program).contains("tag_slot:"), "no tag was read in place");
}

#[test]
fn test_the_tag_of_an_element_outside_the_list_faults_as_the_read_does() {
    for (index, shown) in [("2", "2"), ("0 - 1", "-1")] {
        let err = run_failing_binary(&format!(
            r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
val asks = (xs: (Int32 | Null)[][], i: Int32): Boolean => xs[0][i] == null
print(toString(asks([[1, null]], {index})))
"#
        ));
        assert!(err.contains(&format!("array index {shown} out of bounds (len 2)")), "{err}");
    }
}

/// A union-typed value whose lists and maps have been walked once is told by its fields from then on:
/// the number of tests does not change what the program allocates.
#[test]
fn test_is_walks_a_value_of_containers_only_once() {
    let shapes = [
        ("Boolean[]", "[true, false]"),
        ("{ Int32: Boolean }", "{ 1: true }"),
        ("{ String: String }", r#"{ "a": "b" }"#),
        ("Day[]", r#"[{ "days": [true], "dates": { 1: true } }]"#),
        ("Service", r#"{ "key": "k", "patterns": [{ "days": [true], "dates": { 1: true } }] }"#),
    ];
    for (i, (ty, value)) in shapes.into_iter().enumerate() {
        let src = |tests: u32| {
            format!(
                r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
type Day = {{ "days": Boolean[], "dates": {{ Int32: Boolean }} }}
type Service = {{ "key": String, "patterns": Day[] }}
type Timed = {{ "trip": {ty} }}
type Walk = {{ "duration": Int32 }}
val count = (leg: Walk | Timed): Int32 =>
  return match leg
    is Timed => 1
    else => 0
val make = (): Walk | Timed => {{ "trip": {value} }}
val leg = make()
var found = 0
range(0, {tests}).for(_ => found = found + count(leg))
print(found == {tests})
"#
            )
        };
        let few = leak_counts_with_leak_runtime_env(&src(30), &format!("settled_{i}_a"), &[]);
        let many = leak_counts_with_leak_runtime_env(&src(240), &format!("settled_{i}_b"), &[]);
        let (Some((_, few)), Some((_, many))) = (few, many) else { return };
        assert_eq!(few, many, "{ty}: the test walks the value again");
    }
}

/// The lists and maps the fields answer for are still those a walk has nothing to write to: a test
/// for another element type after `is M` says no, and a write of another kind faults.
#[test]
fn test_is_told_by_fields_keeps_the_answers_for_maps() {
    let src = r#"import { print } from "std/io"
import { push } from "std/array"
type M = { "flags": Boolean[], "names": { String: String } }
type W = { "d": Int32 }
type U = M | W
type Numbers = { "flags": Int32[], "names": { String: String } }
type Counts = { "flags": Boolean[], "names": { String: Int32 } }
val check = (v: AnyVal): Null =>
  if v is Numbers then print("numbers") else print("not numbers")
  if v is Counts then print("counts") else print("not counts")
  return null
val typed = (v: U): Null =>
  if v is M then print("M") else print("not M")
  if v is M then print("M") else print("not M")
  check(v)
  return null
typed({ "flags": [true], "names": { "a": "b" } })
"#;
    assert_eq!(run(src), vec!["M", "M", "not numbers", "not counts"]);
}

// An `is` test of a type a union holds only through its `AnyVal` member narrows, as `match` does.
#[test]
fn test_is_narrows_a_union_that_includes_anyval() {
    let out = run(r#"import { print } from "std/io"
import { for } from "std/iter"
import { length, push } from "std/array"
val f = (d: AnyVal | String) =>
  if d is AnyVal[] then d.for(r => print(r))
  else print("other")
f([1, 2])
f("a")
val g = (d: AnyVal | String) =>
  if d is Int32 then print(d + 1)
  if d is Int32[] then
    d.push(7)
    print(d[0] + d.length())
  print(d)
g(1)
val xs: Int32[] = [1, 2]
g(xs)
print(xs)
type R = { "a": Int32 }
val h = (d: AnyVal | String) =>
  if d is R then print(d["b"])
  print(d)
h({ "a": 1, "b": 2 })
"#);
    assert_eq!(out, ["1", "2", "other", "2", "1", "4", "[1, 2, 7]", "[1, 2, 7]", "2", r#"{"a": 1, "b": 2}"#]);
}

#[test]
fn test_a_spread_of_a_variant_an_if_test_named_has_its_fields() {
    let out = run(
        r#"import { print } from "std/io"
type C = { "state": "closed", "id": Int32, "why": String }
type D = { "state": "held", "id": Int32 }
type E = { "state": "gone", "n": Int64 }
type A = C | D
type B = A | E
type Box = { "f": A, "g": Int32 }

val c: C = { "state": "closed", "id": 1, "why": "w" }
val d: D = { "state": "held", "id": 2 }
val show = (a: A): Null => print("${a}")

val inElse = (a: A): A =>
  if !(a is C) then return a else return { ...a, "id": 3 }
val early = (a: A): A =>
  if a is D then return a
  return { ...a, "id": 4 }
val both = (a: A, on: Boolean): A => if on && a is C then { ...a, "id": 5 } else a
val arg = (a: A): Null =>
  if a is C then show({ ...a, "id": 6 })
  if a is C then
    a.show()
    show({ ...a })
val nested = (b: B): B =>
  if b is C then return { ...b, "id": 7 }
  if b is E then return { ...b, "n": 8i64 }
  return b
val inner = (a: A): Box =>
  if a is C then return { "f": { ...a, "id": 8 }, "g": 1 }
  return { "f": a, "g": 0 }
val two = (a: A): C | Null =>
  if a is C then
    val x: C = { ...a }
    val y: C = { ...{ ...a, "why": "nested" }, "id": 11 }
    print("${x} ${y}")
    return y
  return null
val list = (a: A): A[] =>
  if a is C then return [{ ...a, "id": 12 }, { ...a }]
  return []
val loose = (a: A): Null =>
  if a is C then
    var b = { ...a, "id": 13 }
    print("${b}")
    b = { "id": 14 }
    print("${b}")

print("${inElse(c)} ${inElse(d)}")
print("${early(c)} ${early(d)}")
print("${both(c, true)} ${both(c, false)} ${both(d, true)}")
arg(c)
arg(d)
print("${nested(c)} ${nested(d)}")
print("${inner(c)} ${inner(d)}")
print("${two(c)} ${two(d)}")
print("${list(c)} ${list(d)}")
loose(c)
val w: C = { "state": "closed", "id": 1, "why": "y" }
print("${early(w)} ${both(w, true)} ${two(w)}")
print("${c} ${d}")
"#,
    );
    assert_eq!(
        out,
        [
            r#"{"state": "closed", "id": 3, "why": "w"} {"state": "held", "id": 2}"#,
            r#"{"state": "closed", "id": 4, "why": "w"} {"state": "held", "id": 2}"#,
            r#"{"state": "closed", "id": 5, "why": "w"} {"state": "closed", "id": 1, "why": "w"} {"state": "held", "id": 2}"#,
            r#"{"state": "closed", "id": 6, "why": "w"}"#,
            r#"{"state": "closed", "id": 1, "why": "w"}"#,
            r#"{"state": "closed", "id": 1, "why": "w"}"#,
            r#"{"state": "closed", "id": 7, "why": "w"} {"state": "held", "id": 2}"#,
            r#"{"f": {"state": "closed", "id": 8, "why": "w"}, "g": 1} {"f": {"state": "held", "id": 2}, "g": 0}"#,
            r#"{"state": "closed", "id": 1, "why": "w"} {"state": "closed", "id": 11, "why": "nested"}"#,
            r#"{"state": "closed", "id": 11, "why": "nested"} null"#,
            r#"[{"state": "closed", "id": 12, "why": "w"}, {"state": "closed", "id": 1, "why": "w"}] []"#,
            r#"{"state": "closed", "id": 13, "why": "w"}"#,
            r#"{"id": 14}"#,
            r#"{"state": "closed", "id": 1, "why": "y"} {"state": "closed", "id": 11, "why": "nested"}"#,
            r#"{"state": "closed", "id": 4, "why": "y"} {"state": "closed", "id": 5, "why": "y"} {"state": "closed", "id": 11, "why": "nested"}"#,
            r#"{"state": "closed", "id": 1, "why": "w"} {"state": "held", "id": 2}"#,
        ]
    );
}

#[test]
fn test_a_spread_after_the_tested_variable_is_reassigned_has_no_narrowed_fields() {
    for body in [
        r#"
type C = { "state": "closed", "id": Int32, "why": String }
type D = { "state": "held", "id": Int32 }
type A = C | D
val d: D = { "state": "held", "id": 2 }
val f = (x: A): A =>
  var a = x
  if a is C then
    a = d
    return { ...a, "id": 9 }
  return a
"#,
        r#"
type C = { "state": "closed", "id": Int32, "why": String }
type D = { "state": "held", "id": Int32 }
type A = C | D
val d: D = { "state": "held", "id": 2 }
var g: A = d
val f = (): A =>
  if g is C then
    g = d
    return { ...g, "id": 9 }
  return g
"#,
    ] {
        let (ok, output) = check_source(body);
        assert!(!ok && output.contains("got { \"id\": Int32 }"), "{output}");
    }
}

// A branch that only `Null` takes is never run, and gave the merge a null pointer whatever it carried.
#[test]
fn test_a_branch_only_null_takes_joins_a_value_of_every_representation() {
    let src = r##"import { print } from "std/io"
type R = { "a": Int32 }
val l2: (Float64 | String)[] = [0.5]
val choose = <T>(c: Boolean, a: T, b: T): T => if c then a else b
val nothing: Null = null
val x0: Int8 = -5
val a0: Int8 = null ?? x0
print(a0)
val b0: Int8 = nothing ?? x0
print(b0)
val f0 = (n: Null) => n ?? x0
print(f0(null))
val v0: AnyVal = choose(true, (null ?? x0), l2[0])
print(v0)
val g0 = (n: Null): Int8 =>
  val r: Int8 = match n
    is Null => x0
    else => x0
  return r
print(g0(null))
val h0 = (n: Null, c: Boolean): Int8 => if c then (null ?? x0) else x0
print([h0(null, true), h0(null, false)])
val x1: Int16 = -300
val a1: Int16 = null ?? x1
print(a1)
val b1: Int16 = nothing ?? x1
print(b1)
val f1 = (n: Null) => n ?? x1
print(f1(null))
val v1: AnyVal = choose(true, (null ?? x1), l2[0])
print(v1)
val g1 = (n: Null): Int16 =>
  val r: Int16 = match n
    is Null => x1
    else => x1
  return r
print(g1(null))
val h1 = (n: Null, c: Boolean): Int16 => if c then (null ?? x1) else x1
print([h1(null, true), h1(null, false)])
val x2: Int32 = 7
val a2: Int32 = null ?? x2
print(a2)
val b2: Int32 = nothing ?? x2
print(b2)
val f2 = (n: Null) => n ?? x2
print(f2(null))
val v2: AnyVal = choose(true, (null ?? x2), l2[0])
print(v2)
val g2 = (n: Null): Int32 =>
  val r: Int32 = match n
    is Null => x2
    else => x2
  return r
print(g2(null))
val h2 = (n: Null, c: Boolean): Int32 => if c then (null ?? x2) else x2
print([h2(null, true), h2(null, false)])
val x3: Int64 = 9000000000
val a3: Int64 = null ?? x3
print(a3)
val b3: Int64 = nothing ?? x3
print(b3)
val f3 = (n: Null) => n ?? x3
print(f3(null))
val v3: AnyVal = choose(true, (null ?? x3), l2[0])
print(v3)
val g3 = (n: Null): Int64 =>
  val r: Int64 = match n
    is Null => x3
    else => x3
  return r
print(g3(null))
val h3 = (n: Null, c: Boolean): Int64 => if c then (null ?? x3) else x3
print([h3(null, true), h3(null, false)])
val x4: UInt8 = 200
val a4: UInt8 = null ?? x4
print(a4)
val b4: UInt8 = nothing ?? x4
print(b4)
val f4 = (n: Null) => n ?? x4
print(f4(null))
val v4: AnyVal = choose(true, (null ?? x4), l2[0])
print(v4)
val g4 = (n: Null): UInt8 =>
  val r: UInt8 = match n
    is Null => x4
    else => x4
  return r
print(g4(null))
val h4 = (n: Null, c: Boolean): UInt8 => if c then (null ?? x4) else x4
print([h4(null, true), h4(null, false)])
val x5: UInt16 = 60000
val a5: UInt16 = null ?? x5
print(a5)
val b5: UInt16 = nothing ?? x5
print(b5)
val f5 = (n: Null) => n ?? x5
print(f5(null))
val v5: AnyVal = choose(true, (null ?? x5), l2[0])
print(v5)
val g5 = (n: Null): UInt16 =>
  val r: UInt16 = match n
    is Null => x5
    else => x5
  return r
print(g5(null))
val h5 = (n: Null, c: Boolean): UInt16 => if c then (null ?? x5) else x5
print([h5(null, true), h5(null, false)])
val x6: UInt32 = 4000000000
val a6: UInt32 = null ?? x6
print(a6)
val b6: UInt32 = nothing ?? x6
print(b6)
val f6 = (n: Null) => n ?? x6
print(f6(null))
val v6: AnyVal = choose(true, (null ?? x6), l2[0])
print(v6)
val g6 = (n: Null): UInt32 =>
  val r: UInt32 = match n
    is Null => x6
    else => x6
  return r
print(g6(null))
val h6 = (n: Null, c: Boolean): UInt32 => if c then (null ?? x6) else x6
print([h6(null, true), h6(null, false)])
val x7: UInt64 = 18446744073709551615
val a7: UInt64 = null ?? x7
print(a7)
val b7: UInt64 = nothing ?? x7
print(b7)
val f7 = (n: Null) => n ?? x7
print(f7(null))
val v7: AnyVal = choose(true, (null ?? x7), l2[0])
print(v7)
val g7 = (n: Null): UInt64 =>
  val r: UInt64 = match n
    is Null => x7
    else => x7
  return r
print(g7(null))
val h7 = (n: Null, c: Boolean): UInt64 => if c then (null ?? x7) else x7
print([h7(null, true), h7(null, false)])
val x8: Float32 = 0.5
val a8: Float32 = null ?? x8
print(a8)
val b8: Float32 = nothing ?? x8
print(b8)
val f8 = (n: Null) => n ?? x8
print(f8(null))
val v8: AnyVal = choose(true, (null ?? x8), l2[0])
print(v8)
val g8 = (n: Null): Float32 =>
  val r: Float32 = match n
    is Null => x8
    else => x8
  return r
print(g8(null))
val h8 = (n: Null, c: Boolean): Float32 => if c then (null ?? x8) else x8
print([h8(null, true), h8(null, false)])
val x9: Float64 = 2.5
val a9: Float64 = null ?? x9
print(a9)
val b9: Float64 = nothing ?? x9
print(b9)
val f9 = (n: Null) => n ?? x9
print(f9(null))
val v9: AnyVal = choose(true, (null ?? x9), l2[0])
print(v9)
val g9 = (n: Null): Float64 =>
  val r: Float64 = match n
    is Null => x9
    else => x9
  return r
print(g9(null))
val h9 = (n: Null, c: Boolean): Float64 => if c then (null ?? x9) else x9
print([h9(null, true), h9(null, false)])
val x10: Boolean = true
val a10: Boolean = null ?? x10
print(a10)
val b10: Boolean = nothing ?? x10
print(b10)
val f10 = (n: Null) => n ?? x10
print(f10(null))
val v10: AnyVal = choose(true, (null ?? x10), x10)
print(v10)
val g10 = (n: Null): Boolean =>
  val r: Boolean = match n
    is Null => x10
    else => x10
  return r
print(g10(null))
val h10 = (n: Null, c: Boolean): Boolean => if c then (null ?? x10) else x10
print([h10(null, true), h10(null, false)])
val x11: String = "s"
val a11: String = null ?? x11
print(a11)
val b11: String = nothing ?? x11
print(b11)
val f11 = (n: Null) => n ?? x11
print(f11(null))
val v11: AnyVal = choose(true, (null ?? x11), x11)
print(v11)
val g11 = (n: Null): String =>
  val r: String = match n
    is Null => x11
    else => x11
  return r
print(g11(null))
val h11 = (n: Null, c: Boolean): String => if c then (null ?? x11) else x11
print([h11(null, true), h11(null, false)])
val x12: R = { "a": 1 }
val a12: R = null ?? x12
print(a12)
val b12: R = nothing ?? x12
print(b12)
val f12 = (n: Null) => n ?? x12
print(f12(null))
val v12: AnyVal = choose(true, (null ?? x12), x12)
print(v12)
val g12 = (n: Null): R =>
  val r: R = match n
    is Null => x12
    else => x12
  return r
print(g12(null))
val h12 = (n: Null, c: Boolean): R => if c then (null ?? x12) else x12
print([h12(null, true), h12(null, false)])
val x13: Int32[] = [1, 2]
val a13: Int32[] = null ?? x13
print(a13)
val b13: Int32[] = nothing ?? x13
print(b13)
val f13 = (n: Null) => n ?? x13
print(f13(null))
val v13: AnyVal = choose(true, (null ?? x13), x13)
print(v13)
val g13 = (n: Null): Int32[] =>
  val r: Int32[] = match n
    is Null => x13
    else => x13
  return r
print(g13(null))
val h13 = (n: Null, c: Boolean): Int32[] => if c then (null ?? x13) else x13
print([h13(null, true), h13(null, false)])
val x14: UInt32[] = [4000000000]
val a14: UInt32[] = null ?? x14
print(a14)
val b14: UInt32[] = nothing ?? x14
print(b14)
val f14 = (n: Null) => n ?? x14
print(f14(null))
val v14: AnyVal = choose(true, (null ?? x14), x14)
print(v14)
val g14 = (n: Null): UInt32[] =>
  val r: UInt32[] = match n
    is Null => x14
    else => x14
  return r
print(g14(null))
val h14 = (n: Null, c: Boolean): UInt32[] => if c then (null ?? x14) else x14
print([h14(null, true), h14(null, false)])
"##;
    let want = vec![
        r#"-5"#,
        r#"-5"#,
        r#"-5"#,
        r#"-5.0"#,
        r#"-5"#,
        r#"[-5, -5]"#,
        r#"-300"#,
        r#"-300"#,
        r#"-300"#,
        r#"-300.0"#,
        r#"-300"#,
        r#"[-300, -300]"#,
        r#"7"#,
        r#"7"#,
        r#"7"#,
        r#"7.0"#,
        r#"7"#,
        r#"[7, 7]"#,
        r#"9000000000"#,
        r#"9000000000"#,
        r#"9000000000"#,
        r#"9000000000.0"#,
        r#"9000000000"#,
        r#"[9000000000, 9000000000]"#,
        r#"200"#,
        r#"200"#,
        r#"200"#,
        r#"200.0"#,
        r#"200"#,
        r#"[200, 200]"#,
        r#"60000"#,
        r#"60000"#,
        r#"60000"#,
        r#"60000.0"#,
        r#"60000"#,
        r#"[60000, 60000]"#,
        r#"4000000000"#,
        r#"4000000000"#,
        r#"4000000000"#,
        r#"4000000000.0"#,
        r#"4000000000"#,
        r#"[4000000000, 4000000000]"#,
        r#"18446744073709551615"#,
        r#"18446744073709551615"#,
        r#"18446744073709551615"#,
        r#"18446744073709552000"#,
        r#"18446744073709551615"#,
        r#"[18446744073709551615, 18446744073709551615]"#,
        r#"0.5"#,
        r#"0.5"#,
        r#"0.5"#,
        r#"0.5"#,
        r#"0.5"#,
        r#"[0.5, 0.5]"#,
        r#"2.5"#,
        r#"2.5"#,
        r#"2.5"#,
        r#"2.5"#,
        r#"2.5"#,
        r#"[2.5, 2.5]"#,
        r#"true"#,
        r#"true"#,
        r#"true"#,
        r#"true"#,
        r#"true"#,
        r#"[true, true]"#,
        r#"s"#,
        r#"s"#,
        r#"s"#,
        r#"s"#,
        r#"s"#,
        r#"["s", "s"]"#,
        r#"{"a": 1}"#,
        r#"{"a": 1}"#,
        r#"{"a": 1}"#,
        r#"{"a": 1}"#,
        r#"{"a": 1}"#,
        r#"[{"a": 1}, {"a": 1}]"#,
        r#"[1, 2]"#,
        r#"[1, 2]"#,
        r#"[1, 2]"#,
        r#"[1, 2]"#,
        r#"[1, 2]"#,
        r#"[[1, 2], [1, 2]]"#,
        r#"[4000000000]"#,
        r#"[4000000000]"#,
        r#"[4000000000]"#,
        r#"[4000000000]"#,
        r#"[4000000000]"#,
        r#"[[4000000000], [4000000000]]"#,
    ];
    assert_eq!(run(src), want);
    assert_eq!(run_env(src, &[("LIN_NO_OPT", "1")]), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}
