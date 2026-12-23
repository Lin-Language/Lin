//! A record literal selects a union member by an integer-literal tag as it does by a string one (#1175).

use super::*;

const PRELUDE: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
type S = { "t": 1, "v": Int32 } | { "t": -2, "v": Int32, "w": Int32 }
val show = (s: S): String =>
  return match s
    has { "t": 1, v } => "one ${v.toString()}"
    else => "other"
"#;

#[test]
fn test_an_integer_tagged_record_literal_selects_its_union_member() {
    let out = run(&format!(
        "{PRELUDE}val x: S = {{ \"t\": 1, \"v\": 5 }}
val xs: S[] = [{{ \"t\": -2, \"v\": 6, \"w\": 7 }}, x]
val mk = (): S => {{ \"t\": 1, \"v\": 8 }}
val k: 1 = 1
val y: S = {{ \"t\": k, \"v\": 9 }}
print(show(x))
print(show(xs[0]))
print(show(mk()))
print(show(y))
print(show({{ \"t\": -2, \"v\": 1, \"w\": 2 }}))
"
    ));
    assert_eq!(out, vec!["one 5", "other", "one 8", "one 9", "other"]);
}

#[test]
fn test_an_unknown_integer_tag_is_refused() {
    let err = run_expect_err(&format!("{PRELUDE}val x: S = {{ \"t\": 3, \"v\": 1 }}\n"));
    assert!(err.contains("expected a discriminant tag in [-2, 1]"), "{err}");
}

#[test]
fn test_a_literal_with_no_tagged_member_is_refused_in_a_tagged_only_union() {
    for (tags, unknown, listed) in [(["1", "2"], "3", "[1, 2]"), ([r#""a""#, r#""b""#], r#""z""#, r#"["a", "b"]"#)] {
        let [first, second] = tags;
        let err = run_expect_err(&format!(
            "type U = {{ \"t\": {first}, \"v\": Int32 }} | {{ \"t\": {second}, \"v\": Int32 }}
val x: U = {{ \"t\": {unknown}, \"v\": 5 }}
"
        ));
        assert!(err.contains("does not match any variant"), "{unknown}: {err}");
        assert!(err.contains(&format!("expected a discriminant tag in {listed}")), "{unknown}: {err}");
    }
}

#[test]
fn test_a_literal_may_be_the_untagged_member_of_a_tagged_union() {
    let cases = [
        (r#"{ "t": 1, "v": 5 }"#, "A", r#"{"t": 1, "v": 5}"#),
        (r#"{ "t": 7, "v": 5 }"#, "B", r#"{"v": 5, "t": 7}"#),
        (r#"{ "v": 5 }"#, "B", r#"{"v": 5}"#),
        (r#"{ "t": k, "v": 5 }"#, "A", r#"{"t": 1, "v": 5}"#),
    ];
    for (literal, member, shown) in cases {
        let out = run(&format!(
            r#"import {{ print }} from "std/io"
type A = {{ "t": 1, "v": Int32 }}
type B = {{ "v": Int32 }}
val k: 1 = 1
val x: A | B = {literal}
print(if x is A then "A" else "B")
print(x)
"#
        ));
        assert_eq!(out, [member, shown], "{literal}");
    }
}

#[test]
fn test_a_literal_in_a_union_of_a_tagged_member_a_record_and_error() {
    let prelude = r#"import { print } from "std/io"
type A = { "type": "a", "v": Int32 }
type R = { "n": Int32, "s": String }
"#;
    let cases = [
        (r#"{ "type": "a", "v": 1 }"#, "A"),
        (r#"{ "n": 1, "s": "q" }"#, "R"),
        (r#"{ "type": "error", "message": "m" }"#, "Error"),
    ];
    for (literal, member) in cases {
        let out = run(&format!(
            "{prelude}val x: A | R | Error = {literal}
print(if x is A then \"A\" else (if x is R then \"R\" else (if x is Error then \"Error\" else \"?\")))
"
        ));
        assert_eq!(out, [member], "{literal}");
    }
    let err = run_expect_err(&format!("{prelude}val x: A | R | Error = {{ \"type\": \"zzz\", \"v\": 1 }}\n"));
    assert!(err.contains("Expected type A | R |"), "{err}");
}
