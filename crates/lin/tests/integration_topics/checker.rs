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
