//! Generic functions across modules: re-homing, specialisation and boxed originals.

#[allow(unused_imports)]
use super::*;

#[test]
fn test_imported_generic_calls_generic_sibling_with_scalar_literal_args() {
    let proj = TempProject::new("generic_literal_sibling", &[(
        "lib.lin",
        "val ident = <T>(x: T): T => x\n\
         export val twice = <T>(x: T): Int32 => ident(5) + ident(7)\n\
         export val label = <T>(xs: T[]): String => ident(\"n\")\n\
         export val unused = <T>(xs: T[]): Float64 => ident(1.5)\n",
    )]);
    let main = format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ twice, label }} from "{}"
print(toString(twice("a")))
print(label([1, 2]))
"#,
        proj.path("lib")
    );
    assert_eq!(run(&main), vec!["12", "n"]);
}

#[test]
fn test_imported_generic_template_leaves_calls_depending_on_type_params_alone() {
    let proj = TempProject::new("generic_template_dependent_calls", &[(
        "lib.lin",
        "import { length } from \"std/array\"\n\
         val ident = <T>(x: T): T => x\n\
         val count = <T>(xs: T[]): Int32 => xs.length\n\
         val apply = <R>(f: () => R): R => f()\n\
         export val nested = <T>(xs: T[]): Int32 => ident(count(xs))\n\
         export val viaLambda = <T>(xs: T[]): Int32 => apply(() => count(xs))\n",
    )]);
    let main = format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ nested, viaLambda }} from "{}"
print(toString(nested(["a", "b", "c"])))
print(toString(viaLambda([1, 2])))
"#,
        proj.path("lib")
    );
    assert_eq!(run(&main), vec!["3", "2"]);
}

#[test]
fn test_main_module_boxed_original_specialises_calls_to_generic_siblings() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
val ident = <T>(x: T): T => x
val twice = <T>(xs: T[]): Int32 => ident(5) + ident(7)
val label = <T>(xs: T[]): String => ident("n")
print(toString(twice([1])))
print(toString(twice(["a"])))
print(toString(twice([1.5])))
print(label([1]))
print(label(["a"]))
print(label([true]))
"#;
    let (_, out) = run_with_spec_budget(src, "1");
    assert_eq!(out, vec!["12", "12", "12", "n", "n", "n"]);
}

#[test]
fn test_kept_generic_original_specialisations_ignore_the_exhausted_budget() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
val ident = <T>(x: T): T => x
print(ident("s"))
val f = <T>(xs: T[]): Int32 => ident(5)
print(toString(f([1])))
print(toString(f(["a"])))
"#;
    let (_, out) = run_with_spec_budget(src, "1");
    assert_eq!(out, vec!["s", "5", "5"]);
}

#[test]
fn test_boxed_generic_original_with_concrete_fused_chain_builds_and_runs() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, reduce, range } from "std/iter"
import { length } from "std/array"
val f = <T>(xs: T[]): Int32 => range(0, 4).map(i => i * 2).reduce(0, (a, b) => a + b)
val g = <T>(xs: T[]): Int32 => range(0, 4).map(i => i * 2).reduce(0, (a, b) => a + b) + xs.map(x => 1).length()
print(toString(f([1])))
print(toString(f(["a", "b"])))
print(toString(g([1])))
print(toString(g(["a", "b"])))
print(toString(g([1.5])))
"#;
    let (_, out) = run_with_spec_budget(src, "1");
    assert_eq!(out, vec!["12", "12", "13", "14", "13"]);
}

#[test]
fn test_boxed_original_calls_depending_on_type_params_and_boxed_fallback_children() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
import { length } from "std/array"
val ident = <T>(x: T): T => x
val dep = <T>(xs: T[]): Int32 => ident(xs.map(x => 1).length())
val inner = <T>(xs: T[]): Int32 => ident(ident(5)) + ident(ident(7))
print(toString(dep([1])))
print(toString(dep(["a", "b"])))
print(toString(inner([1])))
print(toString(inner(["a"])))
print(toString(inner([true])))
"#;
    let (_, out) = run_with_spec_budget(src, "1");
    assert_eq!(out, vec!["1", "2", "12", "12", "12"]);
}
