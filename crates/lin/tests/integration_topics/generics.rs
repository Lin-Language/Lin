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

#[test]
fn test_later_literal_argument_adopts_the_type_an_earlier_argument_bound() {
    // `<T>(a: T, b: T)`: a fresh literal after `a` is checked against the `T` that `a` fixed, so it adopts that
    // type instead of rebinding `T` to its own default (`String`, `Float64`, `Int32[]`).
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

val pick = <T>(a: T, b: T): T => b
val wrapped = <T>(a: { "v": T }, b: T): T => b

val bytes: UInt8[] = [1, 2]
val tag: "error" | Null = null
val half: Float32 = 0.5

print(toString(length(pick(bytes, [7, 8, 9]))))
print(toString(pick(tag, "error")))
print(toString(wrapped({ "v": tag }, "error")))
print(toString(wrapped({ "v": half }, 0.25)))
print(toString(pick(bytes, [250, 251])[1]))
"#);
    assert_eq!(out, vec!["3", "error", "error", "0.25", "251"]);
}

#[test]
fn test_incompatible_later_argument_is_still_an_error() {
    let err = run_expect_err(r#"val pick = <T>(a: T, b: T): T => b
val xs: String[] = ["x"]
val bad = pick(xs, [1, 2])
"#);
    assert!(err.contains("Argument 1 has type"), "unexpected error: {err}");
    let err = run_expect_err(r#"val pick = <T>(a: T, b: T): T => b
val bad = pick(1, "a")
"#);
    assert!(err.contains("has type"), "unexpected error: {err}");
}

#[test]
fn test_generic_union_param_binds_each_variant_from_a_tagged_union_argument() {
    // `Result<T, E>` is a union of two records: `E` binds from the failure arm of the argument, so the call result
    // is fully typed (`E` is `String`, not a free type variable).
    let out = run(r#"import { print } from "std/io"

type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }

val mapOk = <T, U, E>(r: Result<T, E>, f: (T) => U): Result<U, E> =>
  match r
    has { "type": "success", value } => { "type": "success", "value": f(value) }
    has { "type": "failure", error } => { "type": "failure", "error": error }

val id = <T>(x: T): T => x
val dbl = (n: Int32): Int32 => n * 2
val r: Result<Int32, String> = { "type": "failure", "error": "boom" }
val e: String | Null = id(mapOk(r, dbl)["error"])
print("${e}")
"#);
    assert_eq!(out, vec!["boom"]);
}

// #840: `if n > 0 then n else 300` over a `Number` joined to the literal's Int32, truncating every wider
// instantiation.
#[test]
fn test_number_branch_join_with_a_literal_keeps_the_instantiated_family() {
    let dir = std::env::temp_dir().join(format!("lin_numjoin_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(
        dir.join("lib.lin"),
        "export val h = (n: Number) => if n > 0 then n else 300\n\
         export val g = (n: Number) => if n > 0 then 300 else n\n",
    )
    .unwrap();
    let main = format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ h, g }} from "{}/lib"
val hl = (n: Number) => if n > 0 then n else 300
val gl = (n: Number) => if n > 0 then 300 else n
val f32: Float32 = 2.5
val u64: UInt64 = 7
val i8: Int8 = 5
print(toString(hl(2.5)))
print(toString(hl(-1.5)))
print(toString(hl(5000000000i64)))
print(toString(hl(f32)))
print(toString(hl(u64)))
print(toString(hl(i8)))
print(toString(hl(-3)))
print(toString(gl(2.5)))
print(toString(gl(-2.5)))
print(toString(gl(-5000000000i64)))
print(toString(h(2.5)))
print(toString(h(5000000000i64)))
print(toString(h(f32)))
print(toString(h(u64)))
print(toString(g(-2.5)))
print(toString(g(-5000000000i64)))
print(toString(g(1)))
print(toString(hl(2.5) + 0.25))
"#,
        dir.to_str().unwrap()
    );
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        output,
        vec![
            "2.5", "300.0", "5000000000", "2.5", "7", "5", "300", "300.0", "-2.5", "-5000000000", "2.5", "5000000000",
            "2.5", "7", "-2.5", "-5000000000", "300", "2.75"
        ]
    );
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

