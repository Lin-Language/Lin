//! A pattern binding of a sum's field reads it with the type of the variant the pattern selected.

use super::*;

const IMPORTS: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
"#;

/// `S` has a `v` field of type `a` in variant "one" and `b` in variant "two".
fn two_variants(a: &str, b: &str) -> String {
    format!("{IMPORTS}type S = {{ \"type\": \"one\", \"v\": {a} }} | {{ \"type\": \"two\", \"v\": {b} }}\n")
}

#[test]
fn test_binding_takes_the_type_of_the_selected_variant() {
    let kinds = [
        ("Int32", "7", "7"),
        ("String", "\"s\"", "s"),
        ("{ \"a\": Int32 }", "{ \"a\": 1 }", "{\"a\": 1}"),
        ("Int32[]", "[1, 2]", "[1, 2]"),
        ("Int32 | String", "\"u\"", "u"),
        ("String | Null", "null", "null"),
        ("Float64", "2.5", "2.5"),
    ];
    let pairs = [(2, 0), (1, 2), (3, 0), (4, 2), (5, 0), (6, 1), (3, 2)];
    let matches = [
        "  return match s\n    has { \"type\": \"one\", v } => print(v)\n    has { \"type\": \"two\", v } => print(v)\n",
        "  return match s\n    is { \"type\": \"one\", v } => print(v)\n    is { \"type\": \"two\", v } => print(v)\n",
        "  return match s\n    has { \"type\": \"one\", v, ...others } => print(v)\n    else => print(s[\"v\"])\n",
        "  val { v } = s\n  return print(v)\n",
    ];
    for (i, j) in pairs {
        for (a, b) in [(kinds[i], kinds[j]), (kinds[j], kinds[i])] {
            for body in matches {
                let src = format!(
                    "{}val f = (s: S): Null =>\n{body}val x: S = {{ \"type\": \"one\", \"v\": {} }}\nval y: S = {{ \"type\": \"two\", \"v\": {} }}\nf(x)\nf(y)\n",
                    two_variants(a.0, b.0),
                    a.1,
                    b.1
                );
                assert_eq!(run(&src), vec![a.2, b.2], "{src}");
            }
        }
    }
}

#[test]
fn test_binding_over_several_selected_variants_takes_the_union_of_their_fields() {
    for (a, va, b, vb, out) in [
        ("Int32", "7", "{ \"a\": Int32 }", "{ \"a\": 1 }", ["7", "{\"a\": 1}"]),
        ("Int32", "7", "Float64", "2.5", ["7", "2.5"]),
        ("Int32[]", "[1]", "String[]", "[\"q\"]", ["[1]", "[\"q\"]"]),
    ] {
        let src = format!(
            "{IMPORTS}type S = {{ \"type\": \"one\", \"v\": {a} }} | {{ \"type\": \"two\", \"v\": {b} }} | {{ \"type\": \"three\", \"v\": {a} }}
val f = (s: S): Null =>
  return match s
    has {{ \"type\": \"two\", v }} => print(v)
    has {{ v }} => print(v)
    else => print(\"no\")
val x: S = {{ \"type\": \"one\", \"v\": {va} }}
val y: S = {{ \"type\": \"two\", \"v\": {vb} }}
f(x)
f(y)
"
        );
        assert_eq!(run(&src), out, "{src}");
    }
}

#[test]
fn test_binding_a_union_of_tagged_records_from_several_variants() {
    let out = run(r#"import { print } from "std/io"
type S = { "type": "one", "v": { "k": "p", "a": Int32 } } | { "type": "two", "v": { "k": "q", "b": String } }
val show = (e: { "k": "p", "a": Int32 } | { "k": "q", "b": String }): Null =>
  return match e
    is { "k": "p", a } => print(a)
    is { "k": "q", b } => print(b)
val f = (s: S): Null =>
  return match s
    has { v } => show(v)
    else => print("no")
val x: S = { "type": "one", "v": { "k": "p", "a": 1 } }
val y: S = { "type": "two", "v": { "k": "q", "b": "z" } }
f(x)
f(y)
"#);
    assert_eq!(out, vec!["1", "z"]);
}

#[test]
fn test_nested_and_nullable_patterns_bind_from_the_selected_variant() {
    let out = run(&format!(
        "{}type W = {{ \"w\": S }}
val inner = (s: W): Null =>
  return match s
    has {{ \"w\": {{ \"type\": \"one\", v }} }} => print(v)
    has {{ \"w\": {{ \"type\": \"two\", v }} }} => print(v)
    else => print(\"no\")
val element = (s: S[]): Null =>
  return match s
    has [{{ \"type\": \"one\", v }}] => print(v)
    has [{{ \"type\": \"two\", v }}] => print(v)
    else => print(\"no\")
val nullable = (s: S | Null): Null =>
  return match s
    has {{ \"type\": \"one\", v }} => print(v)
    has {{ \"type\": \"two\", v }} => print(v)
    else => print(\"no\")
inner({{ \"w\": {{ \"type\": \"one\", \"v\": {{ \"a\": 1 }} }} }})
inner({{ \"w\": {{ \"type\": \"two\", \"v\": 5 }} }})
element([{{ \"type\": \"one\", \"v\": {{ \"a\": 2 }} }}])
element([{{ \"type\": \"two\", \"v\": 6 }}])
nullable({{ \"type\": \"one\", \"v\": {{ \"a\": 3 }} }})
nullable({{ \"type\": \"two\", \"v\": 7 }})
nullable(null)
",
        two_variants("{ \"a\": Int32 }", "Int32")
    ));
    assert_eq!(out, vec!["{\"a\": 1}", "5", "{\"a\": 2}", "6", "{\"a\": 3}", "7", "no"]);
}

#[test]
fn test_binding_a_recursive_child_that_shares_its_name_with_a_scalar() {
    for arm in ["has", "is"] {
        let src = format!(
            "{IMPORTS}type E = {{ \"type\": \"n\", \"v\": Int32 }} | {{ \"type\": \"a\", \"v\": E, \"r\": E }}
val f = (s: E): Int32 =>
  return match s
    {arm} {{ \"type\": \"n\", v }} => v
    {arm} {{ \"type\": \"a\", v, r }} => f(v) + f(r)
print(f({{ \"type\": \"a\", \"v\": {{ \"type\": \"n\", \"v\": 2 }}, \"r\": {{ \"type\": \"n\", \"v\": 3 }} }}))
"
        );
        assert_eq!(run(&src), vec!["5"], "{src}");
    }
}
