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

/// A generic function named where the context fixes the function type (an annotated array literal, the
/// branches of an annotated `if`, an annotated `val`, a call argument that is an array of them) is
/// instantiated at that type.
#[test]
fn test_generic_function_value_is_instantiated_at_the_annotated_context() {
    let out = run(r##"import { print } from "std/io"
import { toString } from "std/string"
import { filter } from "std/iter"
import { length } from "std/array"
val isE = <T>(x: T): Boolean =>
  match x
    is Error => true
    else => false
val isBig = <T>(x: T): Boolean => true
val q: ((Int32) => Boolean)[] = [isE, isBig]
print(toString(q[0](1)))
print(toString(q[1](1)))
val c = true
val p: (Int32) => Boolean = if c then isBig else isE
print(toString(p(2)))
val r: (String) => Boolean = isBig
print(toString(r("a")))
val callAll = (fs: ((Int32) => Boolean)[], n: Int32): Int32 => fs.filter(f => f(n)).length()
print(toString(callAll([isE, isBig, isBig], 3)))
"##);
    assert_eq!(out, vec!["false", "true", "true", "true", "2"]);
}

#[test]
fn test_generic_function_value_without_a_fixed_type_is_a_check_error() {
    let prelude = r#"val isE = <T>(x: T): Boolean =>
  match x
    is Error => true
    else => false
"#;
    for body in ["val q = [isE]\n", "val p = if true then isE else isE\n"] {
        let err = run_expect_err(&format!("{prelude}{body}"));
        assert!(err.contains("where its type parameters are not determined"), "{body}: got: {err}");
        assert!(err.contains("annotate the target"), "{body}: got: {err}");
    }
}

/// A generic function named where the context fixes its type: a function's declared return type (an array of
/// function types, a function type given to branches), an assignment to an annotated `var`, a nullable function
/// type (a binding, a parameter).
#[test]
fn test_generic_function_value_is_instantiated_in_return_assignment_and_nullable_positions() {
    let out = run(r##"import { print } from "std/io"
import { toString } from "std/string"
val isBig = <T>(x: T): Boolean => true
val mk = (): ((Int32) => Boolean)[] => [isBig]
print(toString(mk()[0](1)))
var f: (Int32) => Boolean = isBig
val c = true
f = if c then isBig else isBig
print(toString(f(2)))
val nf: ((Int32) => Boolean) | Null = isBig
val takes = (g: ((Int32) => Boolean) | Null): Boolean => g != null
print(toString(takes(isBig)))
val pick = (b: Boolean): (Int32) => Boolean => if b then isBig else isBig
print(toString(pick(true)(3)))
"##);
    assert_eq!(out, vec!["true", "true", "true", "true"]);
}

/// A generic result whose type parameter is fixed only by a later use, by the enclosing return type, or not
/// needed at all builds and runs (so `check` must not reject it).
#[test]
fn test_generic_call_result_fixed_by_context_is_not_rejected() {
    let out = run(r##"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
val alloc = <T>(n: Int32): T[] => []
val g = (): Int32[] =>
  val a = alloc(3)
  a
val h = (): Int32 =>
  val a = alloc(3)
  length(a)
val b: Int32[] = alloc(2)
val outer = <U>(n: Int32): U[] =>
  val a = alloc(n)
  a
val o: Int32[] = outer(2)
print(toString(g()))
print(toString(h()))
print(toString(b))
print(toString(o))
"##);
    assert_eq!(out, vec!["[]", "0", "[]", "[]"]);
}