// A `Number` function whose branches join the parameter with a literal behaves, at each instantiation, exactly
// like the concrete function at that type (#840, and the narrow-integer regression of #857).
#[test]
fn test_number_branch_join_matches_the_concrete_program_at_every_numeric_type() {
    let types = ["Int8", "UInt8", "Int16", "UInt16", "Int32", "Int64", "UInt64", "Float32", "Float64"];
    let mut src = String::from("import { print } from \"std/io\"\nimport { toString } from \"std/string\"\n");
    src.push_str("val g1 = (n: Number) => if n > 0 then n else 300\nval g2 = (n: Number) => if n > 0 then 300 else n\n");
    src.push_str("val g3 = (n: Number) => if n > 0 then n else 70000\nval g4 = (n: Number) => if n > 0 then n else -1\n");
    let mut expected = Vec::new();
    for t in types {
        src.push_str(&format!("val c1_{t} = (n: {t}) => if n > 0 then n else 300\n"));
        src.push_str(&format!("val c2_{t} = (n: {t}) => if n > 0 then 300 else n\n"));
        src.push_str(&format!("val c3_{t} = (n: {t}) => if n > 0 then n else 70000\n"));
        src.push_str(&format!("val c4_{t} = (n: {t}) => if n > 0 then n else -1\n"));
        let signed = !t.starts_with('U');
        let mut vals = vec!["5", "0"];
        if signed {
            vals.push("-3");
        }
        for (i, v) in vals.iter().enumerate() {
            src.push_str(&format!("val x{i}_{t}: {t} = {v}\n"));
            for k in 1..=4 {
                src.push_str(&format!("print(\"{t} {v} g{k} ${{toString(g{k}(x{i}_{t}))}} ${{toString(c{k}_{t}(x{i}_{t}))}}\")\n"));
                expected.push((t, *v, k));
            }
        }
    }
    let out = run(&src);
    assert_eq!(out.len(), expected.len());
    for line in &out {
        let parts: Vec<&str> = line.split(' ').collect();
        assert_eq!(parts[3], parts[4], "generic differs from concrete: {line}");
    }
}

// #861: a recursive call's result is left open by the concrete checker, so a `Number` function that returns a literal
// in one arm and adds its own recursive result in another is accepted at every numeric type; a returned array whose
// elements the body widens (`Float32` + literal) is accepted; a declared `Int32` return over an `Int64` instantiation
// is a diagnostic, not a codegen failure.
#[test]
fn test_generic_number_recursion_widened_array_and_declared_return_shapes() {
    let ok = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val rec = (n: Number): Number => if n <= 0 then 0 else if n > 10 then n else n + rec(n - 1)
val h = (n: Number) => if n > 0 then n else 300
val arr = (n: Number) => [h(n) + 1, h(n)]
val u64: UInt64 = 3
val u32: UInt32 = 12
val f32: Float32 = 2.5
print(toString(rec(u64)))
print(toString(rec(u32)))
print(toString(arr(f32)))
"#);
    assert_eq!(ok, vec!["6", "12", "[3.5, 2.5]"]);
    let err = run_expect_err(r#"import { print } from "std/io"
val f = (n: Number): Int32 => if n > 0 then n else 300
val x: Int64 = 9000000000
print(f(x))
"#);
    assert!(err.contains("implicit narrowing"), "{err}");
}

// #541: a lambda that returns the enclosing generic's own type parameter binds the combinator's result variable to it,
// so the escape into a concrete return type is a type error (it used to type-check and segfault).
#[test]
fn test_rigid_type_param_returned_by_a_lambda_does_not_escape_into_a_concrete_type() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { map } from "std/iter"
val g = <T>(xs: T[]): String[] => xs.map(x => x)
val s: String[] = g([1, 2])
print("${s[0]}!")
"#);
    assert!(err.contains("declared return type is String[]"), "{err}");
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
val id = <T>(x: T): T => x
val same = <T>(xs: T[]): T[] => xs.map(x => id(x))
val shown = <T>(xs: T[]): String[] => xs.map(x => toString(x))
print(toString(same([1, 2])))
print(toString(shown([3, 4])))
"#);
    assert_eq!(out, vec!["[1, 2]", "[\"3\", \"4\"]"]);
}

// #542: an `is Int32` arm is dead in the Float64 / Int64 / UInt8 instantiations of a generic; pruning compared only the
// coarse numeric kind, so the arm survived and codegen failed with a PHI type error.
#[test]
fn test_is_numeric_arm_is_pruned_for_other_numeric_instantiations() {
    let src = r##"import { print } from "std/io"
val g = <T>(x: T): Int32 =>
  match x
    is Int32 => x + 1
    else => 0
val a: Int64 = 3
val b: UInt8 = 4
print(g(2.5))
print(g(2))
print(g(a))
print(g(b))
"##;
    assert_eq!(run(src), vec!["0", "3", "0", "0"]);
}

