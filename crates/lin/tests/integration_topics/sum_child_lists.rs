//! Every access to a list, map, tuple or optional child of a recursive sum, after an `if` test, in a
//! `match` arm, through parameters of the child's type and from a `val` alias (#1173).

use super::*;

const PRELUDE: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, for, filter, reduce, find, some, every, concat } from "std/iter"
import { push, length, at, set, indexOf, sort, sortBy, slice, reverse, findIndex } from "std/array"
type Num = { "t": "num", "v": Int32 }
type All = { "t": "all", "k": E[], "m": { String: E }, "p": [E, Int32], "o": E | Null }
type E = Num | All
val n = (v: Int32): E => { "t": "num", "v": v }
val ev = (x: E): Int32 => if x is Num then x["v"] else 0
val opt = (x: E | Null): Int32 => if x is Null then -1 else ev(x)
val say = (v: AnyVal): Null => print(v.toString())
val root = (): E => { "t": "all", "k": [n(2), n(1)], "m": { "a": n(3) }, "p": [n(4), 9], "o": n(5) }
"#;

/// Name, body (`KS`, `MM`, `PP` and `OO` stand for the four children) and output. A case that writes
/// also prints the parent afterwards.
const CASES: &[(&str, &str, &[&str])] = &[
    ("read", r#"say(ev(KS[0]))"#, &[r#"2"#]),
    ("write", r#"KS[0] = n(50)
say(ev(KS[0]))"#, &[r#"50"#, r#"{"t": "all", "k": [{"t": "num", "v": 50}, {"t": "num", "v": 1}], "m": {"a": {"t": "num", "v": 3}}, "p": [{"t": "num", "v": 4}, 9], "o": {"t": "num", "v": 5}}"#]),
    ("set", r#"KS.set(1, n(60))"#, &[r#"{"t": "all", "k": [{"t": "num", "v": 2}, {"t": "num", "v": 60}], "m": {"a": {"t": "num", "v": 3}}, "p": [{"t": "num", "v": 4}, 9], "o": {"t": "num", "v": 5}}"#]),
    ("push", r#"KS.push(n(7))
say(KS.length())"#, &[r#"3"#, r#"{"t": "all", "k": [{"t": "num", "v": 2}, {"t": "num", "v": 1}, {"t": "num", "v": 7}], "m": {"a": {"t": "num", "v": 3}}, "p": [{"t": "num", "v": 4}, 9], "o": {"t": "num", "v": 5}}"#]),
    ("at", r#"say(opt(KS.at(1)))
say(opt(KS.at(-1)))
say(opt(KS.at(9)))"#, &[r#"1"#, r#"1"#, r#"-1"#]),
    ("find", r#"say(opt(KS.find(x => ev(x) == 1)))"#, &[r#"1"#]),
    ("findIndex", r#"say(KS.findIndex(x => ev(x) == 1))"#, &[r#"1"#]),
    ("indexOf", r#"say(KS.indexOf(KS[1]))"#, &[r#"1"#]),
    ("map", r#"say(KS.map(x => ev(x)))"#, &[r#"[2, 1]"#]),
    ("mapfn", r#"say(KS.map(ev))"#, &[r#"[2, 1]"#]),
    ("mapid", r#"say(KS.map(x => x).map(ev))"#, &[r#"[2, 1]"#]),
    ("for", r#"KS.for(x => say(ev(x)))"#, &[r#"2"#, r#"1"#]),
    ("forfn", r#"var t = 0
KS.for(x =>
  t = t + ev(x)
)
say(t)"#, &[r#"3"#]),
    ("filter", r#"say(KS.filter(x => ev(x) > 1).map(ev))"#, &[r#"[2]"#]),
    ("reduce", r#"say(KS.reduce(0, (c, x) => c + ev(x)))"#, &[r#"3"#]),
    ("some", r#"say(KS.some(x => ev(x) == 1))"#, &[r#"true"#]),
    ("every", r#"say(KS.every(x => ev(x) > 1))"#, &[r#"false"#]),
    ("sort", r#"say(KS.sort((a, b) => ev(a) - ev(b)).map(ev))"#, &[r#"[1, 2]"#]),
    ("sortBy", r#"say(KS.sortBy(ev).map(ev))"#, &[r#"[1, 2]"#]),
    ("slice", r#"say(KS.slice(1, 2).map(ev))"#, &[r#"[1]"#]),
    ("reverse", r#"say(KS.reverse().map(ev))"#, &[r#"[1, 2]"#]),
    ("concat", r#"say(KS.concat(KS).map(ev))"#, &[r#"[2, 1, 2, 1]"#]),
    ("destr", r#"val [a, b] = KS
say(ev(a) + ev(b))"#, &[r#"3"#]),
    ("destrrest", r#"val [a, ...r] = KS
say(ev(a))
say(r.map(ev))"#, &[r#"2"#, r#"[1]"#]),
    ("spread", r#"val w = [...KS, n(3)]
say(w.map(ev))"#, &[r#"[2, 1, 3]"#]),
    ("spreadfn", r#"val w = [n(3), ...KS]
say(w.map(ev))"#, &[r#"[3, 2, 1]"#]),
    ("xpat", r#"match KS
  has [x, y] => say(ev(x) + ev(y))
  else => say("no")"#, &[r#"3"#]),
    ("xrest", r#"match KS
  has [x, ...r] => say(r.map(ev))
  else => say("no")"#, &[r#"[1]"#]),
    ("str", r#"say(KS)
say(KS[0])"#, &[r#"[{"t": "num", "v": 2}, {"t": "num", "v": 1}]"#, r#"{"t": "num", "v": 2}"#]),
    ("eq", r#"say(KS[0] == n(2))"#, &[r#"true"#]),
    ("mapread", r#"say(opt(MM["a"]))"#, &[r#"3"#]),
    ("mapwrite", r#"MM["b"] = n(8)
say(opt(MM["b"]))"#, &[r#"8"#, r#"{"t": "all", "k": [{"t": "num", "v": 2}, {"t": "num", "v": 1}], "m": {"a": {"t": "num", "v": 3}, "b": {"t": "num", "v": 8}}, "p": [{"t": "num", "v": 4}, 9], "o": {"t": "num", "v": 5}}"#]),
    ("mapalias", r#"val m = MM
m["a"] = n(31)
say(opt(m["a"]))"#, &[r#"31"#, r#"{"t": "all", "k": [{"t": "num", "v": 2}, {"t": "num", "v": 1}], "m": {"a": {"t": "num", "v": 31}}, "p": [{"t": "num", "v": 4}, 9], "o": {"t": "num", "v": 5}}"#]),
    ("tup", r#"say(ev(PP[0]) + PP[1])"#, &[r#"13"#]),
    ("tupdestr", r#"val [a, b] = PP
say(ev(a) + b)"#, &[r#"13"#]),
    ("tupalias", r#"val p = PP
say(ev(p[0]))
say(p[0])"#, &[r#"4"#, r#"{"t": "num", "v": 4}"#]),
    ("tupxpat", r#"match PP
  has [x, y] => say(ev(x) + y)
  else => say("no")"#, &[r#"13"#]),
    ("opt", r#"say(opt(OO))
val o = OO
if o != null then
  say(ev(o))
  say(o)"#, &[r#"5"#, r#"5"#, r#"{"t": "num", "v": 5}"#]),
    ("optwrite", r#"OO = n(6)
say(opt(OO))"#, &[r#"6"#, r#"{"t": "all", "k": [{"t": "num", "v": 2}, {"t": "num", "v": 1}], "m": {"a": {"t": "num", "v": 3}}, "p": [{"t": "num", "v": 4}, 9], "o": {"t": "num", "v": 6}}"#]),
    ("findfn", r#"say(opt(KS.find(x => true)))"#, &[r#"2"#]),
];

const WRITES: &[&str] = &["write", "set", "push", "mapwrite", "mapalias", "optwrite"];

#[derive(Clone, Copy, PartialEq)]
enum Context {
    If,
    Match,
    Param,
    Alias,
}

fn indent(body: &str, by: usize) -> String {
    body.lines().map(|l| format!("{}{l}\n", " ".repeat(by))).collect()
}

fn function(context: Context, name: &str, body: &str) -> String {
    let after = if WRITES.contains(&name) { "say(s)" } else { "null" };
    let names = match context {
        Context::If | Context::Match => [r#"s["k"]"#, r#"s["m"]"#, r#"s["p"]"#, r#"s["o"]"#],
        Context::Alias => ["ks", r#"s["m"]"#, r#"s["p"]"#, r#"s["o"]"#],
        Context::Param => ["ks", "mm", "pp", "oo"],
    };
    let body = ["KS", "MM", "PP", "OO"].iter().zip(names).fold(body.to_string(), |b, (from, to)| b.replace(from, to));
    match context {
        Context::If => format!("val c_{name} = (s: E): Null =>\n  if s is All then\n{}  return {after}\n", indent(&body, 4)),
        Context::Alias => format!(
            "val c_{name} = (s: E): Null =>\n  if s is All then\n    val ks = s[\"k\"]\n{}  return {after}\n",
            indent(&body, 4)
        ),
        Context::Match => format!(
            "val c_{name} = (s: E): Null =>\n  match s\n    is All =>\n{}    else => say(\"no\")\n  return {after}\n",
            indent(&body, 6)
        ),
        Context::Param => format!(
            "val g_{name} = (ks: E[], mm: {{ String: E }}, pp: [E, Int32], oo: E | Null): Null =>\n{}  return null\nval c_{name} = (s: E): Null =>\n  if s is All then\n    g_{name}(s[\"k\"], s[\"m\"], s[\"p\"], s[\"o\"])\n  return {after}\n",
            indent(&body, 2)
        ),
    }
}

fn check(context: Context) {
    // A parameter cannot be reassigned, so the field write has no parameter form.
    let cases: Vec<_> = CASES.iter().filter(|(name, ..)| !(context == Context::Param && *name == "optwrite")).collect();
    let mut source = PRELUDE.to_string();
    for (name, body, _) in &cases {
        source.push_str(&function(context, name, body));
    }
    let mut expected = Vec::new();
    for (name, _, output) in &cases {
        source.push_str(&format!("print(\"{name}\")\nc_{name}(root())\n"));
        expected.push(name.to_string());
        expected.extend(output.iter().map(|l| l.to_string()));
    }
    assert_eq!(run(&source), expected);
    if let Some(out) = run_asan_case(&source, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_recursive_sum_children_after_an_if_test() {
    check(Context::If);
}

#[test]
fn test_recursive_sum_children_in_a_match_arm() {
    check(Context::Match);
}

#[test]
fn test_recursive_sum_children_through_parameters() {
    check(Context::Param);
}

#[test]
fn test_recursive_sum_children_from_a_val_alias() {
    check(Context::Alias);
}

/// A nullable child list makes the type a boxed union rather than a sum node.
#[test]
fn test_lists_beside_a_nullable_child_list_hold_their_values() {
    let source = r#"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
import { push } from "std/array"
type Num = { "t": "num", "v": Int32 }
type All = { "t": "all", "c": E[] | Null, "d": E[][], "m": { String: E[] } }
type E = Num | All
val n = (v: Int32): E => { "t": "num", "v": v }
val ev = (x: E): Int32 => if x is Num then x["v"] else -1
val say = (v: AnyVal): Null => print(v.toString())
val f = (s: E): Null =>
  if s is All then
    val c = s["c"]
    if c != null then
      say(c.map(ev))
      c[0] = n(50)
      c.push(n(51))
  return say(s)
f({ "t": "all", "c": [n(1)], "d": [[n(2)]], "m": { "a": [n(3)] } })
"#;
    let expected = [
        "[1]",
        r#"{"t": "all", "c": [{"t": "num", "v": 50}, {"t": "num", "v": 51}], "d": [[{"t": "num", "v": 2}]], "m": {"a": [{"t": "num", "v": 3}]}}"#,
    ];
    assert_eq!(run(source), expected);
    if let Some(out) = run_asan_case(source, true, true) {
        assert_eq!(out, expected);
    }
}
