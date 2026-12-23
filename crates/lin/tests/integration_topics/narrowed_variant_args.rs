//! A value an `is` test has narrowed to one member of a union, passed where that member is wanted and
//! written through (#1173).

use super::*;

const PRELUDE: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
type A = { "t": "a", "v": Int32, "k": E[] }
type B = { "t": "b", "s": String }
type C = { "t": "c", "n": Int32 }
type E = A | B | C
val say = (v: AnyVal): Null => print(v.toString())
val g = (q: A): Null => say(q["v"])
val h = (q: A | B): Null => say(q)
val a = (): E => { "t": "a", "v": 1, "k": [] }
val b = (): E => { "t": "b", "s": "z" }
"#;

#[test]
fn test_an_if_test_lets_the_variant_be_passed() {
    let source = format!(
        "{PRELUDE}{}",
        r#"val inside = (s: E): Null =>
  if s is A then
    g(s)
  return null
val early = (s: E): Null =>
  if !(s is A) then return null
  g(s)
  val q: A = s
  g(q)
  return null
val otherwise = (s: E): Null =>
  if s is C then
    say("c")
  else
    h(s)
  return null
val pick = (s: E): A =>
  if s is A then return s
  return { "t": "a", "v": 2, "k": [] }
inside(a())
inside(b())
early(a())
otherwise(b())
otherwise({ "t": "c", "n": 3 })
say(pick(a())["v"])
say(pick(b())["v"])
"#
    );
    let expected = ["1", "1", "1", r#"{"t": "b", "s": "z"}"#, "c", "1", "2"];
    assert_eq!(run(&source), expected);
    if let Some(out) = run_asan_case(&source, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_a_write_through_a_narrowed_sum_that_would_be_a_copy_is_refused() {
    let source = format!(
        "{PRELUDE}{}",
        r#"val change = (q: A): Null =>
  q["v"] = 9
  return null
val f = (s: E): Null =>
  if s is A then
    change(s)
  return say(s)
f(a())
"#
    );
    let (ok, out) = check_source(&source);
    assert!(!ok && out.contains("would not reach `s`") && out.contains("pass the whole sum"), "{out}");
}

#[test]
fn test_assigning_the_variable_drops_the_test() {
    for body in [
        "  if s is A then\n    s = b()\n    g(s)\n",
        "  val reset = (): Null =>\n    s = b()\n    return null\n  if s is A then\n    reset()\n    g(s)\n",
        "  if s is A then\n    range(0, 2).for(i =>\n      g(s)\n      s = b()\n    )\n",
    ] {
        let source = format!("{PRELUDE}val f = (): Null =>\n  var s: E = a()\n{body}  return null\nf()\n");
        let (ok, out) = check_source(&source);
        assert!(!ok && out.contains("expected A"), "{body}\n{out}");
    }
}

/// A list or other non-sum field beside a member makes the union a boxed one. Its narrowed value is
/// the original record, so writes through it and through its fields reach it.
#[test]
fn test_writes_through_a_narrowed_boxed_union_reach_the_original() {
    for (other, test, value) in [("Null", "c != null", "null"), ("String", "!(c is String)", "\"none\"")] {
        for (open, close) in [("if s is All then", ""), ("match s\n    is All =>", "    else => say(\"no\")\n")] {
            let indent = if close.is_empty() { "    " } else { "      " };
            let body = [
                "val c = s[\"c\"]".to_string(),
                format!("if {test} then"),
                "  c[0] = n(50)".to_string(),
                "  c.push(n(51))".to_string(),
                "s[\"d\"][0][0] = n(60)".to_string(),
                "s[\"m\"][\"x\"] = [n(70)]".to_string(),
                "say(first(s))".to_string(),
                "change(s)".to_string(),
            ]
            .map(|line| format!("{indent}{line}\n"))
            .concat();
            let source = format!(
                r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ push }} from "std/array"
type Num = {{ "t": "num", "v": Int32 }}
type All = {{ "t": "all", "v": Int32, "c": E[] | {other}, "d": E[][], "m": {{ String: E[] }} }}
type E = Num | All
val n = (v: Int32): E => {{ "t": "num", "v": v }}
val say = (v: AnyVal): Null => print(v.toString())
val first = (x: All): Int32 => x["v"]
val change = (x: All): Null =>
  x["v"] = 9
  return null
val f = (s: E): Null =>
  {open}
{body}{close}  return say(s)
f({{ "t": "all", "v": 1, "c": [n(1)], "d": [[n(2)]], "m": {{}} }})
f({{ "t": "all", "v": 1, "c": {value}, "d": [[n(2)]], "m": {{}} }})
"#
            );
            let rest = r#""d": [[{"t": "num", "v": 60}]], "m": {"x": [{"t": "num", "v": 70}]}}"#;
            let list = r#"[{"t": "num", "v": 50}, {"t": "num", "v": 51}]"#;
            let empty = if other == "Null" { "null" } else { "\"none\"" };
            let expected = [
                "1".to_string(),
                format!(r#"{{"t": "all", "v": 9, "c": {list}, {rest}"#),
                "1".to_string(),
                format!(r#"{{"t": "all", "v": 9, "c": {empty}, {rest}"#),
            ];
            assert_eq!(run(&source), expected, "{other} {open}");
            if let Some(out) = run_asan_case(&source, true, true) {
                assert_eq!(out, expected, "{other} {open}");
            }
        }
    }
}
