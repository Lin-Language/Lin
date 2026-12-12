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

// #552: a function value is not converted at a call boundary, so an `AnyVal` crossing its signature is rejected.
#[test]
fn test_function_value_with_anyval_signature_is_not_assignable_to_a_concrete_one() {
    let ret = run_expect_err(r#"import { print } from "std/io"
val g = (x: Int32): AnyVal => "notint"
val apply = (h: (Int32) => Int32): Int32 => h(1)
print(apply(g) * 2)
"#);
    assert!(ret.contains("Argument 1 has type (Int32) => AnyVal, expected (Int32) => Int32"), "{ret}");
    let param = run_expect_err(r#"import { print } from "std/io"
val f = (x: Int32): Int32 => x + 1
val apply = (h: (AnyVal) => Int32): Int32 => h("s")
print(apply(f))
"#);
    assert!(param.contains("expected (AnyVal) => Int32"), "{param}");
    let ok = run(r#"import { print } from "std/io"
val f = (x: Int32): Int32 => x + 1
val apply = (h: (Int32) => Int32): Int32 => h(1)
val dyn = (x: AnyVal): AnyVal => x
val applyDyn = (h: (AnyVal) => AnyVal): AnyVal => h(7)
print(apply(f))
print(applyDyn(dyn))
"#);
    assert_eq!(ok, vec!["2", "7"]);
}
