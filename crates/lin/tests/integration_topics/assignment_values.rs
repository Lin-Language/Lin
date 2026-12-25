//! What an assignment evaluates to (spec §8): the value assigned, at its own type, whatever the
//! slot holds it as.

use super::*;

const TYPES: &str = r#"import { print } from "std/io"
import { push } from "std/array"
import { for, range } from "std/iter"
type C = { "a": Int32, "b": String }
type T = { "x": Int32, "y": Int32 }
type E = { "z": String }
type H = { "h": C }
val same = (c: C): C => c
"#;

/// The destinations of a store of a `C` that holds it at another type: name, type, initial value
/// and the place assigned.
const DESTINATIONS: [(&str, &str, &str, &str); 7] = [
    ("list", "(C|T)[]", r#"[{ "x": 1, "y": 2 }]"#, "d[0]"),
    ("nullable", "(C|T|Null)[]", "[null]", "d[0]"),
    ("three", "(C|T|E)[]", r#"[{ "z": "q" }]"#, "d[0]"),
    ("map", "{ String: C|T }", "{}", r#"d["k"]"#),
    ("field", r#"{ "f": C|T }"#, r#"{ "f": { "x": 1, "y": 2 } }"#, r#"d["f"]"#),
    ("anyval", "AnyVal[]", "[1]", "d[0]"),
    ("nested", "(C|T)[][]", r#"[[{ "x": 1, "y": 2 }]]"#, "d[0][0]"),
];

/// Each consumer of the value of `PLACE = w`, printing what it read.
const CONSUMERS: [&str; 9] = [
    "val r = if go_on then PLACE = w else null\n  print(r)",
    "if go_on then PLACE = w\n  print(\"after\")",
    "val r = match w[\"a\"]\n    is Int32 => PLACE = w\n    else => w\n  print(r)",
    "print(same(PLACE = w))",
    "val r: C[] = [(PLACE = w)]\n  print(r)",
    "var r: C[] = []\n  r.push(PLACE = w)\n  print(r)",
    "val r: H = { \"h\": (PLACE = w) }\n  print(r)",
    "var r: C[] = [w]\n  val q = (r[0] = (PLACE = w))\n  print(q)\n  print(r)",
    "range(0, 50).for(_ =>\n    val r: C[] = [(PLACE = w)]\n    if r[0][\"a\"] != w[\"a\"] then print(\"wrong\")\n  )\n  print(\"looped\")",
];

fn check(source: &str, expected: &[String]) {
    assert_eq!(run(source), expected, "{source}");
    if let Some(out) = run_asan_case(source, true, true) {
        assert_eq!(out, expected, "{source}");
    }
}

/// The value stored is a `C` parameter, or with `narrowed` an `AnyVal` one under `if w is C`, which
/// converts it where it is stored. The object passed then has a field `C` does not.
fn consumer_programs(narrowed: bool) {
    let record = r#"{"a": 8, "b": "d"}"#;
    let printed = [
        record.to_string(),
        "after".to_string(),
        record.to_string(),
        record.to_string(),
        format!("[{record}]"),
        format!("[{record}]"),
        format!(r#"{{"h": {record}}}"#),
        format!("{record}\n[{record}]"),
        "looped".to_string(),
    ];
    // An `AnyVal` slot takes the value as `AnyVal`, so nothing narrows it there.
    for (name, ty, init, place) in DESTINATIONS.into_iter().filter(|d| !narrowed || d.0 != "anyval") {
        let mut source = TYPES.to_string();
        let mut calls = String::new();
        let mut expected = Vec::new();
        for (i, consumer) in CONSUMERS.iter().enumerate() {
            let body = consumer.replace("PLACE", place);
            let body = if narrowed {
                format!("if w is C then\n    {}", body.replace('\n', "\n  "))
            } else {
                body
            };
            let param = if narrowed { "AnyVal" } else { "C" };
            source.push_str(&format!(
                "val go{i} = (d: {ty}, w: {param}, go_on: Boolean): Null =>\n  {body}\n  return null\nval dest{i}: {ty} = {init}\n"
            ));
            let more = if narrowed { ", \"more\": true" } else { "" };
            calls.push_str(&format!("go{i}(dest{i}, {{ \"a\": 8, \"b\": \"d\"{more} }}, true)\n"));
            expected.extend(printed[i].lines().map(str::to_string));
        }
        source.push_str(&calls);
        eprintln!("destination: {name}");
        check(&source, &expected);
    }
}

#[test]
fn test_the_value_of_a_store_of_a_value_narrowed_from_any_val_is_that_value() {
    consumer_programs(true);
}

#[test]
fn test_the_value_of_a_store_of_a_typed_record_is_that_value() {
    consumer_programs(false);
}

#[test]
fn test_a_store_under_an_is_test_in_a_function_returning_null() {
    for ((row, expected), more) in [
        ("[null, null, null]", r#"[null, {"a": 8, "b": "d"}, null]"#),
        (r#"[{ "a": 1, "b": "z" }, { "x": 2, "y": 3 }]"#, r#"[{"a": 1, "b": "z"}, {"a": 8, "b": "d"}]"#),
    ]
    .into_iter()
    .flat_map(|case| ["", r#", "more": true"#].map(|more| (case, more)))
    {
        let source = format!(
            r#"{TYPES}val rows: (C|T|Null)[] = {row}
val seen = (row: (C|T|Null)[]): AnyVal => row
val dynamic = (row: (C|T|Null)[], v: AnyVal): Null =>
  if v is C then row[1] = v
val view = seen(rows)
dynamic(rows, {{ "a": 8, "b": "d"{more} }})
print(view)
"#
        );
        check(&source, &[expected.to_string()]);
    }
}

/// The same with a map or a record field as the destination, and with `push` and `set`.
#[test]
fn test_a_store_under_an_is_test_into_a_map_a_field_or_by_push() {
    let record = r#"{"a": 8, "b": "d"}"#;
    for (ty, init, store, expected) in [
        ("{ String: C|T }", "{}", r#"d["k"] = v"#, format!(r#"{{"k": {record}}}"#)),
        (r#"{ "f": C|T }"#, r#"{ "f": { "x": 1, "y": 2 } }"#, r#"d["f"] = v"#, format!(r#"{{"f": {record}}}"#)),
        ("(C|T)[]", "[]", "d.push(v)", format!("[{record}]")),
        ("(C|T)[]", r#"[{ "x": 1, "y": 2 }]"#, "d.set(0, v)", format!("[{record}]")),
    ] {
        let source = format!(
            r#"{TYPES}import {{ set }} from "std/array"
val go = (d: {ty}, v: AnyVal): Null =>
  if v is C then {store}
val dest: {ty} = {init}
go(dest, {{ "a": 8, "b": "d", "more": true }})
print(dest)
"#
        );
        check(&source, &[expected]);
    }
}

#[test]
fn test_a_write_through_the_value_of_a_store_writes_the_stored_record() {
    for (name, ty, init, place) in DESTINATIONS {
        let source = format!(
            r#"{TYPES}val go = (d: {ty}, w: C): Null =>
  val r = ({place} = w)
  r["a"] = 99
  print(w)
  print(d)
  return null
val v: C = {{ "a": 8, "b": "d" }}
go({init}, v)
"#
        );
        let stored = r#"{"a": 99, "b": "d"}"#;
        let dest = match name {
            "map" => format!(r#"{{"k": {stored}}}"#),
            "field" => format!(r#"{{"f": {stored}}}"#),
            "nested" => format!("[[{stored}]]"),
            _ => format!("[{stored}]"),
        };
        check(&source, &[stored.to_string(), dest]);
    }
}

#[test]
fn test_the_value_of_a_store_of_a_converted_value_is_the_value_as_written() {
    let source = format!(
        r#"{TYPES}type A = {{ "type": "a", "n": Int32 }}
type B = {{ "type": "b", "s": String }}
type S = A | B
val sum = (d: S[], w: A, go_on: Boolean): Null =>
  val r = if go_on then d[0] = w else null
  print(r)
  print(d)
  return null
val tuple = (d: Int32[][], w: [Int32, Int32], go_on: Boolean): Null =>
  val r = if go_on then d[0] = w else null
  print(r)
  print(d)
  return null
val scalars = (d: AnyVal[], go_on: Boolean): Null =>
  val r = if go_on then d[0] = [1, 2] else null
  print(r)
  print(d)
  return null
val literal = (d: (C|T)[], go_on: Boolean): Null =>
  val r = if go_on then d[0] = {{ "a": 8, "b": "d" }} else null
  print(r)
  print(d)
  return null
sum([{{ "type": "b", "s": "q" }}], {{ "type": "a", "n": 1 }}, true)
tuple([[0]], [1, 2], true)
scalars([0], true)
literal([{{ "x": 1, "y": 2 }}], true)
"#
    );
    let lines = [
        r#"{"type": "a", "n": 1}"#,
        r#"[{"type": "a", "n": 1}]"#,
        "[1, 2]",
        "[[1, 2]]",
        "[1, 2]",
        "[[1, 2]]",
        r#"{"a": 8, "b": "d"}"#,
        r#"[{"a": 8, "b": "d"}]"#,
    ];
    check(&source, &lines.map(str::to_string));
}

#[test]
fn test_the_value_of_a_store_made_in_another_module() {
    let lib = r#"type C = { "a": Int32, "b": String }
type T = { "x": Int32, "y": Int32 }
export val put = (d: (C|T)[], v: AnyVal): Null =>
  if v is C then d[0] = v
export val cell = (d: (C|T)[], w: C): C => d[0] = w
"#;
    let source = r#"import { print } from "std/io"
import { put, cell } from "./{LIB}"
val d: ({ "a": Int32, "b": String }|{ "x": Int32, "y": Int32 })[] = [{ "x": 1, "y": 2 }]
put(d, { "a": 8, "b": "d" })
print(d)
print(cell(d, { "a": 9, "b": "e" }))
"#;
    let expected = [r#"[{"a": 8, "b": "d"}]"#, r#"{"a": 9, "b": "e"}"#].map(str::to_string);
    for asan in [false, true] {
        if let Some(out) = run_asan_case_lib(source, Some(lib), asan, asan) {
            assert_eq!(out, expected);
        }
    }
}

/// A store into a sum node's field of a value that is already a node of that sum stores the node
/// itself, without a conversion.
#[test]
fn test_a_store_of_a_node_into_a_field_of_a_node() {
    let program = r#"
import { print } from "std/io"
type A = { "k": "add", "n": Int32, "l": E }
type E = { "k": "n", "v": Int32 } | A
val x: E = { "k": "add", "n": 1, "l": { "k": "n", "v": 5 } }
val y: E = { "k": "add", "n": 2, "l": x }
if y is A then y["l"] = x
if x is A then x["l"] = x
print("stored")
"#;
    check(program, &["stored"].map(String::from));
}

/// Every kind of value stored into every kind of slot, with the assignment's value not used, read, and
/// written through. A value read from somewhere is the assignment's value itself, so the write shows
/// in it.
fn store_matrix(node: bool, slot: &str, initial: &str, place: &str) {
    let (ty, wide, literal, field) = if node {
        ("A", "E", r#"{ "k": "add", "n": 1, "l": { "k": "n", "v": 5 } }"#, "n")
    } else {
        ("C", "C | T", r#"{ "a": 8, "b": "d" }"#, "a")
    };
    let shown = |n: &str| {
        if node {
            format!(r#"{{"k": "add", "n": {n}, "l": {{"k": "n", "v": 5}}}}"#)
        } else {
            format!(r#"{{"a": {n}, "b": "d"}}"#)
        }
    };
    let (first, written) = (if node { "1" } else { "8" }, "99");

    // (setup, narrowing test, stored expression, whether it is read from somewhere and can be written)
    let sources: [(String, Option<String>, &str, bool); 8] = [
        (format!("val s: {ty} = {literal}"), None, "s", true),
        (String::new(), None, "w", true),
        (String::new(), None, "mk()", true),
        (format!(r#"val h: {{ "g": {ty} }} = {{ "g": {literal} }}"#), None, r#"h["g"]"#, true),
        (format!("val xs: ({ty})[] = [{literal}]"), None, "xs[0]", true),
        (String::new(), None, literal, false),
        (format!("val u: {wide} = {literal}"), Some(format!("u is {ty}")), "u", !node),
        ("val an: AnyVal = w".to_string(), Some(format!("an is {ty}")), "an", !node),
    ];

    let mut program = format!(
        r#"
import {{ print }} from "std/io"
type C = {{ "a": Int32, "b": String }}
type T = {{ "x": Int32, "y": Int32 }}
type A = {{ "k": "add", "n": Int32, "l": E }}
type E = {{ "k": "n", "v": Int32 }} | A
val mk = (): {ty} => {literal}
"#
    );
    let mut expected: Vec<String> = Vec::new();
    for (i, (setup, narrowing, value, writable)) in sources.iter().enumerate() {
        for used in 0..3 {
            if used == 2 && !writable {
                continue;
            }
            let store = format!("{place} = {value}");
            let mut body = Vec::new();
            match used {
                0 => {
                    body.push(store);
                    body.push(r#"print("stored")"#.to_string());
                    expected.push("stored".to_string());
                }
                1 => {
                    body.push(format!("val r = ({store})"));
                    body.push("print(r)".to_string());
                    expected.push(shown(first));
                }
                _ => {
                    body.push(format!("val r = ({store})"));
                    body.push(format!(r#"r["{field}"] = {written}"#));
                    body.push(format!("print({})", if *value == "mk()" { "r" } else { value }));
                    expected.push(shown(written));
                }
            }
            program.push_str(&format!("val case_{i}_{used} = (d: {slot}, w: {ty}): Null =>\n"));
            if !setup.is_empty() {
                program.push_str(&format!("  {setup}\n"));
            }
            let indent = match narrowing {
                Some(test) => {
                    program.push_str(&format!("  if {test} then\n"));
                    "    "
                }
                None => "  ",
            };
            for line in body {
                program.push_str(&format!("{indent}{line}\n"));
            }
            program.push_str(&format!("  return null\ncase_{i}_{used}({initial}, {literal})\n"));
        }
    }
    check(&program, &expected);
}

#[test]
fn test_stores_of_records_from_every_source_into_every_slot() {
    let other = r#"{ "x": 1, "y": 2 }"#;
    store_matrix(false, r#"{ "f": C | T }"#, &format!(r#"{{ "f": {other} }}"#), r#"d["f"]"#);
    store_matrix(false, "(C | T)[]", &format!("[{other}]"), "d[0]");
    store_matrix(false, "{ String: C | T }", "{}", r#"d["k"]"#);
    store_matrix(false, "AnyVal[]", "[1]", "d[0]");
}

#[test]
fn test_stores_of_sum_variants_from_every_source_into_every_slot() {
    let leaf = r#"{ "k": "n", "v": 0 }"#;
    store_matrix(true, r#"{ "f": E }"#, &format!(r#"{{ "f": {leaf} }}"#), r#"d["f"]"#);
    store_matrix(true, "E[]", &format!("[{leaf}]"), "d[0]");
    store_matrix(true, "{ String: E }", "{}", r#"d["k"]"#);
    store_matrix(true, "AnyVal[]", "[1]", "d[0]");
    store_matrix(true, "A", &format!(r#"{{ "k": "add", "n": 0, "l": {leaf} }}"#), r#"d["l"]"#);
}

/// The value of a store into a sum's field is read as the sum it is, not by the field's alias (#1431).
#[test]
fn test_the_value_of_a_store_into_a_sum_field_of_a_sum_is_that_value() {
    for (ty, leaf, shown) in [
        ("E", r#"{ "k": "n", "v": 7 }"#, r#"{"k": "n", "v": 7}"#),
        ("E | Null", r#"{ "k": "n", "v": 7 }"#, r#"{"k": "n", "v": 7}"#),
        ("E | Null", "null", "null"),
    ] {
        let program = format!(
            r#"
import {{ print }} from "std/io"
type A = {{ "k": "add", "l": {ty} }}
type E = {{ "k": "n", "v": Int32 }} | A
val x: E = {{ "k": "add", "l": {{ "k": "n", "v": 5 }} }}
val y: {ty} = {leaf}
if x is A then
  print(x["l"] = y)
  val r = (x["l"] = y)
  print(r)
  if r is A then print("add") else print("not add")
  val below = (x["l"] = x)
  print("kept")
  if below is A then print("add")
"#
        );
        check(&program, &[shown, shown, "not add", "kept", "add"].map(String::from));
    }
}
