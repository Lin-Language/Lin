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
