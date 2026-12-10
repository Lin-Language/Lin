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