// #574: `~x` in a generic `Number` body is typed as the operand, so a specialisation at Int64 / UInt8 computes (and boxes)
// in that width instead of as Int32 (LLVM verifier failure on `lin_box_int32(i64)`).
#[test]
fn test_bitwise_not_in_a_number_body_follows_the_instantiated_width() {
    let src = r##"import { print } from "std/io"
val inv = (n: Number) => ~n
val a: Int64 = 5
val b: UInt8 = 3
val c: Int32 = 7
print(inv(a))
print(inv(b))
print(inv(c))
"##;
    assert_eq!(run(src), vec!["-6", "252", "-8"]);
}

// #711: a self-call that changes `T` (`t([x], n - 1)` inside `<T>(x: T, ...): T`) is checked against the declared return,
// like a call from outside the function; it used to be accepted and then crashed or printed garbage.
#[test]
fn test_t_changing_self_call_is_checked_against_the_declared_return() {
    let err = run_expect_err(r#"import { print } from "std/io"
val t = <T>(x: T, n: Int32): T => if n == 0 then x else t([x], n - 1)
print(t("s", 1))
"#);
    assert!(err.contains("Function body has type T | T[], declared return type is T"), "{err}");
    let ok = run(r#"import { print } from "std/io"
val depth = <T>(x: T, n: Int32): Int32 => if n == 0 then 0 else 1 + depth([x], n - 1)
print(depth("s", 3))
"#);
    assert_eq!(ok, vec!["3"]);
}

#[test]
fn test_number_arithmetic_literal_adopts_the_instantiated_width() {
    let src = r#"import { print } from "std/io"
val inc = (n: Number) => n + 1
val rsub = (n: Number) => 1 - n
val u8: UInt8 = 255
val i8: Int8 = 127
val u4: UInt8 = 4
val i32v: Int32 = 5
val f64: Float64 = 2.5
print(inc(u8))
print(inc(i8))
print(rsub(u4))
print(inc(i32v))
print(inc(f64))
print(rsub(f64))
"#;
    assert_eq!(run(src), vec!["0", "-128", "253", "6", "3.5", "-1.5"]);
}

#[test]
fn test_number_array_literal_integer_element_takes_the_instantiated_float_type() {
    let src = r#"import { print } from "std/io"
val pair = (x: Number) => [x, 0]
val a: Float64 = 2.5
val b: Int64 = 9000000000
print(pair(a))
print(pair(b))
"#;
    assert_eq!(run(src), vec!["[2.5, 0.0]", "[9000000000, 0]"]);
}

const MUTUAL_POLYMORPHIC_RECURSION: &str = r#"import { print } from "std/io"
val ping = <T>(x: T, n: Int32): Int32 => if n == 0 then 0 else 1 + pong([x], n - 1)
val pong = <U>(y: U, n: Int32): Int32 => if n == 0 then 0 else 1 + ping({ "v": y }, n - 1)
print(ping(1, 4))
print(ping("s", 3))
"#;

#[test]
fn test_mutual_polymorphic_recursion_keeps_the_boxed_originals() {
    assert_eq!(run(MUTUAL_POLYMORPHIC_RECURSION), vec!["4", "3"]);
}

#[test]
fn test_mutual_polymorphic_recursion_exact_rc() {
    assert_eq!(run_rc_exact(MUTUAL_POLYMORPHIC_RECURSION), vec!["4", "3"]);
}

#[test]
fn test_mutual_polymorphic_recursion_asan() {
    if let Some(out) = run_asan_case_full(MUTUAL_POLYMORPHIC_RECURSION, None, true, true, true) {
        assert_eq!(out, vec!["4", "3"]);
    }
}

#[test]
fn test_kept_generic_original_keeps_the_generic_it_calls() {
    let src = r#"import { print } from "std/io"
val h = <U>(y: U, n: Int32): Int32 => n
val g = <T>(x: T, n: Int32): Int32 => if n == 0 then 0 else 1 + h([x], n) + g([x], n - 1)
print(g(1, 4))
"#;
    assert_eq!(run(src), vec!["14"]);
}

const NESTED_GENERIC_CALLS_ENCLOSING: &str = r#"import { print } from "std/io"
val outer = <T>(x: T, n: Int32): Int32 =>
  val inner = <U>(y: U, m: Int32): Int32 => if m == 0 then 0 else 1 + outer([y], m - 1)
  inner(x, n)
print(outer("q", 4))
"#;

#[test]
fn test_nested_generic_calling_its_enclosing_generic_infers() {
    assert_eq!(run(NESTED_GENERIC_CALLS_ENCLOSING), vec!["4"]);
}

#[test]
fn test_nested_generic_calling_its_enclosing_generic_asan() {
    if let Some(out) = run_asan_case_full(NESTED_GENERIC_CALLS_ENCLOSING, None, true, true, true) {
        assert_eq!(out, vec!["4"]);
    }
}
