//! Stores through a list, map or nested record read from a recursive union or record.

use super::*;

const PRELUDE: &str = r#"import { print } from "std/io"
import { push, set, append, prepend } from "std/array"
import { for } from "std/iter"
type Num = { "t": "num", "v": Int32 }
type All = { "t": "all", "c": E[] | Null, "m": { String: E } | Null, "r": { "in": E[] | Null } }
type Nam = { "t": "nam", "s": String }
type E = Num | All | Nam
val one: Num = { "t": "num", "v": 1 }
val all = (): E => { "t": "all", "c": [{ "t": "num", "v": 1 }], "m": {}, "r": { "in": [] } }
"#;

fn check(body: &str, expected: &[&str]) {
    let source = format!("{PRELUDE}{body}");
    assert_eq!(run(&source), expected);
    if let Some(out) = run_asan_case(&source, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_a_record_literal_stored_through_a_narrowed_field_is_an_element_of_the_union() {
    check(
        r#"val addOpt = (a: E[] | Null): Null =>
  if a != null then a.push({ "t": "num", "v": 6 })
  return null
val byIs = (s: E): Null =>
  if s is All then
    val c = s["c"]
    if c != null then
      c.push({ "t": "num", "v": 2 })
      c[0] = { "t": "num", "v": 3 }
      s["c"] = c.append({ "t": "num", "v": 4 }).prepend({ "t": "num", "v": 5 })
      addOpt(s["c"])
      c.set(0, { "t": "num", "v": 9 })
    val m = s["m"]
    if m != null then m["k"] = { "t": "num", "v": 7 }
  return null
val byTag = (s: E): Null =>
  if s["t"] == "all" then
    val c = s["c"]
    if c != null then c.push({ "t": "num", "v": 8 })
    val inner = s["r"]["in"]
    if inner != null then inner.push({ "t": "num", "v": 2 })
  return null
val e = all()
byIs(e)
byTag(e)
print(e)
"#,
        &[r#"{"t": "all", "c": [{"t": "num", "v": 5}, {"t": "num", "v": 3}, {"t": "num", "v": 2}, {"t": "num", "v": 4}, {"t": "num", "v": 6}, {"t": "num", "v": 8}], "m": {"k": {"t": "num", "v": 7}}, "r": {"in": [{"t": "num", "v": 2}]}}"#],
    );
}

#[test]
fn test_a_nested_field_of_a_sum_is_written_without_a_narrowing_and_behind_a_tag_test() {
    check(
        r#"type One = { "t": "one", "d": { "in": E2[] | Null } }
type Two = { "t": "two", "v": Int32 }
type E2 = One | Two
val bare = (s: E2): Null => s["d"]["in"] = [{ "t": "two", "v": 2 }]
val tagged = (s: E2): Null =>
  if s["t"] == "one" then s["d"]["in"] = [{ "t": "two", "v": 3 }]
  return null
val e: E2 = { "t": "one", "d": { "in": [] } }
bare(e)
print(e)
tagged(e)
print(e)
val other: E2 = { "t": "two", "v": 1 }
bare(other)
print(other)
"#,
        &[r#"{"t": "one", "d": {"in": [{"t": "two", "v": 2}]}}"#, r#"{"t": "one", "d": {"in": [{"t": "two", "v": 3}]}}"#, r#"{"t": "two", "v": 1}"#],
    );
}

#[test]
fn test_a_field_of_a_recursive_record_held_in_a_map_is_written() {
    check(
        r#"type N = { "v": Int32, "k": N[] | Null }
type R = { "in": N[] | Null, "n": Int32, "one": N | Null }
val w = (s: { String: R }, key: String): Null =>
  s[key]["in"] = [{ "v": 7, "k": null }]
  s[key]["n"] = 2
  val made: N = { "v": 3, "k": null }
  s[key]["one"] = made
  return null
val e: { String: R } = { "d": { "in": [], "n": 1, "one": null } }
w(e, "d")
w(e, "missing")
print(e)
"#,
        &[r#"{"d": {"in": [{"v": 7, "k": null}], "n": 2, "one": {"v": 3, "k": null}}}"#],
    );
}

#[test]
fn test_a_test_naming_a_group_of_variants_narrows_to_the_group() {
    check(
        r#"type NN = Num | Nam
val two = (n: NN): Null => print(n)
val w = (s: E): Null =>
  if s is NN then two(s) else print("all")
  return null
val early = (s: E): Null =>
  if !(s is NN) then return null
  two(s)
  return null
w(one)
w({ "t": "nam", "s": "q" })
w(all())
early({ "t": "nam", "s": "e" })
early(all())
"#,
        &[r#"{"t": "num", "v": 1}"#, r#"{"t": "nam", "s": "q"}"#, "all", r#"{"t": "nam", "s": "e"}"#],
    );
}

#[test]
fn test_a_record_field_read_from_a_narrowed_recursive_variant_is_written() {
    check(
        r#"type Rc = { "n": Int32, "tags": Int32[] }
type One = { "t": "one", "c": E2[] | Null, "rec": Rc | Null }
type Two = { "t": "two", "v": Int32 }
type E2 = One | Two
val say = (r: Rc | Null): Null => print(if r == null then "none" else "${r["n"]} ${r["tags"]}")
val bump = (x: Rc | Null): Null =>
  if x != null then
    x["n"] = x["n"] + 1
    x["tags"].push(x["n"])
  return null
val byIs = (s: E2): Null =>
  if s is One then
    bump(s["rec"])
    val x = s["rec"]
    if x is Rc then x["n"] = x["n"] + 1
  return null
val byTag = (s: E2): Null =>
  if s["t"] == "one" then
    val x = s["rec"]
    if x != null then x["n"] = x["n"] + 1
  return null
val byMatch = (s: E2): Null =>
  match s
    is One => bump(s["rec"])
    else => print("two")
val early = (s: E2): Null =>
  if !(s is One) then return null
  val x = s["rec"]
  if x == null then return null
  x["n"] = x["n"] + 1
  return null
val own: Rc = { "n": 1, "tags": [] }
val lit: E2 = { "t": "one", "c": null, "rec": { "n": 1, "tags": [] } }
val named: E2 = { "t": "one", "c": null, "rec": own }
val typed: One = { "t": "one", "c": null, "rec": null }
typed["rec"] = { "n": 10, "tags": [] }
val stored: E2 = typed
val empty: E2 = { "t": "one", "c": null, "rec": null }
[lit, named, stored, empty].for(s =>
  byIs(s)
  byTag(s)
  byMatch(s)
  early(s)
  if s is One then say(s["rec"]))
say(own)
"#,
        &["6 [2, 5]", "6 [2, 5]", "15 [11, 14]", "none", "6 [2, 5]"],
    );
}

#[test]
fn test_a_map_literal_in_a_union_field_of_a_recursive_variant_is_built() {
    check(
        r#"type Tag = { "t": "tag", "m": { String: E2 } | Int32 }
type E2 = Num | Tag
val e: E2 = { "t": "tag", "m": { "a": { "t": "num", "v": 1 } } }
if e is Tag then
  val m = e["m"]
  if !(m is Int32) then m["b"] = { "t": "num", "v": 2 }
print(e)
"#,
        &[r#"{"t": "tag", "m": {"a": {"t": "num", "v": 1}, "b": {"t": "num", "v": 2}}}"#],
    );
}
