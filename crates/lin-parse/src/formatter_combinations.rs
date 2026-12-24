//! ADR-048: formatting never changes what a program means. Every type operator is nested inside
//! every other, and every lambda form put in every expression position; each program must format to
//! one with the same syntax tree, and formatting that again must change nothing.

use crate::{format_source, Module, Parser};

fn parse(source: &str) -> Option<Module> {
    let mut parser = Parser::new(lin_lex::Lexer::new(source, 0).tokenize()).with_source(source);
    let module = parser.parse_module();
    parser.diagnostics.is_empty().then_some(module)
}

/// The syntax tree without source positions.
fn shape(module: &Module) -> String {
    let debug = format!("{module:?}");
    let mut out = String::with_capacity(debug.len());
    let mut rest = debug.as_str();
    while let Some(start) = rest.find("Span {") {
        out.push_str(&rest[..start]);
        let end = rest[start..].find('}').expect("unterminated span");
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    out
}

fn check(source: &str, module: &Module, failures: &mut Vec<String>) {
    let formatted = match format_source(source) {
        Ok(f) => f,
        Err(d) => return failures.push(format!("{source:?}: does not format: {d:?}")),
    };
    match parse(&formatted) {
        None => failures.push(format!("{source:?}: formats to {formatted:?}, which does not parse")),
        Some(again) if shape(&again) != shape(module) => {
            failures.push(format!("{source:?}: formats to {formatted:?}, a different program"))
        }
        Some(_) => match format_source(&formatted) {
            Ok(twice) if twice == formatted => {}
            twice => failures.push(format!("{source:?}: formats to {formatted:?}, then {twice:?}")),
        },
    }
}

fn report(failures: Vec<String>) {
    let shown: Vec<&String> = failures.iter().take(25).collect();
    assert!(failures.is_empty(), "{} programs changed, first {}: {shown:#?}", failures.len(), shown.len());
}

/// Every type operator with `a` in one slot and a plain name in the others.
fn operators(a: &str) -> Vec<String> {
    let a = format!("({a})");
    vec![
        format!("() => {a}"),
        format!("({a}) => B"),
        format!("(B) => {a}"),
        format!("({a}, B) => B"),
        format!("(B, {a}) => B"),
        format!("{a} | B"),
        format!("B | {a}"),
        format!("B | {a} | C"),
        format!("{a} & B"),
        format!("B & {a}"),
        format!("{a}[]"),
        format!("[{a}, B]"),
        format!("[B, {a}]"),
        format!("{{ String: {a} }}"),
        format!("{{ \"f\": {a} }}"),
        format!("{{ \"f\": {a}, \"g\": B }}"),
        format!("G<{a}>"),
        format!("G<B, {a}>"),
        format!("keyof {a}"),
        format!("{a}[\"k\"]"),
        format!("B[{a}]"),
    ]
}

/// Every place a type is written.
fn type_positions(t: &str) -> Vec<String> {
    vec![
        format!("type X = {t}\n"),
        format!("val v: {t} = z\n"),
        format!("val f = (p: {t}) => p\n"),
        format!("val f = (p): {t} => p\n"),
        format!("val f = (p): ({t}) => p\n"),
        format!("type X = {{ \"f\": {t}, \"g\": B }}\n"),
    ]
}

#[test]
fn types_nested_in_types_keep_their_meaning() {
    let leaves = ["A", "Null", "\"s\\\"q\"", "-1", "A[]"];
    let mut types: Vec<String> = leaves.iter().map(|l| l.to_string()).collect();
    for leaf in leaves {
        for inner in operators(leaf) {
            if leaf == "A" {
                types.extend(operators(&inner));
            }
            types.push(inner);
        }
    }
    let mut failures = Vec::new();
    let mut checked = 0usize;
    for t in &types {
        for source in type_positions(t) {
            // A few spellings have no meaning in return position.
            let Some(module) = parse(&source) else { continue };
            checked += 1;
            check(&source, &module, &mut failures);
        }
    }
    assert!(checked > types.len() * 4, "only {checked} of the programs parse");
    report(failures);
}

const LAMBDAS: &[&str] = &[
    "(x) => x",
    "(_) => 1",
    "(x: Int32) => x",
    "(x): Int32 => x",
    "(x = 1) => x",
    "(x, y) => x",
    "() => 1",
    "([a, b]) => a",
    "({ \"k\": k }) => k",
    "<T>(x: T) => x",
    "(x) => (y) => y",
    "(x) => g((y) => y)",
    "(x) => [(y) => y]",
];

const BARE_LAMBDAS: &[&str] = &["x => x", "_ => 1", "[a, b] => a", "{ k } => k"];

/// Every place an expression is written. `{}` is where the lambda goes.
const POSITIONS: &[&str] = &[
    "val v = {}\n",
    "var v = {}\n",
    "v = {}\n",
    "v[0] = {}\n",
    "v[{}] = 0\n",
    "val v = { \"f\": {} }\n",
    "val v = { \"f\": {}, \"g\": 1 }\n",
    "val v = { ...{} }\n",
    "val v = [{}]\n",
    "val v = [{}, 1]\n",
    "val v = [...{}]\n",
    "val v = { \"f\": [{ \"g\": {} }] }\n",
    "f({})\n",
    "f(1, {})\n",
    "f({}, 1)\n",
    "f({},)\n",
    "a.m({})\n",
    "a.m(1, {}).n({})\n",
    "f(g({}))\n",
    "f({ \"f\": {} })\n",
    "f([{}])\n",
    "a.m({ \"f\": {} })\n",
    "a.m([{}])\n",
    "f(1 + ({}))\n",
    "f(({}) ?? 1)\n",
    "f(!({}))\n",
    "f(({})(1))\n",
    "f(({}).m())\n",
    "f(({})[0])\n",
    "f(v[{}])\n",
    "f(if c then ({}) else ({}))\n",
    "f(if ({}) then 1 else 2)\n",
    "f(v = {})\n",
    "f((p = {}) => p)\n",
    "f((p) => { \"f\": {} })\n",
    "val v = ({})(1)\n",
    "val v = ({}).m()\n",
    "val v = ({}) ?? 1\n",
    "val v = 1 ?? ({})\n",
    "val v = ({}) + 1\n",
    "val v = 1 == ({})\n",
    "val v = -({})\n",
    "val v = ({}) is Function\n",
    "val v = if c then ({}) else ({})\n",
    "val v = \"a${f({})}b\"\n",
    "val v = \"a${[{}]}b\"\n",
    "val f = (p = {}) => p\n",
    "val f = () => {}\n",
    "val f = () =>\n  val a = {}\n  return {}\n",
    "val f = () =>\n  return { \"f\": {} }\n",
    "val v = match ({})\n  is Function => {}\n  else => {}\n",
    "val v = match c\n  is Function when g({}) => [{}]\n  else => { \"f\": {} }\n",
    "val averylongbindingnameone = { \"averylongfieldnameoneeeee\": {}, \"averylongfieldnametwo\": {} }\n",
    "val v = if c then\n  ({})\nelse\n  ({})\n",
    "val v = if averylongconditionnameoneeeeeeeeeeeeee then ({}) else (averylongelsenameeeeeee)\n",
    "val v = (if c then ({}) else 2) ?? 1\n",
    "val v = a ?? (match c\n  is Function => {}\n  else => {}\n)\n",
    "averylongfunctionnameoneeeeeeeeee(averylongargumentnameoneeeeeeee, { \"averylongfieldname\": {} })\n",
    "val v = averylongreceivernameeeeeeeeeeeee.averylongmethodnameeeeee({}).anotherlongmethodname([{}])\n",
];

#[test]
fn lambdas_in_every_position_keep_their_meaning() {
    let mut failures = Vec::new();
    for position in POSITIONS {
        for lambda in LAMBDAS {
            let source = position.replace("{}", lambda);
            let Some(module) = parse(&source) else {
                failures.push(format!("{source:?}: the test's own program does not parse"));
                continue;
            };
            check(&source, &module, &mut failures);
        }
        // Bare lambdas parse as arguments only.
        for lambda in BARE_LAMBDAS {
            let source = position.replace("{}", lambda);
            if let Some(module) = parse(&source) {
                check(&source, &module, &mut failures);
            }
        }
    }
    report(failures);
}

#[test]
fn type_tests_keep_their_meaning() {
    let mut failures = Vec::new();
    for t in ["A[]", "A[][]", "{ String: A }", "{ String: (A) => B }", "{ String: A | B }", "A"] {
        for source in [
            format!("val v = a is {t}\n"),
            format!("val v = match a\n  is {t} => 1\n  else => 2\n"),
            format!("val v = match a\n  is {{ \"k\": {t} }} => 1\n  else => 2\n"),
        ] {
            if let Some(module) = parse(&source) {
                check(&source, &module, &mut failures);
            }
        }
    }
    report(failures);
}

/// Every operator and block-like form with `a` in one slot.
fn forms(a: &str) -> Vec<String> {
    let a = format!("({a})");
    vec![
        format!("{a} + b"),
        format!("b - {a}"),
        format!("{a} * b"),
        format!("{a} == b"),
        format!("b && {a}"),
        format!("{a} || b"),
        format!("{a} ?? b"),
        format!("b ?? {a}"),
        format!("!{a}"),
        format!("-{a}"),
        format!("{a} is Int32"),
        format!("{a} has {{ k }}"),
        format!("{a}.m()"),
        format!("{a}.k"),
        format!("{a}[0]"),
        format!("b[{a}]"),
        format!("{a}(b)"),
        format!("f({a})"),
        format!("if {a} then b else c"),
        format!("if c then {a} else b"),
        format!("if c then b else {a}"),
        format!("(x) => {a}"),
        format!("[{a}]"),
        format!("{{ \"k\": {a} }}"),
    ]
}

#[test]
fn expressions_nested_in_expressions_keep_their_meaning() {
    let mut failures = Vec::new();
    for inner in forms("a") {
        for outer in forms(&inner) {
            let source = format!("val v = {outer}\n");
            if let Some(module) = parse(&source) {
                check(&source, &module, &mut failures);
            }
        }
    }
    report(failures);
}
