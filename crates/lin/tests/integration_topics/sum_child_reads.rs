//! A child read through a recursive sum's self-reference is the sum's node, and every consumer of
//! it sees that (#1173).

use super::*;

const PRELUDE: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
import { push, length } from "std/array"
type E = { "type": "n", "v": Int32 } | { "type": "a", "l": E } | { "type": "b", "k": E[] } | { "type": "t", "p": [E, Int32] }
val anyS = (x: AnyVal): String => x.toString()
val leaf: E = { "type": "n", "v": 2 }
val a: E = { "type": "a", "l": leaf }
val b: E = { "type": "b", "k": [leaf] }
val t: E = { "type": "t", "p": [leaf, 1] }
"#;

const LEAF: &str = r#"{"type": "n", "v": 2}"#;

fn assert_reads_leaf(arg: &str, body: &str) {
    let out = run(&format!("{PRELUDE}val f = (s: E): String =>\n{body}\n  return \"other\"\nprint(f({arg}))\n"));
    assert_eq!(out, vec![LEAF.to_string()], "{body}");
}

#[test]
fn test_a_narrowed_recursive_child_reads_as_its_value() {
    for (tag, arg, read) in [("a", "a", "s[\"l\"]"), ("b", "b", "s[\"k\"][0]"), ("t", "t", "s[\"p\"][0]")] {
        for use_ in ["c.toString()", "\"${c.toString()}\"", "anyS(c)"] {
            assert_reads_leaf(arg, &format!("  if s[\"type\"] == \"{tag}\" then\n    val c = {read}\n    return {use_}"));
        }
        assert_reads_leaf(arg, &format!("  if s[\"type\"] == \"{tag}\" then\n    return anyS({read})"));
        assert_reads_leaf(
            arg,
            &format!("  if s[\"type\"] == \"{tag}\" then\n    val w = [{read}]\n    val v: AnyVal = w[0]\n    return v.toString()"),
        );
    }
    assert_reads_leaf("a", "  if s[\"type\"] == \"a\" then\n    val c = s[\"l\"]\n    val g = () => anyS(c)\n    return g()");
}

#[test]
fn test_a_recursive_child_bound_by_a_pattern_reads_as_its_value() {
    for (arg, pattern, bound) in [("a", "\"type\": \"a\", l", "l"), ("b", "\"type\": \"b\", k", "k[0]")] {
        assert_reads_leaf(arg, &format!("  val r = match s\n    has {{ {pattern} }} => anyS({bound})\n    else => \"other\"\n  return r"));
    }
}

#[test]
fn test_a_recursive_child_list_maps_over_its_values() {
    assert_reads_leaf("b", "  if s[\"type\"] == \"b\" then\n    return s[\"k\"].map(c => anyS(c))[0]");
}

#[test]
fn test_writes_through_a_recursive_child_list_reach_the_parent() {
    let out = run(&format!(
        "{PRELUDE}val add = (xs: E[]): Null => xs.push(leaf)
val change = (k: E[]): Null =>
  add(k)
  k[0] = {{ \"type\": \"n\", \"v\": 7 }}
  return print(k.length().toString())
val read = (s: E): Null =>
  if s[\"type\"] == \"b\" then
    val k = s[\"k\"]
    change(k)
    change(s[\"k\"])
  return print(s.toString())
val bound = (s: E): Null =>
  match s
    has {{ \"type\": \"b\", k }} => change(k)
    else => print(\"other\")
  return print(s.toString())
read({{ \"type\": \"b\", \"k\": [leaf] }})
bound({{ \"type\": \"b\", \"k\": [leaf] }})
"
    ));
    let parent = |tail: &str| format!("{{\"type\": \"b\", \"k\": [{{\"type\": \"n\", \"v\": 7}}, {tail}]}}");
    assert_eq!(out, vec!["2".to_string(), "3".to_string(), parent(&format!("{LEAF}, {LEAF}")), "2".to_string(), parent(LEAF)]);
}
