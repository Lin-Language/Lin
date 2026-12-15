//! Type-checker diagnostics and inference.

#[allow(unused_imports)]
use super::*;

#[test]
fn test_generic_body_overloaded_call_with_type_param_arg_binds_generic_member() {
    for (first, second) in [
        ("val ident = <T>(x: T): T => x", "val ident = (x: String): String => \"${x}!\""),
        ("val ident = (x: String): String => \"${x}!\"", "val ident = <T>(x: T): T => x"),
    ] {
        let src = format!(
            "import {{ print }} from \"std/io\"\n{first}\n{second}\n\
             val viaIdent = <T>(xs: T[], v: T): T => ident(v)\n\
             print(viaIdent([1, 2], 41))\n\
             print(viaIdent([\"a\"], \"s\"))\n\
             print(ident(\"direct\"))\n"
        );
        assert_eq!(run(&src), vec!["41", "s", "direct!"]);
    }
}

#[test]
fn test_generic_body_overloaded_call_with_arg_containing_type_param_binds_generic_member() {
    let cases = [
        (
            "val cnt = <T>(xs: T[]): Int64 => 1\nval cnt = (xs: String[]): Int64 => 99\n\
             val via = <T>(xs: T[]): Int64 => cnt(xs)\n",
            "via([\"a\"])",
            "cnt([\"a\"])",
        ),
        (
            "val cnt = <T>(v: T | Null): Int64 => 1\nval cnt = (v: String | Null): Int64 => 99\n\
             val via = <T>(v: T | Null): Int64 => cnt(v)\n",
            "via(\"a\")",
            "cnt(\"a\")",
        ),
        (
            "val cnt = <T>(r: { \"a\": T }): Int64 => 1\nval cnt = (r: { \"a\": String }): Int64 => 99\n\
             val via = <T>(r: { \"a\": T }): Int64 => cnt(r)\n",
            "via({ \"a\": \"s\" })",
            "cnt({ \"a\": \"s\" })",
        ),
    ];
    for (defs, generic_call, direct_call) in cases {
        let src = format!(
            "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\n{defs}\
             print(toString({generic_call}))\nprint(toString({direct_call}))\n"
        );
        assert_eq!(run(&src), vec!["1", "99"], "{defs}");
    }
}

#[test]
fn test_async_thunk_cannot_reach_a_module_var_through_a_nested_lambda() {
    let prelude = "import { async, await } from \"std/async\"\nimport { range, for, map } from \"std/iter\"\nimport { print } from \"std/io\"\nvar items = [\"a\", \"b\", \"c\"]\n";
    for (tag, thunk) in [
        ("read in a for callback", "async(() =>\n  range(0, 3).for(j =>\n    val keep = [items, items]\n    null\n  )\n  1\n)"),
        ("read in a map callback", "async(() => range(0, 3).map(j => items))"),
        ("assigned in a nested lambda", "async(() =>\n  range(0, 3).for(j =>\n    items = [\"x\"]\n    null\n  )\n  1\n)"),
    ] {
        let err = run_expect_err(&format!("{prelude}val p = {thunk}\nprint(await(p))\n"));
        assert!(
            err.contains("async thunk captures mutable variable 'items'"),
            "{tag}: expected the thunk to be rejected, got: {err}"
        );
    }
}

#[test]
fn test_async_thunk_may_use_its_own_var_inside_a_nested_lambda() {
    let out = run(r#"import { async, await } from "std/async"
import { range, for } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"
val p = async(() =>
  var n = 0
  range(0, 5).for(j => n = n + j)
  n
)
print(toString(await(p)))
"#);
    assert_eq!(out, vec!["10"]);
}

#[test]
fn test_logical_operators_reject_non_boolean_operands() {
    for operand in ["s", "n", "xs"] {
        for op in ["&&", "||"] {
            let err = run_expect_err(&format!(
                "import {{ print }} from \"std/io\"\nval f = (s: String, n: Int32, xs: Int32[]): Int32 => if {operand} {op} true then 1 else 0\nprint(f(\"x\", 1, [1]))\n"
            ));
            assert!(err.contains(&format!("`{op}` needs a `Boolean`")), "{operand} {op}: {err}");
        }
    }
}

#[test]
fn test_logical_operators_accept_boolean_and_nullable_boolean_operands() {
    let src = r#"import { print } from "std/io"
val flag = (cfg: { "verbose": Boolean | Null }): Int32 => if cfg["verbose"] && true then 1 else 0
val either = (a: Boolean, b: Boolean | Null): Int32 => if a || b then 1 else 0
print(flag({ "verbose": true }))
print(flag({ "verbose": null }))
print(either(false, true))
"#;
    assert_eq!(run(src), vec!["1", "0", "1"]);
}

#[test]
fn test_logical_operators_accept_anyval_operands() {
    let src = r#"import { print } from "std/io"
val on = (v: AnyVal): Int32 => if v && true then 1 else 0
val off = (v: AnyVal): Int32 => if v || false then 1 else 0
print(on(true))
print(on(false))
print(off(true))
print(off(false))
"#;
    assert_eq!(run(src), vec!["1", "0", "1", "0"]);
}

// #540 (spec §28.10): `<`, `<=`, `>`, `>=` order only numbers and strings.
#[test]
fn test_ordering_comparisons_reject_non_ordered_types() {
    for (expr, ty) in [
        ("true < false", "Boolean"),
        ("[1] < [2]", "Int32[]"),
        (r#"{ "a": 1 } >= { "a": 2 }"#, r#"{ "a": Int32 }"#),
    ] {
        let err = run_expect_err(&format!("import {{ print }} from \"std/io\"\nprint({expr})\n"));
        assert!(err.contains("only numbers and strings are ordered (spec §28.10)") && err.contains(ty), "{expr}: {err}");
    }
    let mixed = run_expect_err("import { print } from \"std/io\"\nprint(1 < \"a\")\n");
    assert!(mixed.contains("two numbers or two strings (spec §28.10)"), "{mixed}");
    let ok = run(r#"import { print } from "std/io"
val m: { String: Int32 } = { "a": 5 }
val u: Int32 | Null = m["a"]
print("a" < "b")
print(1 < 2.5)
print(3 > m["a"])
print(u >= 2)
"#);
    assert_eq!(ok, vec!["true", "true", "false", "true"]);
}

#[test]
fn test_frozen_rejects_iterator_and_stream_handles() {
    for (ty_src, ty) in [("range(0, 3)", "Iterator"), ("[range(0, 3)]", "Iterator")] {
        let src = format!(
            "import {{ range }} from \"std/iter\"\nimport {{ frozen }} from \"std/async\"\nval f = frozen({ty_src})\n"
        );
        let (ok, out) = check_source(&src);
        assert!(!ok, "frozen of {ty_src} must be rejected");
        assert!(out.contains("cannot freeze") && out.contains(ty), "got: {out}");
    }
}

#[test]
fn test_frozen_of_collected_iterator_is_rc_exact() {
    let src = r#"import { print } from "std/io"
import { range, map } from "std/iter"
import { frozen } from "std/async"
import { toString } from "std/string"
import { length } from "std/array"
val xs = frozen(range(0, 5).map(i => i * 2))
print(toString(xs.length()))
"#;
    let expected = vec!["5"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}
