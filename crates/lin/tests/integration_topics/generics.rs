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

#[test]
fn test_generic_function_value_without_a_fixed_type_is_a_check_error() {
    let prelude = r#"val isE = <T>(x: T): Boolean =>
  return match x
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
  return match x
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
  return inner(x, n)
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

// Condition-only `while(() => Boolean)` overload: pure-Lin tail-recursive loop over a captured
// `var`. Verifies: (a) correct output, (b) no stack overflow from the TCO transform (the helper
// `whileLoop` self-recurses in tail position → alloca/loop in LLVM IR). Also checks that the
// existing iterable `while(xs, pred)` form is unaffected.
#[test]
fn test_condition_only_while_overload() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { while } from "std/iter"

// 1-arg overload: accumulate via captured var
var i = 0
while(() =>
  i = i + 1
  return i < 5
)
print(toString(i))

// iterable while still works: collect values until pred fails
var last = 0
[1, 2, -3, 4].while(x =>
  last = x
  return x >= 0
)
print(toString(last))
"#);
    assert_eq!(output, vec!["5", "-3"]);
}

// Regression: `is T` where `T` is a generic type parameter. Before the fix the
// monomorphizer dropped the TypeVar inside the match-arm / `is`-expression pattern,
// so codegen compiled `is T` to a tag check against the 0xFF sentinel that never
// matched — the positive arm was silently dead and the DEFAULT was returned. This
// type-checked fine and returned wrong values at runtime.
#[test]
fn test_is_generic_typevar_match_form() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val genIsT = <T>(v: T | Null, d: T): T =>
  return match v
    is T => v
    else => d

val run = (): Null =>
  print(toString(genIsT(7, -1)))
  print(toString(genIsT("hi", "x")))
  print(toString(genIsT(true, false)))

run()
"#);
    // The PRESENT value must be returned, not the default.
    assert_eq!(output, vec!["7", "hi", "true"]);
}

// `is T` where `T` resolves to a UNION (Int32 | String): the substituted `is <union>`
// must match a value whose runtime tag is ANY member of the union.
#[test]
fn test_is_generic_typevar_resolves_to_union() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val genIsT = <T>(v: T | Null, d: T): T =>
  return match v
    is T => v
    else => d

val pick = (x: Int32 | String, dflt: Int32 | String): Int32 | String =>
  return genIsT(x, dflt)

val run = (): Null =>
  print(toString(pick(99, "def")))
  print(toString(pick("hello", 0)))

run()
"#);
    // Both an Int32 value and a String value match `is T` (T = Int32 | String).
    assert_eq!(output, vec!["99", "hello"]);
}

#[test]
fn test_generic_map_key_stays_invariant_outside_overload_selection() {
    // ADR-026 review regression: a `{ K: V }` map param must NOT admit a map of a DIFFERENT key
    // type anywhere except via instantiation. Both programs used to type-check and then crash
    // (segfault / misaligned pointer) reading an int-keyed map as a String-keyed one.
    let err = run_expect_err(r#"import { print } from "std/io"
import { keys } from "std/object"
import { for } from "std/iter"
val takesStr = (m: { String: Int32 }): Null => keys(m).for(k => print("k=${ k }"))
val gen = <K, V>(m: { K: V }): Null => takesStr(m)
var u: { UInt8: Int32 } = {}
u[3] = 1
gen(u)
"#);
    assert!(err.contains("expected { String: Int32 }"), "expected key-type rejection, got: {err}");

    let err = run_expect_err(r#"import { print } from "std/io"
import { keys } from "std/object"
import { for } from "std/iter"
val both = <K, V>(a: { K: V }, b: { K: V }): Null => keys(b).for(k => print(k))
var s: { String: Int32 } = {}
s["a"] = 1
var u: { UInt8: Int32 } = {}
u[3] = 1
both(s, u)
"#);
    assert!(err.contains("Argument") && err.contains("UInt8"), "expected key mismatch, got: {err}");

    // A user generic over `{ K: V }` still works at a matching key type.
    let out = run(r#"import { print } from "std/io"
import { keys } from "std/object"
import { for } from "std/iter"
val both = <K, V>(a: { K: V }, b: { K: V }): Null => keys(b).for(k => print(k))
var u: { UInt8: Int32 } = {}
u[3] = 1
both(u, u)
"#);
    assert_eq!(out, vec!["3"]);
}

#[test]
fn test_record_into_user_generic_map_param_is_rejected() {
    // ADR-026 review regression: a record / AnyVal object flows into a generic `{ K: V }` param
    // ONLY for std/object's read-only keys/values/entries. A user generic could bind `V` from
    // another argument and read/write the record at the wrong type.
    let err = run_expect_err(r#"import { print } from "std/io"
type R = { "a": Int32, "s": String }
val setIt = <K, V>(m: { K: V }, k: K, v: V): Null => m[k] = v
val r: R = { "a": 1, "s": "x" }
setIt(r, "a", 5)
print(r)
"#);
    assert!(err.contains("expected a map"), "expected record-is-not-a-map rejection, got: {err}");
}

#[test]
fn test_empty_object_literal_does_not_seed_generic_map_key() {
    // ADR-026 review regression: an empty `{}` into a user generic `{ K: V }` must not pin
    // `K := String, V := AnyVal` ahead of the other arguments; it is typed AS the resolved map
    // (so an `{ Int32: V }` instance gets a real Int-keyed map that it can write and re-read).
    let out = run(r#"import { print } from "std/io"
import { keys } from "std/object"
import { length } from "std/array"
import { for } from "std/iter"
val f = <K, V>(m: { K: V }, k: K): Int32 => 0
print(f({}, 3))
val g = <K, V>(m: { K: V }, d: V): V => d
print(g({}, 5) + 1)
val put = <K, V>(m: { K: V }, k: K, v: V): Int32 =>
  m[k] = v
  keys(m).for(x => print(x))
  return keys(m).length()
print(put({}, 7, "seven"))
val size = <K, V>(m: { K: V }): Int32 => keys(m).length()
print(size({}))
"#);
    assert_eq!(out, vec!["0", "6", "7", "1", "0"]);
}

#[test]
fn test_generic_map_key_never_binds_a_non_key_type() {
    // ADR-026 review: the tagged-key runtime path faults on a non-key (Null/Bool/Float) key, which
    // must be unreachable from well-typed code — a nullable key argument is rejected statically.
    let err = run_expect_err(r#"val setIt = <K, V>(m: { K: V }, k: K, v: V): Null => m[k] = v
var m: { Int32: Int32 } = {}
val k: Int32 | Null = null
setIt(m, k, 1)
"#);
    assert!(err.contains("Argument"), "expected nullable-key rejection, got: {err}");

    // Two aliases of ONE generic, both specialized at the same type, stay correct.
    let out = run(r#"import { print } from "std/io"
import { values as a, values as b } from "std/object"
var s: { String: Int32 } = {}
s["x"] = 4
print(a(s)[0] + b(s)[0])
"#);
    assert_eq!(out, vec!["8"]);
}

#[test]
fn test_same_named_generics_across_modules_get_distinct_specializations() {
    // ADR-026 review regression: an imported generic (`values as ov`) and a LOCAL generic of the
    // same source name, specialized at the same type, must not mint the same symbol.
    let out = run(r#"import { print } from "std/io"
import { values as ov } from "std/object"
import { toString } from "std/string"
val values = <K, V>(m: { K: V }): Int32 => 42
var s: { String: Int32 } = {}
s["a"] = 7
print(toString(ov(s)[0] + values(s)))
"#);
    assert_eq!(out, vec!["49"]);
}

#[test]
fn test_generic_recursing_at_nullable_binding_still_specialises_natively() {
    // Widening a binding to `T | Null` on a recursive call is not growth: the Int32
    // instantiation stays a native specialisation.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_nullrec_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_nullrec_{}", id));
    let ll_path = bin_path.with_extension("ll");
    fs::write(&src_path, r#"import { print } from "std/io"
import { toString } from "std/string"
val depth = <T>(x: T, n: Int32): Int32 =>
  return if n <= 0 then 0 else 1 + depth(if n > 2 then x else null, n - 1)
print(toString(depth(1, 4)))
"#).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr));
    let ll = fs::read_to_string(&ll_path).expect("LLVM IR not emitted");
    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(&ll_path);
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "4");
    assert!(ll.contains("define internal i32 @\"depth$Int32\"(i32"),
        "expected a native Int32 specialization, IR:\n{}", ll);
}

/// ADR-019 follow-ups: wide roots over narrow subtrees, `if`/`match` arms, `%`, generic bodies
/// after monomorphisation, and explicit narrowing casts (which must keep truncating semantics).
#[test]
fn test_contextual_int_widening_roots_branches_generics_casts() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { sort } from "std/array"
import { toUInt8 } from "std/number"

val a: UInt8 = 1
val b: UInt8 = 4
val month: UInt8 = 12
val day: Int64 = 1
val t: Int64 = 153 * month + day
print(toString(t))
val x32: Int32 = 10
val d1: Int32 = x32 + (a - b)
print(toString(d1))
val c = true
val d2: Int32 = if c then a - b else 0
print(toString(d2))
val k: Int32 = 1
val d3: Int32 = match k
  is 1 => a - b
  else => 0
print(toString(d3))
val d4: Int32 = (a - b) % 7
print(toString(d4))
val takes64 = (n: Int64): Int64 => n
val g = (x: Number, y: Number) => takes64(x - y)
print(toString(g(a, b)))
print(toString(toUInt8((a - b) / 2)))
val xs: [Int32, UInt8][] = [[1, 4], [2, 1], [3, 9], [4, 5]]
print(toString(xs.sort(([i1, f1], [i2, f2]) => if i1 == i2 then f1 - f2 else f2 - f1)))
"#);
    assert_eq!(
        output,
        vec!["1837", "7", "-3", "-3", "-3", "-3", "126", "[[3, 9], [4, 5], [1, 4], [2, 1]]"]
    );
}

/// Issue #83 (ADR-019): annotated `val`/`var` (and reassignment) of a concrete integer type inside a
/// generic body widen after monomorphisation; unannotated bindings and cast arguments stay narrow.
#[test]
fn test_contextual_int_widening_generic_annotated_bindings() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { toInt64 } from "std/number"

val gen = (x: Number, y: Number) =>
  val d: Int64 = x - y
  return d
val genVar = (x: Number, y: Number) =>
  var e: Int64 = x - y
  return e
val genSet = (x: Number, y: Number) =>
  var e: Int64 = 0
  e = x - y
  return e
val genPlain = (x: Number, y: Number) =>
  val d = x - y
  return d
val genCast = (x: Number, y: Number) =>
  val d: Int64 = toInt64(x - y)
  return d
val a: UInt8 = 1
val b: UInt8 = 4
print(toString(gen(a, b)))
print(toString(genVar(a, b)))
print(toString(genSet(a, b)))
print(toString(genPlain(a, b)))
print(toString(genCast(a, b)))
"#);
    assert_eq!(output, vec!["-3", "-3", "-3", "253", "253"]);
}

/// Issue #83 follow-up: record-literal fields, array elements and indexed stores checked against a
/// concrete integer slot inside a generic body widen too; an unannotated record stays narrow.
#[test]
fn test_contextual_int_widening_generic_compound_targets() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val rec = (x: Number, y: Number) =>
  val r: { "d": Int64 } = { "d": x - y }
  return r["d"]
val arrSet = (x: Number, y: Number) =>
  var a: Int64[] = [0, 0]
  a[1] = x - y
  return a[1]
val arrLit = (x: Number, y: Number) =>
  val a: Int64[] = [x - y, 0]
  return a[0]
val recPlain = (x: Number, y: Number) =>
  val r = { "d": x - y }
  return r["d"]
val a: UInt8 = 1
val b: UInt8 = 4
print(toString(rec(a, b)))
print(toString(arrSet(a, b)))
print(toString(arrLit(a, b)))
print(toString(recPlain(a, b)))
"#);
    assert_eq!(output, vec!["-3", "-3", "-3", "253"]);
}

/// ADR-019 re-review: std/number casts keep their argument's own width (same-width casts included),
/// user functions with a wider param DO widen, generic concrete-declared returns widen. A generic
/// `takes32((x - y) + z)` whose operand does not fit `Int32` (`z: UInt32`) is an implicit narrowing
/// at that instantiation and so a compile error (spec §21, #525 review); it used to compile and
/// silently keep the `UInt32` bits.
#[test]
fn test_contextual_int_widening_casts_user_fns_generics() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { toUInt64, toInt64, toFloat64, toInt32 } from "std/number"

val a: UInt8 = 1
val b: UInt8 = 4
print(toString(toUInt64(a - b)))
print(toString(toInt64(a - b)))
print(toString(toFloat64(a - b)))
val w = (d: Int64): Int32 => 7
val w2 = (d: Int64): Int32 => toInt32(d)
print(toString(w2(a - b)))
val g = (x: Number, y: Number): Int64 => x - y
print(toString(g(a, b)))
val takes32 = (n: Int32): Int32 => n
val h = (x: Number, y: Number, z: Number) => takes32((x - y) + z)
val z: UInt16 = 10
print(toString(h(a, b, z)))
val gc = (x: Number, y: Number) => toFloat64(x - y)
print(toString(gc(a, b)))
"#);
    assert_eq!(
        output,
        vec!["253", "253", "253.0", "-3", "-3", "7", "253.0"]
    );
    let err = run_expect_err(r#"import { print } from "std/io"
val takes32 = (n: Int32): Int32 => n
val h = (x: Number, y: Number, z: Number) => takes32((x - y) + z)
val a: UInt8 = 1
val b: UInt8 = 4
val z: UInt32 = 10
print(h(a, b, z))
"#);
    assert!(err.contains("argument 1 has type UInt32, expected Int32, an implicit narrowing"), "got:\n{err}");
}

#[test]
fn test_generic_phantom_union_param_and_record_field_pinned() {
    // Regression (monomorphizer root cause): a generic function with a PHANTOM type parameter `E`
    // that appears ONLY inside an un-constructed union arm of its return type
    // (`{ "type": "failure", "error": E }` of `Result<T, E>`) must NOT be rejected as
    // uninferrable. The innermost `ok(21)` pins `T = Int32` from its argument; `E` is bound to
    // itself by union-arm matching (nothing at the call carries it), which previously tripped
    // "cannot infer a concrete type". `E` is now recognised as a phantom return param and erased to
    // the `$AnyVal` wildcard (it never reaches a constructed value), so the call monomorphizes.
    //
    // It also exercises the field-substitution + per-variant union index fixes: `mapOk(ok(21), dbl)`
    // infers `U = Int32`, giving `Result<Int32, E>`, and `["value"]` resolves PRECISELY to
    // `Int32 | Null` (the `failure` arm has no `value` — §6.1 safe-bracket / PERFORMANCE.md § Combinator inlining and fusion), matching
    // the `MaybeInt = Int32 | Null` annotation. The program compiles and runs.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }
type MaybeInt = Int32 | Null
val ok = <T, E>(v: T): Result<T, E> =>
  return { "type": "success", "value": v }
val mapOk = <T, U, E>(r: Result<T, E>, f: (T) => U): Result<U, E> =>
  return match r
    has { "type": "success", value } => ok(f(value))
    has { "type": "failure", error } => { "type": "failure", "error": error }
val dbl = (x: Int32): Int32 =>
  return x * 2
val v: MaybeInt = mapOk(ok(21), dbl)["value"]
val arr: MaybeInt[] = [mapOk(ok(21), dbl)["value"]]
print("ok")
"#);
    assert_eq!(output, vec!["ok"]);

    // DIAGNOSTIC: feeding the same union access into a strict (non-nullable) `Int32[]` context is
    // correctly rejected — the union index is `Int32 | Null`, not `Int32`. The message must name the
    // RESOLVED `Int32 | Null` (proving the field was pinned), with no unresolved `?T…` typevar.
    let err = run_expect_err(r#"import { print } from "std/io"
import { length } from "std/array"
import { toString } from "std/string"
type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }
val ok = <T, E>(v: T): Result<T, E> =>
  return { "type": "success", "value": v }
val mapOk = <T, U, E>(r: Result<T, E>, f: (T) => U): Result<U, E> =>
  return match r
    has { "type": "success", value } => ok(f(value))
    has { "type": "failure", error } => { "type": "failure", "error": error }
val dbl = (x: Int32): Int32 =>
  return x * 2
val runBody = (body: () => Int32[]): Int32[] =>
  return body()
val out = runBody(() => [mapOk(ok(21), dbl)["value"]])
print(toString(length(out)))
"#);
    assert!(
        err.contains("Int32 | Null") && !err.contains("?T"),
        "result type-param must be pinned to Int32 (no unresolved ?T typevar), got: {}",
        err
    );
}

#[test]
fn test_generic_over_map_only_param_monomorphizes() {
    // Regression: a generic whose type parameter `T` appears ONLY inside an index-signature map
    // parameter `{ String: T }` must still monomorphize. The IR monomorphizer's `collect_subs` /
    // `mentions_generic_tv` / `subst_type` / `erase_nonconcrete_typevars` were missing a `Type::Map`
    // arm, so `T` was never recovered from the map argument. `object.get`'s third `default: T`
    // param made it register as generic but emit an undefined base symbol; this exercises the
    // map-element binding directly via a user-defined `get`-shaped accessor.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val getOr = <T>(m: { String: T }, key: String, default: T): T =>
  val v = m[key]
  return if v == null then default else v

var m: { String: Int32 } = {}
m["a"] = 7
print(toString(getOr(m, "a", 0)))
print(toString(getOr(m, "missing", 99)))

var s: { String: String } = {}
s["k"] = "hi"
print(getOr(s, "k", "x"))
print(getOr(s, "z", "fallback"))
"#);
    assert_eq!(output, vec!["7", "99", "hi", "fallback"]);
}

/// #372 / #1204: a record stored into an anonymous generic record (`{ "v": T }` with `T` a record) is the same
/// record, as in a concrete wrapper (SPECIFICATION.md §5.9.1).
#[test]
fn test_record_stored_in_an_anonymous_generic_record_is_shared() {
    let output = run(r#"import { print } from "std/io"

type P = { "x": Int32, "name": String }
val wrap = <T>(x: T): { "v": T } => { "v": x }

val g = (): Null =>
  val a: P = { "x": 1, "name": "p" }
  val w = wrap(a)
  val b: P = w["v"]
  b["x"] = 99
  print("read-back write: a=${a["x"]} w=${w["v"]["x"]} b=${b["x"]}")
  a["x"] = 7
  print("original write: a=${a["x"]} w=${w["v"]["x"]}")
  w["v"]["x"] = 5
  print("write through wrapper: a=${a["x"]} w=${w["v"]["x"]}")
  val c: { "v": P } = { "v": a }
  c["v"]["x"] = 42
  print("concrete wrapper: a=${a["x"]} c=${c["v"]["x"]}")
  null
g()
"#);
    assert_eq!(
        output,
        vec![
            "read-back write: a=99 w=99 b=99",
            "original write: a=7 w=7",
            "write through wrapper: a=5 w=5",
            "concrete wrapper: a=42 c=42",
        ]
    );
}

#[test]
fn test_nested_generics_still_parse() {
    // Regression: `>>` shift detection (two ADJACENT `Gt` tokens in VALUE position) must
    // NOT break nested generic type close `>>` in TYPE position. Generic types are parsed
    // by a separate path that closes each level with expect(Gt), so the adjacent `> >` of a
    // nested generic must remain two independent tokens. We assert the parser produces no
    // diagnostics for several nested-generic annotations.
    let source = r#"type Box<T> = { "value": T }
val a: Box<Box<Int32>> = { "value": { "value": 1 } }
val b: Box<Box<Box<Int32>>> = { "value": { "value": { "value": 2 } } }
val c: Array<Array<Int32>> = [[1, 2], [3, 4]]
"#;
    let tokens = lin_lex::Lexer::new(source, 0).tokenize();
    let mut parser = lin_parse::Parser::new(tokens);
    let _module = parser.parse_module();
    assert!(
        parser.diagnostics.is_empty(),
        "nested generics regressed under `>>` shift parsing: {:?}",
        parser.diagnostics.iter().map(|d| d.message.clone()).collect::<Vec<_>>(),
    );
}

#[test]
fn test_generic_combinator_pipeline_inlined() {
    // PERFORMANCE.md § Combinator inlining and fusion: generic map/filter/reduce + the capture-less-lambda inliner. The monomorphic scalar
    // pipeline `range(0,n).map(x=>x*2).filter(x=>x%3==0).reduce(0,(a,x)=>a+x)` lowers to a fully
    // unboxed flat loop (verified separately: zero per-element box/unbox in `main`). Here we assert
    // the VALUE is correct over a small n so a representation/RC bug in the inliner shows up.
    let out = run(r#"import { range, map, filter, reduce } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"
val total = range(0, 10).map(x => x * 2).filter(x => x % 3 == 0).reduce(0, (a, x) => a + x)
print(toString(total))
"#);
    // range 0..10 -> *2 = [0,2,4,6,8,10,12,14,16,18]; %3==0 -> [0,6,12,18]; sum = 36.
    assert_eq!(out, vec!["36"]);
}

// Generic push/append/prepend are `<T>(arr: T[], item: T)` (ADR-012), so the element type is
// enforced — closing the prior soundness hole where an `AnyVal` `push` accepted any item. Pushing a
// String into an Int32[] is now a COMPILE ERROR.
#[test]
fn test_generic_push_element_type_hole_closed() {
    let err = run_expect_err(r#"import { push } from "std/array"
val intArr: Int32[] = [1, 2, 3]
push(intArr, "str")
"#);
    // T unifies to String from the item, so the Int32[] container mismatches.
    assert!(
        err.contains("String") && err.contains("Int32"),
        "push(intArr, \"str\") must be a type error mentioning the element-type mismatch, got: {err}"
    );
    // append likewise enforces the element type.
    let err2 = run_expect_err(r#"import { append } from "std/array"
val intArr: Int32[] = [1, 2, 3]
append(intArr, "str")
"#);
    assert!(err2.contains("String") && err2.contains("Int32"),
        "append(intArr, \"str\") must error, got: {err2}");
}

// `sort`/`sortBy`/`minBy`/`maxBy` are now generic over the element `T` (`sort` is
// `<T>(arr: T[], cmp: (T, T) => Int32): T[]`), so the comparator/keyFn is element-type-checked at
// the call site — closing the prior soundness hole where an `AnyVal` `cmp` accepted any operation on
// its arguments. A comparator that indexes a field the element type lacks is now a COMPILE ERROR.
#[test]
fn test_generic_sort_comparator_element_type_hole_closed() {
    // A comparator typed for String elements, applied to an Int32[]: the comparator's parameter
    // type now pins `T = String`, which mismatches the `Int32[]` array argument. Under the old
    // `cmp: (AnyVal, AnyVal) => Int32` signature this was SILENTLY ACCEPTED (a String comparator was
    // assignable to an AnyVal comparator); it is now a compile error mentioning the element mismatch.
    let err = run_expect_err(r#"import { sort } from "std/array"
val xs: Int32[] = [1, 2, 3]
val cmp = (a: String, b: String): Int32 => if a < b then -1 else 1
val r = sort(xs, cmp)
"#);
    assert!(
        err.contains("Int32") && err.contains("String"),
        "sort(Int32[], stringComparator) must be an element-type error mentioning Int32/String, got: {err}"
    );
}

// The typed RESULT of a generic `sort` preserves the element type: `[3,1,2].sort(...)` is an
// `Int32[]`, so a follow-on `push(intArr, intLiteral)` type-checks while `push(intArr, "s")` does
// not. This proves the element type flows OUT of `sort` (not erased to `AnyVal`).
#[test]
fn test_generic_sort_result_element_type_preserved() {
    // Pushing an Int32 into the sorted Int32[] is fine and reads back.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { sort, push } from "std/array"
val sorted = [3, 1, 2].sort((a, b) => a - b)
push(sorted, 4)
print(toString(sorted))
"#);
    assert_eq!(out, vec!["[1, 2, 3, 4]"]);

    // Pushing a String into the sorted Int32[] is a compile error (T = Int32 flowed through sort).
    let err = run_expect_err(r#"import { sort, push } from "std/array"
val sorted = [3, 1, 2].sort((a, b) => a - b)
push(sorted, "s")
"#);
    assert!(
        err.contains("String") && err.contains("Int32"),
        "push(sortedIntArr, \"s\") must be an element-type error, got: {err}"
    );
}

// TYPE-SOUNDNESS (record field omission via a generic call). Lin records are STRUCTURALLY typed:
// a value with MORE fields than the type (extras) is assignable (width subtyping), but a value
// OMITTING a required field is NOT. The previously-open hole: omission slipped through the generic
// call path — `push(toks, {kind})` where `toks: Token[]` and the `{kind}` item omits the required
// `text`. The shared `T` was bound `T = Token` by the container arg, then silently CLOBBERED to the
// deficient `{kind}` by the item arg (the no-clobber guard's last-wins-on-conflict branch), so the
// arg-compat gate compared `{kind}` vs `{kind}` and trivially passed. Reading the omitted `text`
// (a NULL pointer in the boxed path) then SEGFAULTED. Now the canonical first binding `T = Token`
// is kept and the omitting item is rejected with a clear diagnostic naming the expected full type.
#[test]
fn test_generic_push_record_field_omission_rejected() {
    let err = run_expect_err(
        r#"import { push } from "std/array"
type Token = { "kind": String, "text": String }
val toks: Token[] = []
push(toks, { "kind": "lparen" })
"#,
    );
    // With named-type display (fix/lsp-named-type-display), the expected type shows as the
    // alias name "Token" rather than the structural form. The error still correctly identifies
    // the mismatch; just check that "Token" (the named type) is mentioned as the expected type.
    assert!(
        err.contains("Token"),
        "push of a record OMITTING the required `text` field must be a type error naming the \
         expected type Token, got: {err}"
    );
}

// REGRESSION GUARD for the omission fix: the legitimate last-wins-clobber case must still work.
// `push(uint8Buf, int32Val)` binds `T = UInt8` from the container, then the wider-numeric `Int32`
// item must clobber `T` to `Int32` (the runtime coerces it down to a byte). The narrow
// record-omission guard must NOT fire here (numeric, not a deficient-record conflict).
#[test]
fn test_generic_push_int32_into_uint8_array_needs_explicit_narrowing() {
    let err = run_expect_err(r#"import { push } from "std/array"
val encodeField = (buf: UInt8[], tag: Int32): Null =>
  return push(buf, tag)
val buf: UInt8[] = []
encodeField(buf, 5)
"#);
    assert!(err.contains("not assignable"), "{err}");
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { toUInt8 } from "std/number"
type Field = { "tag": Int32, "bytes": Int32[] }
val encodeField = (buf: UInt8[], field: Field): Null =>
  push(buf, toUInt8(field["tag"]))
val buf: UInt8[] = []
val f: Field = { "tag": 5, "bytes": [1, 2] }
encodeField(buf, f)
print(toString(buf))
"#);
    assert_eq!(out, vec!["[5]"]);
}

// A generic `push` of a generic-`U`-typed element built inside ANOTHER generic function, applied
// cross-module, monomorphizes the nested push at the OUTER instantiation's concrete element type
// (`mymap<Int32,Int32>` → flat `push$Int32`), via the import-of-import thin-intrinsic-wrapper
// inlining of `push`→`lin_push`. Previously this re-homed to the boxed `std_array_push` ($AnyVal),
// which 16-byte tagged-wrote into a 4-byte flat slot → heap-buffer-overflow.
#[test]
fn test_generic_push_nested_in_cross_module_generic() {
    let dir = std::env::temp_dir().join(format!("lin_genpush_nested_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("helpers.lin"),
        "import { push } from \"std/array\"\n\
         import { for } from \"std/iter\"\n\
         export val mymap = <T, U>(arr: T[], f: (T) => U): U[] =>\n  \
           val result: U[] = []\n  \
           arr.for(item => push(result, f(item)))\n  \
           return result\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ length }} from "std/array"
import {{ reduce }} from "std/iter"
import {{ mymap }} from "{}/helpers"
val ints = mymap([1, 2, 3], x => x * 10)
val strs = mymap(["a", "b"], s => s)
print(toString(ints.reduce(0, (acc, x) => acc + x)))
print(toString(length(strs)))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["60", "2"]);
}

#[test]
fn test_generic_identity_int_specialization_is_unboxed() {
    // IR proof: the T=Int32 specialization must pass/return a native i32 with NO
    // lin_box_int32/lin_unbox_int32 around the identity call or inside its body.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_gen_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_gen_{}", id));
    let ll_path = bin_path.with_extension("ll");

    fs::write(&src_path, r#"import { print } from "std/io"
import { toString } from "std/string"
val identity = <T>(x: T): T => x
print(toString(identity(5)))
print(identity("hello"))
"#).unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr));

    let ll = fs::read_to_string(&ll_path).expect("LLVM IR not emitted");
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(&ll_path);

    // The specialization exists, takes and returns native i32.
    assert!(ll.contains("define internal i32 @\"identity$Int32\"(i32"),
        "expected an unboxed i32 specialization, IR:\n{}", ll);
    // The call site passes a native i32 directly (no boxing of the argument).
    assert!(ll.contains("call i32 @\"identity$Int32\"(i32 5)"),
        "expected a native-i32 call to the Int32 specialization, IR:\n{}", ll);

    // No box/unbox appears inside the identity$Int32 body. Slice out its definition and check.
    let body_start = ll.find("define internal i32 @\"identity$Int32\"").unwrap();
    let body = &ll[body_start..];
    let body_end = body.find("\n}").map(|e| e + 2).unwrap_or(body.len());
    let body = &body[..body_end];
    assert!(!body.contains("lin_box_int32") && !body.contains("lin_unbox_int32"),
        "identity$Int32 body must contain no int boxing, got:\n{}", body);
}

// ---------------------------------------------------------------------------
// Phase 4.5: element-type-aware array WRITE path. A monomorphized generic that
// allocates via `arrayAllocate` at a concrete-scalar element type must produce a
// FLAT array, so the flat-allocated producer matches the concrete-typed (flat)
// reader. Previously the alloc stayed tagged while the reader read flat → garbage.
// ---------------------------------------------------------------------------

#[test]
fn test_generic_array_allocate_int32_is_flat_and_correct() {
    // A generic allocator monomorphized at T=Int32: allocate, index-set, index-read, all as
    // a statically-typed Int32[]. Must print 40 (10 + 30). Before the fix this printed garbage
    // (a tagged array read through the flat i32 accessor).
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val allocT = <T>(n: Int32, zero: T): T[] => lin_array_allocate(n)
val a: Int32[] = allocT(3, 0)
a[0] = 10
a[1] = 20
a[2] = 30
print(toString(a[0] + a[2]))
"#);
    assert_eq!(out, vec!["40"]);
}

#[test]
fn test_generic_array_allocate_int32_flat_path_in_ir() {
    // IR proof: the T=Int32 monomorph allocates FLAT (lin_flat_array_alloc_filled_i32) and the
    // reader uses the FLAT getter (lin_flat_array_get_i32) — producer and consumer agree, with
    // no tagged getter (lin_array_get_tagged) and no boxing of the read scalars on this path.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_flat_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_flat_{}", id));
    let ll_path = bin_path.with_extension("ll");

    fs::write(&src_path, r#"import { print } from "std/io"
import { toString } from "std/string"
val allocT = <T>(n: Int32, zero: T): T[] => lin_array_allocate(n)
val a: Int32[] = allocT(3, 0)
a[0] = 10
a[1] = 20
a[2] = 30
print(toString(a[0] + a[2]))
"#).unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr));

    let ll = fs::read_to_string(&ll_path).expect("LLVM IR not emitted");
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(&ll_path);

    // The monomorph body allocates a FLAT i32 array.
    let body_start = ll.find("define internal ptr @\"allocT$Int32\"").expect("missing allocT$Int32 monomorph");
    let body = &ll[body_start..];
    let body_end = body.find("\n}").map(|e| e + 2).unwrap_or(body.len());
    let body = &body[..body_end];
    assert!(body.contains("lin_flat_array_alloc_filled_i32"),
        "allocT$Int32 must allocate a flat i32 array, got:\n{}", body);
    assert!(!body.contains("lin_array_alloc_null"),
        "allocT$Int32 must NOT allocate a tagged array, got:\n{}", body);

    // The reader uses the flat inline path: either the nonneg path (oob trap via
    // lin_flat_array_oob / flat_get_ok labels) or the fully proven-inbounds path
    // (direct GEP+load with flat_data_pp / flat_get labels, no OOB branch at all).
    // Neither case should use the wrapping accessor lin_flat_array_get_i32.
    assert!(
        ll.contains("lin_flat_array_oob") || ll.contains("flat_get_ok")
            || ll.contains("flat_data_pp") || ll.contains("flat_get"),
        "expected an inline flat i32 read of the Int32[] value, IR:\n{}", ll);
    assert!(!ll.contains("lin_flat_array_get_i32"),
        "flat i32 read must NOT call the wrapping accessor (nonneg path uses oob trap), IR:\n{}", ll);
}

#[test]
fn test_generic_array_allocate_string_stays_tagged() {
    // A heap (NON-flat-scalar) element type must stay TAGGED: String[] is allocated tagged and
    // read tagged. Allocate, index-set string elements, read them back. Proves the flat path is
    // gated strictly to scalars and does not corrupt heap-element arrays.
    let out = run(r#"import { print } from "std/io"
val allocT = <T>(n: Int32, zero: T): T[] => lin_array_allocate(n)
val a: String[] = allocT(2, "")
a[0] = "hi"
a[1] = "there"
print(a[0])
print(a[1])
"#);
    assert_eq!(out, vec!["hi", "there"]);
}

#[test]
fn test_generic_array_allocate_string_tagged_path_in_ir() {
    // IR proof for the heap-element case: String[] monomorph stays tagged (lin_array_alloc_null),
    // never a flat allocator.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_strtag_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_strtag_{}", id));
    let ll_path = bin_path.with_extension("ll");

    fs::write(&src_path, r#"import { print } from "std/io"
val allocT = <T>(n: Int32, zero: T): T[] => lin_array_allocate(n)
val a: String[] = allocT(2, "")
a[0] = "hi"
a[1] = "there"
print(a[0])
print(a[1])
"#).unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr));

    let ll = fs::read_to_string(&ll_path).expect("LLVM IR not emitted");
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(&ll_path);

    let body_start = ll.find("define internal ptr @\"allocT$Str\"")
        .or_else(|| ll.find("define internal ptr @\"allocT$String\""))
        .expect("missing allocT String monomorph");
    let body = &ll[body_start..];
    let body_end = body.find("\n}").map(|e| e + 2).unwrap_or(body.len());
    let body = &body[..body_end];
    assert!(body.contains("lin_array_alloc_null"),
        "String[] allocT must allocate a tagged array, got:\n{}", body);
    assert!(!body.contains("lin_flat_array_alloc"),
        "String[] allocT must NOT allocate a flat array, got:\n{}", body);
}

// ---------------------------------------------------------------------------
// Phase 4.5b: extend the element-type-aware flat-array WRITE path to the realistic
// map-shape combinator idiom where the allocation is an INTERMEDIATE `val` binding
// (`val result = lin_array_allocate(n); ...; result`) rather than the trivial
// `=> lin_array_allocate(n)` body. The checker pins the intermediate binding's
// element type to the declared-return element so monomorphization produces a flat
// allocation matching the flat reader. Previously the intermediate binding stayed
// `Array(MAX)` (tagged) while the `Int32[]`-typed consumer read flat → garbage.
// ---------------------------------------------------------------------------

#[test]
fn test_generic_map_intermediate_alloc_int32_is_flat_and_correct() {
    // The full map-shape combinator: declared `U[]`, an intermediate
    // `val result = lin_array_allocate(n)`, written in a for-loop, returned bare.
    // Monomorphized at U=Int32 it must produce a FLAT array read flat. Before the
    // fix this printed garbage (a tagged producer read through the flat i32 accessor).
    let out = run(r#"import { length } from "std/array"
import { for as afor } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"
val mymap = <T, U>(arr: T[], f: (T) => U): U[] =>
  val n = length(arr)
  val result = lin_array_allocate(n)
  var i = 0
  arr.afor(x =>
    result[i] = f(x)
    i = i + 1
  )
  return result
val doubled: Int32[] = mymap([10, 20, 30], x => x * 2)
print(toString(doubled[0]))
print(toString(doubled[1]))
print(toString(doubled[2]))
"#);
    assert_eq!(out, vec!["20", "40", "60"]);
}

#[test]
fn test_generic_map_intermediate_alloc_flat_path_in_ir() {
    // IR proof: the U=Int32 monomorph allocates FLAT (lin_flat_array_alloc*) for the
    // intermediate binding and the consumer reads with the FLAT getter — producer and
    // consumer agree, no tagged allocator (lin_array_alloc_null) on this monomorph.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_imap_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_imap_{}", id));
    let ll_path = bin_path.with_extension("ll");

    fs::write(&src_path, r#"import { length } from "std/array"
import { for as afor } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"
val mymap = <T, U>(arr: T[], f: (T) => U): U[] =>
  val n = length(arr)
  val result = lin_array_allocate(n)
  var i = 0
  arr.afor(x =>
    result[i] = f(x)
    i = i + 1
  )
  return result
val doubled: Int32[] = mymap([10, 20, 30], x => x * 2)
print(toString(doubled[0]))
"#).unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr));

    let ll = fs::read_to_string(&ll_path).expect("LLVM IR not emitted");
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(&ll_path);

    let body_start = ll.find("define internal ptr @\"mymap$Int32_Int32").expect("missing mymap$Int32_Int32 monomorph");
    let body = &ll[body_start..];
    let body_end = body.find("\n}").map(|e| e + 2).unwrap_or(body.len());
    let body = &body[..body_end];
    assert!(body.contains("lin_flat_array_alloc"),
        "mymap$Int32_Int32 must allocate a flat array, got:\n{}", body);
    assert!(!body.contains("lin_array_alloc_null"),
        "mymap$Int32_Int32 must NOT allocate a tagged array, got:\n{}", body);
    // The consumer reads the Int32[] result with the flat inline path (nonneg OOB via oob trap).
    assert!(ll.contains("lin_flat_array_oob") || ll.contains("flat_get_ok"),
        "expected an inline flat i32 read of the Int32[] value, IR:\n{}", ll);
    assert!(!ll.contains("lin_flat_array_get_i32"),
        "flat i32 read must NOT call the wrapping accessor (nonneg path uses oob trap), IR:\n{}", ll);
}

#[test]
fn test_generic_map_intermediate_alloc_string_stays_tagged() {
    // The SAME generic map-shape combinator instantiated at U=String (heap element):
    // must stay TAGGED and correct. Proves the intermediate-alloc refinement is gated
    // strictly to flat scalars and never corrupts a heap-element result.
    let out = run(r#"import { length } from "std/array"
import { for as afor } from "std/iter"
import { print } from "std/io"
val mymap = <T, U>(arr: T[], f: (T) => U): U[] =>
  val n = length(arr)
  val result = lin_array_allocate(n)
  var i = 0
  arr.afor(x =>
    result[i] = f(x)
    i = i + 1
  )
  return result
val tagged: String[] = mymap(["a", "b"], s => "${s}!")
print(tagged[0])
print(tagged[1])
"#);
    assert_eq!(out, vec!["a!", "b!"]);
}

#[test]
fn test_generic_map_intermediate_alloc_mixed_instantiations() {
    // The SAME generic instantiated at BOTH Int32 (flat) and String (tagged) in one
    // program — each monomorph picks its own representation; both must be correct.
    let out = run(r#"import { length } from "std/array"
import { for as afor } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"
val mymap = <T, U>(arr: T[], f: (T) => U): U[] =>
  val n = length(arr)
  val result = lin_array_allocate(n)
  var i = 0
  arr.afor(x =>
    result[i] = f(x)
    i = i + 1
  )
  return result
val ints: Int32[] = mymap([1, 2, 3], x => x * 10)
val strs: String[] = mymap(["a", "b"], s => "${s}!")
print(toString(ints[0]))
print(toString(ints[2]))
print(strs[0])
print(strs[1])
"#);
    assert_eq!(out, vec!["10", "30", "a!", "b!"]);
}

#[test]
fn test_generic_map_intermediate_alloc_json_stays_tagged() {
    // An AnyVal (wildcard) instantiation of the same combinator stays TAGGED and correct —
    // the heterogeneous element representation is preserved.
    let out = run(r#"import { length } from "std/array"
import { for as afor } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"
val mymap = <T, U>(arr: T[], f: (T) => U): U[] =>
  val n = length(arr)
  val result = lin_array_allocate(n)
  var i = 0
  arr.afor(x =>
    result[i] = f(x)
    i = i + 1
  )
  return result
val xs: AnyVal[] = [1, "two", true]
val ys: AnyVal[] = mymap(xs, (x: AnyVal): AnyVal => x)
print(toString(length(ys)))
print(toString(ys[0]))
print(toString(ys[1]))
"#);
    assert_eq!(out, vec!["3", "1", "two"]);
}

#[test]
fn test_generic_nested_call_is_native_in_ir() {
    // IR proof for BUG 1: wrap$Int32 calls id$Int32 (both native i32), with no half-generic
    // `id$T...` copy and no `lin_box_int32(ptr null)`.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_gen_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_gen_{}", id));
    let ll_path = bin_path.with_extension("ll");

    fs::write(&src_path, r#"import { print } from "std/io"
import { toString } from "std/string"
val id = <T>(x: T): T => x
val wrap = <U>(y: U): U => id(y)
print(toString(wrap(42)))
"#).unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr));

    let ll = fs::read_to_string(&ll_path).expect("LLVM IR not emitted");
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(&ll_path);

    assert!(ll.contains("define internal i32 @\"wrap$Int32\"(i32"),
        "expected an unboxed i32 wrap specialization, IR:\n{}", ll);
    assert!(ll.contains("define internal i32 @\"id$Int32\"(i32"),
        "expected an unboxed i32 id specialization, IR:\n{}", ll);
    // wrap$Int32 body must call id$Int32 directly (native).
    let body_start = ll.find("define internal i32 @\"wrap$Int32\"").unwrap();
    let body = &ll[body_start..];
    let body_end = body.find("\n}").map(|e| e + 2).unwrap_or(body.len());
    let body = &body[..body_end];
    assert!(body.contains("call i32 @\"id$Int32\""),
        "wrap$Int32 must call native id$Int32, got:\n{}", body);
    // No half-generic copy and no boxing of a null pointer.
    assert!(!ll.contains("id$T"),
        "no half-generic id$T... copy should exist, IR:\n{}", ll);
    assert!(!ll.contains("lin_box_int32(ptr null)"),
        "no lin_box_int32(ptr null) should appear, IR:\n{}", ll);
}

#[test]
fn test_generic_uninferrable_type_param_errors() {
    // A type parameter unconstrained by args/return must produce a clear diagnostic, not a
    // panic or silently-wrong code.
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
val mk = <T>(): T | Null => null
print(toString(mk()))
"#);
    assert!(err.contains("cannot infer a concrete type for the type parameter"),
        "expected an uninferrable-type-parameter diagnostic, got:\n{}", err);
}

#[test]
fn test_generic_specialization_budget_falls_back_correctly() {
    // With the budget capped at 2, a third distinct instantiation overflows: it emits a warning
    // and falls back to a boxed/type-erased copy — but the program still produces correct output.
    let (stderr, out) = run_with_spec_budget(r#"import { print } from "std/io"
import { toString } from "std/string"
val id = <T>(x: T): T => x
print(toString(id(1)))
print(id("two"))
print(toString(id(true)))
"#, "2");
    assert!(stderr.contains("specialization budget"),
        "expected a budget-overflow warning, got stderr:\n{}", stderr);
    assert_eq!(out, vec!["1", "two", "true"]);
}

// ---------------------------------------------------------------------------
// Phase 4: cross-module generic instantiation (a generic defined in an IMPORTED
// module is specialized in the importing module — see lin-ir monomorphize
// `monomorphize_with_imports` + cross-module body re-homing).
// ---------------------------------------------------------------------------

#[test]
fn test_generic_cross_module_identity() {
    // Step A: a generic `id` defined in an imported user module is monomorphized at the call site
    // in the importer. T=Int32 and T=String both run natively from the same imported definition.
    let dir = std::env::temp_dir().join(format!("lin_xgen_id_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("helpers.lin"),
        "export val id = <T>(x: T): T => x\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ id }} from "{}/helpers"
print(toString(id(5)))
print(id("hi"))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["5", "hi"]);
}

#[test]
fn test_generic_cross_module_identity_is_native_in_ir() {
    // IR proof for Step A: the imported generic specializes to a NATIVE i32 function `id$Int32`
    // in the importer, called with an unboxed i32 (no lin_box_int32 around the argument).
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_xgen_ir_{}", id));
    let _ = fs::create_dir_all(&dir);
    fs::write(dir.join("helpers.lin"), "export val id = <T>(x: T): T => x\n").unwrap();
    let src_path = dir.join("main.lin");
    let bin_path = dir.join("main");
    let ll_path = bin_path.with_extension("ll");
    fs::write(&src_path, format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ id }} from "{}/helpers"
print(toString(id(5)))
print(id("hi"))
"#, dir.to_str().unwrap())).unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    assert!(compile.status.success(), "compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr));
    let ll = fs::read_to_string(&ll_path).expect("LLVM IR not emitted");
    let _ = fs::remove_dir_all(&dir);

    assert!(ll.contains("define internal i32 @\"id$Int32\"(i32"),
        "expected a native i32 cross-module specialization, IR:\n{}", ll);
    assert!(ll.contains("call i32 @\"id$Int32\"(i32 5)"),
        "expected a native-i32 call to the cross-module Int32 specialization, IR:\n{}", ll);
}

#[test]
fn test_generic_cross_module_higher_order_map() {
    // Step B: a higher-order generic `mymap` defined in an imported module — with a Function-typed
    // param and a `for`/`push` loop body — specializes at Int32 in the importer and runs correctly.
    // Exercises cross-module re-homing of the body's sibling/intrinsic references AND the checker
    // change that lets the lambda body bind the generic return type `U`.
    let dir = std::env::temp_dir().join(format!("lin_xgen_map_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("helpers.lin"),
        "import { push } from \"std/array\"\n\
         import { for } from \"std/iter\"\n\
         export val mymap = <T, U>(arr: T[], f: (T) => U): U[] =>\n  \
           val result: U[] = []\n  \
           arr.for(item => push(result, f(item)))\n  \
           return result\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ reduce }} from "std/iter"
import {{ mymap }} from "{}/helpers"
val doubled = mymap([1, 2, 3], x => x * 2)
print(toString(doubled.reduce(0, (acc, x) => acc + x)))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["12"]);
}

#[test]
fn test_generic_cross_module_two_instantiations() {
    // Cache/specialization correctness: the SAME imported generic instantiated at two different
    // element types from one importer mints two distinct specializations, each correct.
    let dir = std::env::temp_dir().join(format!("lin_xgen_two_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("helpers.lin"),
        "import { push } from \"std/array\"\n\
         import { for } from \"std/iter\"\n\
         export val mymap = <T, U>(arr: T[], f: (T) => U): U[] =>\n  \
           val result: U[] = []\n  \
           arr.for(item => push(result, f(item)))\n  \
           return result\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ length }} from "std/array"
import {{ reduce }} from "std/iter"
import {{ mymap }} from "{}/helpers"
val ints = mymap([1, 2, 3], x => x * 10)
val strs = mymap(["a", "b"], s => s)
print(toString(ints.reduce(0, (acc, x) => acc + x)))
print(toString(length(strs)))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["60", "2"]);
}

#[test]
fn test_generic_t_array_param_with_json_arg_is_correct() {
    // GAP 1: a generic `T[]` param unified against an `AnyVal` value binds `T = AnyVal` (the wildcard),
    // monomorphizing to a TAGGED `$AnyVal` instance — NOT leaving `T` unbound (which previously read
    // the array at a bogus element type → null/garbage). The SAME generic applied to a concrete
    // `Int32[]` still specializes to the flat `$Int32` instance. Both must produce correct values.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val firstOf = <T>(arr: T[]): T => arr[0]
val j: AnyVal = [7, 8, 9]
print(toString(firstOf(j)))
val ints: Int32[] = [10, 20, 30]
print(toString(firstOf(ints)))
"#);
    // AnyVal arg → 7 (correct, not null/garbage); Int32 arg → 10 (correct, flat).
    assert_eq!(out, vec!["7", "10"]);
}

#[test]
fn test_generic_t_array_param_json_tagged_int32_flat_in_ir() {
    // IR proof for GAP 1: the AnyVal instantiation mints a TAGGED `firstOf$AnyVal` monomorph (reads via
    // the tagged getter), while the Int32 instantiation mints a FLAT `firstOf$Int32` monomorph
    // (reads via lin_flat_array_get_i32, returns a native i32). No garbage `$T<id>` symbol.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_gap1_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_gap1_{}", id));
    let ll_path = bin_path.with_extension("ll");

    fs::write(&src_path, r#"import { print } from "std/io"
import { toString } from "std/string"
val firstOf = <T>(arr: T[]): T => arr[0]
val j: AnyVal = [7, 8, 9]
print(toString(firstOf(j)))
val ints: Int32[] = [10, 20, 30]
print(toString(firstOf(ints)))
"#).unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr));

    let ll = fs::read_to_string(&ll_path).expect("LLVM IR not emitted");
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(&ll_path);

    // The AnyVal instantiation is named `$AnyVal` (tagged), the Int32 one `$Int32` (flat).
    assert!(ll.contains("\"firstOf$AnyVal\""),
        "expected a tagged firstOf$AnyVal monomorph for the AnyVal arg, IR:\n{}", ll);
    assert!(ll.contains("define internal i32 @\"firstOf$Int32\"(ptr"),
        "expected a flat i32 firstOf$Int32 monomorph for the Int32[] arg, IR:\n{}", ll);
    // Soundness guard: never an unbound-TypeVar `$T<id>` garbage monomorph.
    let re = regex_lite_find_t_id(&ll);
    assert!(re.is_none(),
        "found a garbage unbound-TypeVar monomorph '{}' — GAP 2 regression, IR:\n{}",
        re.unwrap(), ll);
}

#[test]
fn test_generic_import_path_unbound_typevar_is_safe() {
    // GAP 2 (LATENT SOUNDNESS BUG): a generic called INSIDE an imported module on that module's own
    // `AnyVal` param previously emitted a `$T<id>` garbage monomorph keyed on the UNBOUND TypeVar,
    // which read/allocated the array at a bogus element type → runtime `capacity overflow` / heap
    // corruption. The import-monomorphization path must now erase any non-concrete TypeVar to the
    // AnyVal wildcard, producing a correct tagged `$AnyVal` monomorph (the same resolution the main
    // module uses). Module `helpers` exports `doubleAll(arr: AnyVal)` whose body calls the sibling
    // generic `mymap` on its AnyVal param — exactly the import-path-unbound case.
    let dir = std::env::temp_dir().join(format!("lin_gap2_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("helpers.lin"),
        "import { push } from \"std/array\"\n\
         import { for } from \"std/iter\"\n\
         export val mymap = <T, U>(arr: T[], f: (T) => U): U[] =>\n  \
           val result: U[] = []\n  \
           arr.for(item => push(result, f(item)))\n  \
           return result\n\
         export val doubleAll = (arr: AnyVal): AnyVal =>\n  \
           return mymap(arr, x => x * 2)\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ reduce }} from "std/iter"
import {{ doubleAll }} from "{}/helpers"
val r: AnyVal = doubleAll([5, 6, 7])
print(toString(r.reduce(0, (acc, x) => acc + x)))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    // 5+6+7 = 18, doubled = 36. Correct tagged result, no crash, no garbage.
    assert_eq!(output, vec!["36"]);
}

#[test]
fn test_generic_import_path_unbound_typevar_no_garbage_monomorph_in_ir() {
    // IR proof for GAP 2: the import-path `mymap` instantiation driven by `doubleAll`'s AnyVal param
    // mints a tagged `mymap$Json_...` monomorph and NEVER a `$T<id>` garbage symbol.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_gap2_ir_{}", id));
    let _ = fs::create_dir_all(&dir);
    fs::write(dir.join("helpers.lin"),
        "import { push } from \"std/array\"\n\
         import { for } from \"std/iter\"\n\
         export val mymap = <T, U>(arr: T[], f: (T) => U): U[] =>\n  \
           val result: U[] = []\n  \
           arr.for(item => push(result, f(item)))\n  \
           return result\n\
         export val doubleAll = (arr: AnyVal): AnyVal =>\n  \
           return mymap(arr, x => x * 2)\n").unwrap();
    let src_path = dir.join("main.lin");
    let bin_path = dir.join("main");
    let ll_path = bin_path.with_extension("ll");
    fs::write(&src_path, format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ reduce }} from "std/iter"
import {{ doubleAll }} from "{}/helpers"
val r: AnyVal = doubleAll([5, 6, 7])
print(toString(r.reduce(0, (acc, x) => acc + x)))
"#, dir.to_str().unwrap())).unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    assert!(compile.status.success(), "compilation failed:\n{}",
        String::from_utf8_lossy(&compile.stderr));
    let ll = fs::read_to_string(&ll_path).expect("LLVM IR not emitted");
    let _ = fs::remove_dir_all(&dir);

    let garbage = regex_lite_find_t_id(&ll);
    assert!(garbage.is_none(),
        "import-path monomorphization emitted a garbage unbound-TypeVar monomorph '{}' (GAP 2), IR:\n{}",
        garbage.unwrap(), ll);
}

#[test]
fn test_iter_generic_iterable_mixed_call_sites() {
    // Verification #3: a USER-DEFINED generic over the Iterable union, called with both an array and
    // a stream. The body picks the eager or the lazy form at run time, so its return type is the
    // union of both at every call site.
    let array_site = r#"import { map } from "std/iter"
val passthru = <T>(xs: T[] | Iterator | Stream, f: (T) => T) =>
  return xs.map(f)
val a: Int32[] = passthru([1, 2, 3], x => x)
"#;
    let (ok, out) = check_source(array_site);
    assert!(!ok, "the result of a generic Iterable function may be a stream:\n{}", out);

    let narrowed = run(
        r#"import { print } from "std/io"
import { map } from "std/iter"
val passthru = <T>(xs: T[] | Iterator | Stream, f: (T) => T) =>
  return xs.map(f)
val a = passthru([1, 2, 3], x => x + 1)
print(if a is Stream then "stream" else "${a}")
"#,
    );
    assert_eq!(narrowed, ["[2, 3, 4]"]);

    let stream_site = r#"import { stdinStream } from "std/io"
import { map } from "std/iter"
val passthru = <T>(xs: T[] | Iterator | Stream, f: (T) => T) =>
  return xs.map(f)
val s: Stream = stdinStream()
val b: Stream = passthru(s, x => x)
"#;
    let (ok, out) = check_source(stream_site);
    assert!(!ok, "the result of a generic Iterable function may be a list:\n{}", out);

    // A direct (non-generic) combinator call on the same concrete stream DOES yield a Stream.
    let direct = r#"import { stdinStream } from "std/io"
import { map } from "std/iter"
val s: Stream = stdinStream()
val b: Stream = s.map(x => x)
"#;
    let (ok, out) = check_source(direct);
    assert!(
        ok,
        "a direct combinator call on a concrete stream must yield a Stream:\n{}",
        out
    );
}

#[test]
fn test_number_param_string_arg_is_compile_error() {
    // A `String` argument fails the numeric bound at the call site — a clear compile error.
    let err = run_expect_err(r#"import { print } from "std/io"
val isEven = (x: Number) => x % 2 == 0
print(isEven("hi"))
"#);
    assert!(
        err.contains("expected a numeric type") && err.contains("String"),
        "String into a Number param should be a numeric-bound error; got:\n{}",
        err
    );
}

#[test]
fn test_number_binding_position_is_clear_error() {
    // `Number` is a parameter/return CONSTRAINT, not a value type — using it on a `val`/`var`
    // binding has no concrete representation. The error must point the user at a concrete family
    // rather than the misleading "Unknown type 'Number'".
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
val total: Number = 0
print(toString(total))
"#);
    assert!(
        err.contains("parameter constraint, not a value type")
            && (err.contains("Int32") || err.contains("Float64")),
        "Number in binding position should give the constraint-guidance error; got:\n{}",
        err
    );
}

#[test]
fn test_overload_duplicate_signature_is_error() {
    let err = run_expect_err(r#"val f = (a: Int32): Int32 => a
val f = (a: Int32): String => "x"
"#);
    assert!(err.contains("duplicate definition"), "got: {err}");
}

#[test]
fn test_overload_no_matching_is_error() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
val f = (a: Int32): Int32 => a
val f = (a: String): Int32 => 0
print(toString(f(true)))
"#);
    assert!(err.contains("no matching overload"), "got: {err}");
}

#[test]
fn test_overload_arg_undefined_var_reports_arg_error_stdlib() {
    // #85: an argument's own error must not be masked by "no matching overload".
    let err = run_expect_err(r#"import { print } from "std/io"
import { toInt32 } from "std/number"
print(toInt32(nope))
"#);
    assert!(err.contains("nope"), "got: {err}");
    assert!(!err.contains("no matching overload"), "got: {err}");
}

#[test]
fn test_overload_arg_undefined_var_reports_arg_error_collect() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { collect } from "std/stream"
print(collect(missingStream))
"#);
    assert!(err.contains("missingStream"), "got: {err}");
    assert!(!err.contains("no matching overload"), "got: {err}");
}

#[test]
fn test_overload_arg_undefined_var_reports_arg_error_user_overload() {
    let err = run_expect_err(r#"import { print } from "std/io"
val f = (a: Int32): Int32 => a
val f = (a: String): Int32 => 0
print(f(1 + undefinedThing))
"#);
    assert!(err.contains("undefinedThing"), "got: {err}");
    assert!(!err.contains("no matching overload"), "got: {err}");
}

#[test]
fn test_overload_union_argument_is_error() {
    // A union argument matches no single overload — static-only resolution (§14.6).
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
val f = (a: Int32): Int32 => a
val f = (a: String): Int32 => 0
val x: Int32 | String = 5
print(toString(f(x)))
"#);
    assert!(err.contains("no matching overload"), "got: {err}");
}

#[test]
fn test_overload_ambiguous_call_is_error() {
    // Both overloads match equally well; neither is more specific.
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
type A = { "x": Int32 }
type B = { "y": Int32 }
val f = (a: A): Int32 => a["x"]
val f = (b: B): Int32 => b["y"]
val both: { "x": Int32, "y": Int32 } = { "x": 1, "y": 2 }
print(toString(f(both)))
"#);
    assert!(err.contains("ambiguous call"), "got: {err}");
}

#[test]
fn test_overload_anyval_argument_ambiguous_is_error() {
    let src = format!(
        "{}val v: AnyVal = {{ \"n\": 5 }}\nprint(f(v))\n",
        ANYVAL_OVERLOAD_PRELUDE
    );
    let err = run_expect_err(&src);
    assert!(
        err.contains("ambiguous call to `f(AnyVal)`")
            && err.contains("argument 1 is `AnyVal`, so more than one overload could accept it"),
        "got: {err}"
    );
    assert!(err.contains("(A) => Int32") && err.contains("(A[]) => Int32"), "got: {err}");
    assert!(err.contains("narrow the argument first"), "got: {err}");
}

#[test]
fn test_overload_anyval_narrowed_record_runs() {
    let src = format!(
        "{}val v: AnyVal = {{ \"n\": 5 }}\nval a = A.fromJson(v)\nmatch a\n  is A => print(f(a))\n  else => print(-1)\n",
        ANYVAL_OVERLOAD_PRELUDE
    );
    assert_eq!(run(&src), vec!["5"]);
}

#[test]
fn test_overload_anyval_narrowed_array_runs() {
    let src = format!(
        "{}val v: AnyVal = [{{ \"n\": 1 }}, {{ \"n\": 2 }}]\nval a = As.fromJson(v)\nmatch a\n  is As => print(f(a))\n  else => print(-1)\n",
        ANYVAL_OVERLOAD_PRELUDE
    );
    assert_eq!(run(&src), vec!["2"]);
}

#[test]
fn test_overload_cross_module() {
    // ADR-014 cross-module: an imported overload set resolves at the importer's call sites.
    let dir = std::env::temp_dir().join(format!("lin_overload_xmod_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("shapes.lin"),
        "export val describe = (n: Int32): String => \"int:${n}\"\n\
         export val describe = (s: String): String => \"str:${s}\"\n\
         export val describe = (a: Int32, b: Int32): String => \"pair:${a + b}\"\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ describe }} from "{}/shapes"
print(describe(7))
print(describe("hi"))
print(describe(2, 3))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["int:7", "str:hi", "pair:5"]);
}

#[test]
fn test_overload_cross_module_aliased() {
    // An aliased import of an overloaded name still resolves all overloads under the alias.
    let dir = std::env::temp_dir().join(format!("lin_overload_xmod_alias_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("lib.lin"),
        "export val enc = (n: Int32): String => \"i\"\n\
         export val enc = (s: String): String => \"s\"\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ enc as e }} from "{}/lib"
print(e(1))
print(e("x"))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["i", "s"]);
}

#[test]
fn test_overload_cross_module_merged_by_receiver_type() {
    // ADR-014 cross-module merge: importing the SAME function name from TWO separate modules
    // must form a single overload set (not shadow). Selection at the call site by receiver type.
    let dir = std::env::temp_dir().join(format!("lin_overload_xmod_merge_recv_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("ma.lin"),
        "export type A = { \"a\": Int32 }\n\
         export val create = (x: A, n: Int32): Int32 => x[\"a\"] + n\n").unwrap();
    std::fs::write(dir.join("mb.lin"),
        "export type B = { \"b\": Int32 }\n\
         export val create = (y: B, s: String): String => \"v${s}\"\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ A, create }} from "{dir}/ma"
import {{ B, create }} from "{dir}/mb"
val a: A = {{ "a": 1 }}
val b: B = {{ "b": 2 }}
print(a.create(5))
print(b.create("x"))
"#, dir = dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["6", "vx"]);
}

#[test]
fn test_overload_cross_module_merged_by_arity() {
    // ADR-014 cross-module merge: same-name imports from two modules, distinguished by arity.
    let dir = std::env::temp_dir().join(format!("lin_overload_xmod_merge_arity_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("m1.lin"),
        "export val add = (a: Int32): Int32 => a + 10\n").unwrap();
    std::fs::write(dir.join("m2.lin"),
        "export val add = (a: Int32, b: Int32): Int32 => a + b\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ add }} from "{dir}/m1"
import {{ add }} from "{dir}/m2"
print(add(3))
print(add(3, 4))
"#, dir = dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["13", "7"]);
}

#[test]
fn test_overload_numeric_same_sign_picks_narrowest() {
    // Same-signedness numeric overloads are totally ordered by subtyping, so an exact-width
    // argument already resolves to its own width (no tie-break needed).
    let out = run(r#"import { print } from "std/io"
val enc = (v: UInt16): String => "16"
val enc = (v: UInt32): String => "32"
val enc = (v: UInt64): String => "64"
val a: UInt16 = 1
val b: UInt32 = 2
val c: UInt64 = 3
print(enc(a))
print(enc(b))
print(enc(c))
"#);
    assert_eq!(out, vec!["16", "32", "64"]);
}

#[test]
fn test_generic_recursive_sum_alias_is_rejected() {
    // #215 review: a GENERIC recursive sum alias is rejected by the resolver, so no generic
    // recursive sum ever reaches the sum gate (it would not be registered as a sum alias, PERFORMANCE.md § Nullable sums
    // item 8). If generic recursive aliases become legal, they must be registered per instantiation.
    let err = run_expect_err(r#"import { print } from "std/io"
type Leaf<T> = { "k": "leaf", "v": T }
type Node<T> = { "k": "node", "l": Tree<T>, "r": Tree<T> }
type Tree<T> = Leaf<T> | Node<T>
val t: Tree<Int32> = { "k": "leaf", "v": 3 }
print(t)
"#);
    assert!(err.contains("a generic type can't refer to itself"), "got: {err}");
}

#[test]
fn test_spread_of_int_map_through_generic_or_anyval_converts_keys() {
    // A generic `T` spread is String-keyed statically; if it is an int-keyed map at runtime the
    // merge converts its keys to decimal strings (was: int keys stored as string pointers).
    let output = run(r#"import { print } from "std/io"
val f = <T>(t: T, k: String) => { ...t, [k]: 1 }
val im: { Int32: Int32 } = { 1: 10, -2: 20 }
print(f(im, "x"))
val big: UInt64 = 18446744073709551615
val um = { [big]: 5 }
print(f(um, "y"))
"#);
    assert_eq!(output, vec![
        r#"{"1": 10, "-2": 20, "x": 1}"#,
        r#"{"18446744073709551615": 5, "y": 1}"#,
    ]);
}

#[test]
fn test_map_spread_open_record_and_generic_sources() {
    // An open `{}` record or a generic `T` can hold values of any type at runtime: rejected
    // under a concrete V (was read back as a string pointer), accepted into `{ String: AnyVal }`.
    let err = run_expect_err(r#"val f = (o: {}) =>
  val r: { String: Int64 } = { ...o, "z": 1 }
  return r
"#);
    assert!(err.contains("open record type"), "got: {err}");
    let err = run_expect_err(r#"val g = <T>(x: T) =>
  val r: { String: Int64 } = { ...x, "b": 1 }
  return r
"#);
    assert!(err.contains("generic or not-yet-inferred"), "got: {err}");
    let output = run(r#"import { print } from "std/io"
val f = (o: {}) =>
  val r: { String: AnyVal } = { ...o, "z": -1 }
  return r
print(f({ "q": "s" }))
val g = <T>(x: T) =>
  val r: { String: AnyVal } = { ...x, "b": 0.5 }
  return r
print(g({ "a": "s" }))
"#);
    assert_eq!(output, vec![r#"{"q": "s", "z": -1}"#, r#"{"a": "s", "b": 0.5}"#]);
}

/// #302: an `if` whose branches are raw boxed generic call results (`Result<Int32, ?E>` /
/// `Result<?T, String>`) merging into an eligible sum (`Result<Int32, String>`) must re-project each
/// branch into a `*SumNode`; forwarding the boxes made the merge phi `Boxed` while its consumers read
/// it as a SumNode (repr-verifier panic, and a leak of 5 allocations per evaluation).
#[test]
fn test_if_merge_of_boxed_generic_results_into_sum_type() {
    let out = run(r##"import { print } from "std/io"
import { range, for } from "std/iter"

type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }

val ok = <T, E>(v: T): Result<T, E> =>
  return { "type": "success", "value": v }

val err = <T, E>(e: E): Result<T, E> =>
  return { "type": "failure", "error": e }

val once = (i: Int32): Int32 =>
  val r: Result<Int32, String> = if i % 2 == 0 then ok(i) else err("bad")
  val s: Result<Int32, String> = r
  return match s
    has { "type": "success", value } => value
    else => 0

var total = 0
range(0, 10).for(i => total = total + once(i))
print(total)
"##);
    assert_eq!(out, vec!["20"]);
}

#[test]
fn test_nullable_record_nested_and_generic_key_reads() {
    // Issue #103 review: union receiver (`outer["m"][1]`) and generic-key (`values()`) reads.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { values, entries } from "std/object"
import { push } from "std/array"
type T = { "v": Int32, "w": Int32 }
val o: { String: { Int32: T | Null } } = { "m": { 1: null, 2: { "v": 7, "w": 8 } } }
print(o["m"][1])
print(o["m"][2])
print(o["m"][3])
print(o["q"][1])
val im: { Int32: T | Null } = { 1: null, 2: { "v": 7, "w": 8 } }
print(im.values())
print(im.entries())
var arr: (T | Null)[] = []
arr.push(if true then { "v": 1, "w": 2 } else null)
arr.push(if false then { "v": 1, "w": 2 } else null)
print(arr)
"#);
    assert_eq!(
        output,
        vec![
            "null",
            r#"{"v": 7, "w": 8}"#,
            "null",
            "null",
            r#"[null, {"v": 7, "w": 8}]"#,
            r#"[[1, null], [2, {"v": 7, "w": 8}]]"#,
            r#"[{"v": 1, "w": 2}, null]"#,
        ]
    );
}

#[test]
fn test_recursive_map_alias_generics() {
    // Issue #116: std/object `values`/`entries`/`keys`/`fromEntries` and a user generic over
    // `{ K: V }` applied to a self-recursive map alias bound the value TypeVar to the opaque
    // `Named("Tree")`, so reads were classified as a raw nullable sealed pointer (garbage + abort).
    let output = run_rc_strict(r#"import { print } from "std/io"
import { values, entries, keys, fromEntries } from "std/object"
import { length } from "std/array"
type Tree = { String: Tree }
val leaf: Tree = {}
val t: Tree = { "a": { "b": { "c": leaf } }, "d": leaf }
print(keys(t))
print(values(t))
print(entries(t))
t.entries(([k, v]) => print("${ k }=${ v }"))
val back: Tree = fromEntries(entries(t))
print(back)
val firstVal = <K, V>(m: { K: V }): V | Null =>
  val vs = values(m)
  return if vs.length() == 0 then null else vs[0]
print(firstVal(t))
type ITree = { Int32: ITree }
val il: ITree = {}
val it: ITree = { 1: { 2: { 3: il } }, 5: il }
print(keys(it))
print(values(it))
print(entries(it))
it.entries(([k, v]) => print("${ k }=${ v }"))
"#);
    assert_eq!(
        output,
        vec![
            r#"["a", "d"]"#,
            r#"[{"b": {"c": {}}}, {}]"#,
            r#"[["a", {"b": {"c": {}}}], ["d", {}]]"#,
            r#"a={"b": {"c": {}}}"#,
            "d={}",
            r#"{"a": {"b": {"c": {}}}, "d": {}}"#,
            r#"{"b": {"c": {}}}"#,
            "[1, 5]",
            r#"[{"2": {"3": {}}}, {}]"#,
            r#"[[1, {"2": {"3": {}}}], [5, {}]]"#,
            r#"1={"2": {"3": {}}}"#,
            "5={}",
        ]
    );
}

#[test]
fn test_recursive_map_alias_generic_result_use() {
    // Issue #116 review: the result of a generic over `{ K: V }` applied to a recursive map alias
    // must be usable by the caller (index, null compare, match), a wrapped self-reference
    // (`Tree | Null`) must work, and so must mutual recursion.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { values, entries } from "std/object"
import { length } from "std/array"
type Tree = { String: Tree }
val t: Tree = { "a": { "b": {} }, "d": {} }
val firstVal = <K, V>(m: { K: V }): V | Null =>
  val vs = values(m)
  return if vs.length() == 0 then null else vs[0]
val f = firstVal(t)
if f != null then print(f["b"])
print(f == null)
print(match f
  is Null => "null"
  else => "map")
val e: Tree = {}
print(firstVal(e) == null)
type W = { String: W | Null }
val w: W = { "a": { "b": null }, "c": null }
print(values(w))
print(entries(w))
print(firstVal(w))
type A = { String: B }
type B = { String: A }
val a: A = { "x": { "y": {} } }
print(values(a))
"#);
    assert_eq!(
        output,
        vec![
            "{}",
            "false",
            "map",
            "true",
            r#"[{"b": null}, null]"#,
            r#"[["a", {"b": null}], ["c", null]]"#,
            r#"{"b": null}"#,
            r#"[{"y": {}}]"#,
        ]
    );
}

// Issue #113: an empty `[]` argument must not pin a type variable that a sibling binds.
#[test]
fn test_generic_inference_empty_array_defers_to_sibling() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
type Opt<T> = { "v": T } | Null
val get = <T>(o: Opt<T>, d: T): T =>
  return match o
    has { v } => v
    else => d
val c: Opt<Int8[]> = null
val r = get(c, [])
print(toString(length(r)))
val cn: Int8[] | Null = null
val pick = <T>(a: T, b: T): T => a
val r2 = pick(cn, [])
print(toString(r2 == null))
// callback annotation still wins over the deferred literal
val h = <T>(init: T | Null, f: (T) => T, d: T): T => f(init ?? d)
val hr: Int32[] = h([], (x: Int32[]) => x, [])
print("ok")
"#);
    assert_eq!(output, vec!["0", "true", "ok"]);
}

// Issue #113 review: `{}` still binds like before, and `Either`-shaped unions are not mis-unified.
#[test]
fn test_generic_inference_empty_object_and_union_regressions() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val f = <T>(a: T, b: T): Int32 => 1
print(toString(f({}, { "x": 1 })))
type Either<L, R> = { "left": L } | { "right": R }
val fromLeft = <L, R>(e: Either<L, R>, d: L): L =>
  return match e
    has { left } => left
    else => d
val e: Either<Int32, String> = { "left": 3 }
print(toString(fromLeft(e, 0)))
"#);
    assert_eq!(output, vec!["1", "3"]);
}

#[test]
fn test_array_pattern_expression_forms_and_generic_param() {
    // PR #124 review: `x is [..]` / `x has [..]` expression forms test the array; an uppercase
    // generic type parameter in an array pattern still binds; object-field sub-pattern too.
    let output = run_rc_strict(r#"import { print } from "std/io"
val p: AnyVal = [1, 2]
print(p is [1, y])
print(p is [2, y])
print(p is [1, 2, 3])
print(p has [1, ...r])
print(p has [3, ...r])
val g = <K>(x: AnyVal): AnyVal =>
  return match x
    is [K, v] => K
    else => null
print(g([7, 8]))
val g2 = <K>(x: AnyVal): AnyVal =>
  return match x
    is { "a": K } => K
    else => null
print(g2({ "a": 5 }))
"#);
    assert_eq!(output, vec!["true", "false", "false", "true", "false", "7", "5"]);
}

#[test]
fn test_anyval_array_read_back_non_number_element_faults() {
    let err = run_expect_err(r#"import { print } from "std/io"
val mixed: AnyVal = [1, "a"]
val bad: Int32[] = mixed
print(bad)
"#);
    assert!(err.contains("expected an integer at $[1]"), "got: {}", err);
}

/// #195 review: the checker and the monomorphizer must bind a variable seen at two types the
/// same way (the wider `Int32 | Null` wins), including a runtime `null`.
#[test]
fn test_generic_conflicting_bindings_join_consistently() {
    let output = run(r#"import { print } from "std/io"
val pick = <T>(b: T | Null, a: T): T | Null => b ?? a
val x: Int32 | Null = 5
val y: Int32 | Null = null
print(pick(x, y))
print(pick(y, x))
print(pick(y, y))
"#);
    assert_eq!(output, vec!["5", "5", "null"]);
}

// #270: a generic `xs.map(f)` wrapper with `U = R | Null` (boxed closure return -> raw nullable).
#[test]
fn test_generic_map_wrapper_nullable_record_result() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { map } from "std/iter"
type In = { "a": Int32, "b": String }
type O = { "v": Int32, "in": In | Null }
val i0: In = { "a": 5, "b": "x" }
val mapT = <T, U>(xs: T[], f: (T) => U): U[] => xs.map(f)
val u = mapT([i0], (t: In): In | Null => t)
print(u)
val o: O = { "v": 1, "in": i0 }
val o2: O = { "v": 2, "in": null }
val u2 = mapT([o, o2], t => t["in"])
print(u2[0] == null)
print(u2[1] == null)
print(u2)
"#);
    assert_eq!(
        output,
        vec![
            r#"[{"a": 5, "b": "x"}]"#,
            "false",
            "true",
            r#"[{"a": 5, "b": "x"}, null]"#,
        ]
    );
}

#[test]
fn test_with_lock_generic_param_to_flat_array_mutates_in_place() {
    // #309: the lambda param of `withLock(box, a => push(a, 1))` is a generic `TypeVar`, unboxed to
    // `push`'s flat `Int32[]` parameter by a borrowing `lin_unbox_ptr` (no +1). Releasing that
    // borrow (the first attempt at the leak fix) over-released the shared array and lost updates.
    // Every push must land in the shared array, with strict RC verification on.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { push, length } from "std/array"
import { shared, get, withLock } from "std/async"
val box = shared([])
withLock(box, a => push(a, 1))
print(length(get(box)))
withLock(box, a => push(a, 1))
withLock(box, a => push(a, 1))
print(length(get(box)))
"#);
    assert_eq!(output, vec!["1", "3"]);
}

/// #371: a generic wrapper `{ "v": T }` instantiated with `P | Null`: the read `w["v"]` of an open record field is projected into
/// the raw nullable struct (a fresh +1, or null) like a typed-map read, and the result's representation says so. It used to hand the
/// slot's own box on as the raw pointer and crash on release. Output checked, ASan + leak detector.
#[test]
fn test_generic_wrapper_of_a_nullable_record_round_trips() {
    const SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"

type P = { "x": Int32, "name": String }
val wrap = <T>(x: T): { "v": T } => { "v": x }

val f = (): Null =>
  val v0: P | Null = { "x": 2, "name": "q" }
  val w = wrap(v0)
  val v1: P | Null = w["v"]
  print("v1 ${toString(v1)}")
  null
f()
"#;
    let want = vec![r#"v1 {"x": 2, "name": "q"}"#.to_string()];
    assert_eq!(run_asan_case(SRC, false, false).expect("build"), want);
    if let Some(out) = run_asan_case(SRC, true, true) {
        assert_eq!(out, want, "asan");
    }
}

// A GENERIC overload set with three or more members: each member's type parameters must bind its
// OWN quantified ids. They were recorded per binding NAME, so every member's body re-bound the
// last member's ids and the overloads' slots got cross-wired (`g(e)` reported "expected
// `{ String: Boolean }`").
#[test]
fn test_generic_overload_set_of_three_resolves_each_member() {
    let output = run(r#"import { print } from "std/io"
val g = <K>(obj: { K: String }): Int32 => 1
val g = <K>(obj: { K: Int32 }): Int32 => 2
val g = <K>(obj: { K: Boolean }): Int32 => 3
val e: { String: String } = {}
val i: { String: Int32 } = {}
val b: { String: Boolean } = {}
print(g(e))
print(g(i))
print(g(b))
"#);
    assert_eq!(output, vec!["1", "2", "3"]);
}

// ADR-017 (#476): a generic `T` bound from the first argument and widened by a later one must
// specialise at the SAME type the checker chose; the monomorphizer used to keep the first binding
// and read a boxed union / Float64 argument as a raw Int32 (garbage, lost fractions).
#[test]
fn test_generic_later_wider_argument_widens_t_consistently() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { error } from "std/object"

val twoP = <T>(a: T, b: T): String => "${a}|${b}"
val pair = <T>(a: T, b: T): T[] => [a, b]
val mkE = (): Int32 | Error => error("boom")
val mkS = (): Int32 | String => "s"

val main = (): Null =>
  val e = mkE()
  val s = mkS()
  print(twoP(1, e))
  print(twoP(1, s))
  print(twoP(1, 2.5))
  print(twoP(2.5, 1))
  print(toString(pair(1, 2.5)))
  print(toString(pair(1, s)))
  print(toString(pair(e, 1)))
  null
main()
"#);
    assert_eq!(
        output,
        vec![
            "1|{\"type\": \"error\", \"message\": \"boom\"}",
            "1|s",
            "1.0|2.5",
            "2.5|1.0",
            "[1.0, 2.5]",
            "[1, \"s\"]",
            "[{\"type\": \"error\", \"message\": \"boom\"}, 1]",
        ]
    );
}

// ADR-017 (#476 review): the two binding passes must agree in every position — across a function
// argument (`apply2`/`map2` with the #475 instantiation of `show`/`half`), through a recursive alias
// (compatibility is evaluated against the type env, not env-less), and WITHIN one argument
// (`rec2({ "x": 1, "y": 2.5 })`, the later field widens `T`).
#[test]
fn test_generic_bindings_agree_across_function_args_recursive_aliases_and_one_argument() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { error } from "std/object"

type L = { "v": Int32, "next": L | Null }

val twoP = <T>(a: T, b: T): String => "${toString(a)}|${toString(b)}"
val apply2 = <T, R>(a: T, b: T, f: (T) => R): String => "${f(a)},${f(b)}"
val map2 = <T>(a: T, b: T, f: (T) => T): T[] => [f(a), f(b)]
val show = <T>(x: T): String => toString(x)
val half = (x: Float64): Float64 => x / 2.0
val rec2 = <T>(r: { "x": T, "y": T }): String => "${r["x"]}|${r["y"]}"
val mkE = (): Int32 | Error => error("boom")

val main = (): Null =>
  print(apply2(1, 2.5, show))
  print(toString(map2(1, 2.5, half)))
  val l: L = { "v": 2, "next": { "v": 3, "next": null } }
  print(twoP({ "v": 1, "next": null }, l))
  print(twoP(l, { "v": 1, "next": null }))
  print(rec2({ "x": 1, "y": 2.5 }))
  val e = mkE()
  print(rec2({ "x": 1, "y": e }))
  null
main()
"#);
    assert_eq!(
        output,
        vec![
            "1.0,2.5",
            "[0.5, 1.25]",
            "{\"v\": 1, \"next\": null}|{\"v\": 2, \"next\": {\"v\": 3, \"next\": null}}",
            "{\"v\": 2, \"next\": {\"v\": 3, \"next\": null}}|{\"v\": 1, \"next\": null}",
            "1.0|2.5",
            "1|{\"type\": \"error\", \"message\": \"boom\"}",
        ]
    );
}

// ADR-017 (#476 re-review): the union-leftover binding arm (`T | Null` against a union field) must
// rebind like the plain TypeVar arm: `{ "a": 1, "b": x }` with `x: Float64 | Null` is `T = Float64`
// in the checker, and the monomorphizer used to keep `Int32` (first wins) for the specialisation.
#[test]
fn test_generic_union_leftover_binding_rebinds_like_the_checker() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val f = <T>(r: { "a": T, "b": T | Null }): String => "${toString(r["a"])}|${toString(r["b"])}"
val mk = (): Float64 | Null => 2.5

val main = (): Null =>
  val x = mk()
  print(f({ "a": 1, "b": x }))
  null
main()
"#);
    assert_eq!(output, vec!["1.0|2.5"]);
}

// ADR-017: a generic function named as a call argument is instantiated at the use site against
// the callee's expected function type. Before, it was eta-expanded over its own unbound type
// parameter and silently miscompiled (`filter(xs, isBig)` gave `[]`, `map(xs, id)` gave nulls).
#[test]
fn test_generic_function_passed_by_name_is_instantiated_at_the_use_site() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { filter, map, reduce, some } from "std/iter"
import { sortBy } from "std/array"

val isBig = <T>(x: T): Boolean => x != null
val dbl = <T>(x: T): T[] => [x, x]
val plus = (a: Number, b: Number): Number => a + b
val key = <T>(x: T): T => x
val show = <T>(x: T): String => toString(x)
val takesInt = (g: (Int32) => Boolean, v: Int32): Boolean => g(v)

val main = (): Null =>
  val xs: Int32[] = [3, 1, 2]
  val ss: String[] = ["b", "a"]
  print(toString(filter(xs, isBig)))
  print(toString(map(xs, key)))
  print(toString(map(ss, dbl)))
  print(toString(reduce(xs, 0, plus)))
  print(toString(sortBy(xs, key)))
  print(toString(map(xs, show)))
  print(toString(some(ss, isBig)))
  print(toString(takesInt(isBig, 4)))
  null
main()
"#);
    assert_eq!(
        output,
        vec![
            "[3, 1, 2]",
            "[3, 1, 2]",
            "[[\"b\", \"b\"], [\"a\", \"a\"]]",
            "6",
            "[1, 2, 3]",
            "[\"3\", \"1\", \"2\"]",
            "true",
            "true",
        ]
    );
}

#[test]
fn test_generic_function_value_with_no_concrete_expected_type_is_a_clear_error() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
val isBig = <T>(x: T): Boolean => x != null
val takes = <T>(f: (T) => Boolean): Int32 => 1
print(toString(takes(isBig)))
"#);
    assert!(err.contains("used as a first-class value"), "got: {err}");
}

/// #508 (ADR-022): inside its own body an unbounded type parameter is rigid. Using a `T` as a
/// concrete type is a compile error at the generic definition: a concrete argument, a concrete
/// declared return, an annotated binding, an array element, and an arithmetic / logical operator.
/// Before, these monomorphized into garbage output, an LLVM verifier failure or a codegen panic.
#[test]
fn test_generic_body_rejects_type_param_as_concrete_type() {
    let header = "import { print } from \"std/io\"\nval f = (r: { \"a\": Int32 | Null }): Int32 => r[\"a\"] ?? 0\nval fa = (a: Int32[]): Int32 => a[0]\n";
    let cases: &[(&str, &str, &str)] = &[
        ("val g = <T>(x: T): Int32 => f(x)\nval v: { \"a\": String } = { \"a\": \"hi\" }\nprint(g(v))\n", "Argument 1 has type", "`T` is a type parameter of this generic function"),
        ("val g = <T>(x: T): Int32 => x\nprint(g(\"s\"))\n", "declared return type is Int32", "`T` is a type parameter"),
        ("val g = <T>(x: T): Int32 =>\n  val y: Int32 = x\n  return y\nprint(g(\"s\"))\n", "Expected type Int32", "`T` is a type parameter"),
        ("val g = <T>(x: T): Int32 => fa([x])\nprint(g(\"s\"))\n", "Expected type Int32", "`T` is a type parameter"),
        ("val g = <T>(x: T): Int32 => x + 1\nprint(g(\"s\"))\n", "Cannot apply operator + to `T`", "bound it"),
        ("val g = <K>(x: K): Boolean => !x\nprint(g(1))\n", "Cannot apply operator ! to `K`", "bound it"),
    ];
    for (body, msg, help) in cases {
        let err = run_expect_err(&format!("{header}{body}"));
        assert!(err.contains(msg), "expected {msg:?} for:\n{body}\ngot:\n{err}");
        assert!(err.contains(help), "expected help {help:?} for:\n{body}\ngot:\n{err}");
    }
}

/// #508 review: the holes the first rigid rule missed are compile errors at the definition, with
/// the type parameter shown by its source name (`T`, not a `?T` id) and operators as symbols.
#[test]
fn test_generic_body_rigid_rule_review_holes() {
    let header = "import { print } from \"std/io\"\nimport { map, reduce } from \"std/iter\"\nval f = (n: Int32): Int32 => n + 1\n";
    let cases: &[(&str, &str)] = &[
        // An untyped lambda parameter inside the body takes `T` from its hint.
        ("val g = <T>(xs: T[]) => xs.map(x => f(x))\nprint(g([\"a\"]))\n", "Argument 1 has type T, expected Int32"),
        // A target that merely mentions a type variable is not a free pass.
        ("val g = <T>(x: T): T[] => x\nprint(g(5))\n", "declared return type is T[]"),
        ("val g = <T, U>(x: T, y: U): U => x\nprint(g(1, \"s\"))\n", "declared return type is U"),
        // A concrete value cannot stand in for `T`, including a default.
        ("val g = <T>(x: T): T => 1\nprint(g(\"s\"))\n", "Function body has type Int32, declared return type is T"),
        ("val g = <T>(x: T, y: T = 1): T => y\nprint(g(\"s\"))\n", "Expected type T, got Int32"),
        // Ordering against a concrete type, `&&`, and calling a `T`.
        ("val g = <T>(x: T): Boolean => x < 3\nprint(g(\"s\"))\n", "Cannot apply operator < to `T`"),
        ("val g = <T>(x: T): Boolean => x && true\nprint(g(\"s\"))\n", "Cannot apply operator && to `T`"),
        ("val g = <T>(x: T) => x(1)\nprint(g(5))\n", "Cannot call a value of type `T`"),
    ];
    for (body, msg) in cases {
        let err = run_expect_err(&format!("{header}{body}"));
        assert!(err.contains(msg), "expected {msg:?} for:\n{body}\ngot:\n{err}");
        assert!(!err.contains("?T"), "raw type-variable id in:\n{err}");
    }
}

/// #508 review: generic ids are module-unique, so an imported generic's leftover parameter (`E` of
/// `ok`) is not mistaken for the importer's own rigid parameter with the same per-module number.
#[test]
fn test_generic_rigid_ids_do_not_collide_across_modules() {
    let dir = std::env::temp_dir().join(format!("lin_rigid_xmod_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("res.lin"),
        "export type Result<T, E> = { \"type\": \"success\", \"value\": T } | { \"type\": \"failure\", \"error\": E }\nexport val ok = <A, E>(v: A): Result<A, E> => { \"type\": \"success\", \"value\": v }\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ ok, Result }} from "{}/res"
val g = <P, Q>(x: P, y: Q): Int32 =>
  val r: Result<Int32, String> = ok(1)
  return 1
print(g("s", 2))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["1"]);
}

/// #525 review round 5: ordering a rigid `T` against `T | Null` (a map lookup) is accepted, as
/// the concrete `Int32 < Int32 | Null` is.
#[test]
fn test_generic_rigid_ordering_against_nullable_same_param() {
    let src = r#"import { print } from "std/io"
val lt = <T>(m: { String: T }, x: T): Boolean => x < m["k"]
val gt = <T>(m: { String: T }, x: T): Boolean => m["k"] > x
val m: { String: Int32 } = { "k": 5 }
print(lt(m, 3))
print(gt(m, 3))
print(lt(m, 7))
"#;
    assert_eq!(run(src), vec!["true", "true", "false"]);
    // A different type is still rejected.
    let err = run_expect_err(
        r#"val bad = <T>(m: { String: Int32 }, x: T): Boolean => x < m["k"]
"#,
    );
    assert!(err.contains("Cannot apply operator <"), "got: {err}");
}

/// #525 review round 5: polymorphic recursion is recognised by the callee's BINDING, so a
/// self-call from inside a lambda in the body qualifies, while a parameter or nested function
/// that only shares the enclosing function's name does not get the outer `T` suspended.
#[test]
fn test_generic_polymorphic_recursion_keyed_on_binding() {
    let src = r#"import { print } from "std/io"
import { map } from "std/iter"
import { length } from "std/array"
val nest = <T>(x: T, n: Int32): Int32 => if n == 0 then 0 else [x].map(y => nest([y], n - 1)).length()
print(nest(1, 3))
"#;
    assert_eq!(run(src), vec!["1"]);
    let err = run_expect_err(
        r#"val f = <T>(x: T, f: (T[]) => Int32): Int32 => f(x)
"#,
    );
    assert!(err.contains("Argument 1 has type T, expected T[]"), "got: {err}");
    let err = run_expect_err(
        r#"val g = <T>(x: T): Int32 =>
  val g = (y: T[]): Int32 => 0
  return g(x)
"#,
    );
    assert!(err.contains("Argument 1 has type T, expected T[]"), "got: {err}");
    // Round 6: only the callee's OWN parameters are re-instantiated. The enclosing `T` into an
    // unrelated `Int32` parameter of a self-call is still an error, and a nested non-generic
    // helper over the enclosing `T` takes that `T` itself, so a literal cannot stand in for it.
    let err = run_expect_err(
        r#"val t = <T>(x: T, n: Int32): Int32 => if n == 0 then 0 else t(x, x)
"#,
    );
    assert!(err.contains("Argument 2 has type T, expected Int32"), "got: {err}");
    let err = run_expect_err(
        r#"val outer = <T>(x: T, n: Int32): Int32 =>
  val inner = (y: T, m: Int32): Int32 => if m == 0 then 0 else inner(1, m - 1)
  return inner(x, n)
"#,
    );
    assert!(err.contains("Argument 1 has type Int32, expected T"), "got: {err}");
}

/// #508 review: a `match` arm that is impossible for an instantiation (`is Int32` at `T = String`)
/// is dropped from that specialisation rather than compiled at the wrong type (a codegen panic).
#[test]
fn test_generic_match_arm_impossible_for_instantiation_is_pruned() {
    let src = r#"import { print } from "std/io"
val g = <T>(x: T): Int32 => match x
  is Int32 => x + 1
  else => 0
print(g(1))
print(g("s"))
"#;
    assert_eq!(run(src), vec!["2", "0"]);
}

/// #508 review, the soundness backstop: a body the checker accepts but that is ill-typed for one
/// instantiation is rejected after monomorphization, at the instantiating call, naming the
/// specialisation.
#[test]
fn test_generic_specialisation_verifier_rejects_ill_typed_instantiation() {
    // `Number` is not rigid in the checker (ADR-019 widens a `Number` into a concrete integer
    // target), so a `Float64` instantiation flowing into an integer is caught here.
    let cases: &[(&str, &str, &str)] = &[
        (
            "val f = (x: Number): Int32 => x\nprint(f(2))\nprint(f(2.5))\n",
            "This call instantiates `f` with type arguments [Float64]",
            "the function body has type Float64, expected Int32",
        ),
    ];
    for (body, at, what) in cases {
        let err = run_expect_err(&format!("import {{ print }} from \"std/io\"\nimport {{ reduce }} from \"std/iter\"\n{body}"));
        assert!(err.contains(at), "expected {at:?} for:\n{body}\ngot:\n{err}");
        assert!(err.contains(what), "expected {what:?} for:\n{body}\ngot:\n{err}");
    }
}

/// #525 review: spec §21 holds for instantiated `Number` code. A value only flows into a slot it
/// widens into losslessly; every implicit narrowing (one row each) is a compile error at the call
/// that instantiates it, so `f(big)` no longer means different things at different use sites.
#[test]
fn test_generic_number_instantiation_rejects_implicit_narrowing() {
    let cases: &[(&str, &str, &str)] = &[
        // Int64 into a declared Int32 return.
        (
            "val f = (x: Number): Int32 => x\nval big: Int64 = 5000000000\nprint(f(big))\n",
            "This call instantiates `f` with type arguments [Int64]",
            "has type Int64, expected Int32, an implicit narrowing",
        ),
        // Int32 into UInt8.
        (
            "val f = (x: Number): UInt8 => x\nval v: Int32 = 300\nprint(f(v))\n",
            "with type arguments [Int32]",
            "has type Int32, expected UInt8, an implicit narrowing",
        ),
        // Signed into unsigned.
        (
            "val f = (x: Number): UInt64 => x\nval v: Int32 = 3\nprint(f(v))\n",
            "with type arguments [Int32]",
            "has type Int32, expected UInt64, an implicit narrowing",
        ),
        // UInt64 into Int64.
        (
            "val f = (x: Number): Int64 => x\nval v: UInt64 = 3\nprint(f(v))\n",
            "with type arguments [UInt64]",
            "has type UInt64, expected Int64, an implicit narrowing",
        ),
        // Float64 into Float32.
        (
            "val f = (x: Number): Float32 => x\nprint(f(2.5))\n",
            "with type arguments [Float64]",
            "has type Float64, expected Float32, an implicit narrowing",
        ),
        // A Number-typed `x` at Int64 passed on to an Int32 parameter.
        (
            "val takes = (n: Int32): Int32 => n\nval f = (x: Number): Int32 => takes(x)\nval big: Int64 = 5\nprint(f(big))\n",
            "with type arguments [Int64]",
            "argument 1 has type Int64, expected Int32, an implicit narrowing",
        ),
    ];
    for (body, at, what) in cases {
        let err = run_expect_err(&format!("import {{ print }} from \"std/io\"\n{body}"));
        assert!(err.contains(at), "expected {at:?} for:\n{body}\ngot:\n{err}");
        assert!(err.contains(what), "expected {what:?} for:\n{body}\ngot:\n{err}");
        assert!(err.contains("std/number"), "expected an explicit-cast help for:\n{body}\ngot:\n{err}");
        assert!(!err.contains("add a bound"), "a `Number` param must not be told to add a `Number` bound:\n{err}");
    }
}

/// #525 review: the lossless widenings of §21 still flow in instantiated `Number` code, and
/// arithmetic at the operands' width keeps ADR-019's contextual widening into a wider slot.
#[test]
fn test_generic_number_instantiation_keeps_lossless_widenings() {
    let src = r#"import { print } from "std/io"
val f = (x: Number): Int64 => x
val g = (x: Number): Float64 => x
val takes = (n: Int64): Int64 => n
val h = (x: Number): Int64 => takes(x)
val d = (x: Number, y: Number): Int32 => x - y
val a: UInt8 = 200
val b: Int32 = -4
val c: UInt32 = 7
val one: UInt8 = 1
val five: UInt8 = 5
print(f(a))
print(f(b))
print(f(c))
print(g(b))
print(h(a))
print(d(one, five))
"#;
    assert_eq!(run(src), vec!["200", "-4", "7", "-4.0", "200", "-4"]);
}

/// #525 review: a comparator lambda whose untyped params take a `Number` element hint keeps the
/// expected `Int32` return, so ADR-019 widens `b - a` at `UInt8` instead of wrapping.
#[test]
fn test_generic_number_comparator_widens_to_expected_return() {
    let src = r#"import { print } from "std/io"
import { sort } from "std/array"
val descN = (xs: Number[]) => xs.sort((a, b) => b - a)
val u: UInt8[] = [1, 5, 3]
val i: Int32[] = [1, 5, 3]
print(descN(u))
print(descN(i))
"#;
    assert_eq!(run(src), vec!["[5, 3, 1]", "[5, 3, 1]"]);
}

/// #525 review: ordering two values of one type parameter is only meaningful for numbers and
/// strings (spec §28.10); an instantiation at a record, array or boolean is a compile error, and
/// `sort`/`min`/`max` over ordered types keep working.
#[test]
fn test_generic_ordering_rejects_unordered_instantiation() {
    let header = "import { print } from \"std/io\"\nimport { min } from \"std/array\"\nval lt = <T>(a: T, b: T): Boolean => a < b\n";
    let cases: &[(&str, &str)] = &[
        ("print(lt([1], [2]))\n", "operator `<` is applied to a value of type Int32[], which has no ordering"),
        ("print(lt({ \"a\": 1 }, { \"a\": 2 }))\n", "which has no ordering"),
        ("print(lt(true, false))\n", "operator `<` is applied to a value of type Boolean"),
        ("val r = [{ \"a\": 1 }, { \"a\": 2 }]\nprint(r.min())\n", "which has no ordering"),
    ];
    for (body, msg) in cases {
        let err = run_expect_err(&format!("{header}{body}"));
        assert!(err.contains(msg), "expected {msg:?} for:\n{body}\ngot:\n{err}");
    }
    let ok = format!(
        "{header}import {{ max, sort }} from \"std/array\"\nprint(lt(1, 2))\nprint(lt(\"b\", \"a\"))\nprint([3, 1, 2].min())\nprint([\"b\", \"a\"].max())\nprint([2.5, 1.5].min())\nprint([3, 1, 2].sort((a, b) => a - b))\n"
    );
    assert_eq!(run(&ok), vec!["true", "false", "1", "b", "1.5", "[1, 2, 3]"]);
}

/// #525 review: a nested instantiation chain `h -> g -> f` is ONE error at the outermost call,
/// naming the specialisations outermost first and keeping the `here:` note at the offending
/// expression.
#[test]
fn test_generic_nested_instantiation_error_is_reported_once_outermost_first() {
    let src = "import { print } from \"std/io\"\nval f = (x: Number): Int32 => x\nval g = (x: Number): Int32 => f(x)\nval h = (x: Number): Int32 => g(x)\nprint(h(2.5))\n";
    let err = run_expect_err(src);
    assert_eq!(err.matches("Error:").count(), 1, "one error expected:\n{err}");
    let (ih, ig, iff) = (err.find("`h` with").unwrap(), err.find("`g` with").unwrap(), err.find("`f` with").unwrap());
    assert!(ih < ig && ig < iff, "chain must read outermost first:\n{err}");
    assert!(err.contains("here:"), "the offending expression must keep its label:\n{err}");
    assert!(!err.contains("add a bound"), "a `Number` param must not be told to add a `Number` bound:\n{err}");
}

/// #525 re-review B1: an imported generic that calls another generic of its own module has that
/// inner call specialised and verified too (it used to go through the boxed original unchecked:
/// `g(2.5)` printed `0`, `g(big)` at `Int64` printed `705032704`).
#[test]
fn test_imported_generic_calling_sibling_generic_is_verified() {
    let dir = std::env::temp_dir().join(format!("lin_sibling_generic_{}", std::process::id()));
    let _ = std::fs::create_dir_all(dir.join("imp"));
    std::fs::write(
        dir.join("imp/lib.lin"),
        "export val f = (x: Number): Int32 => x\nexport val g = (x: Number): Int32 => f(x)\nexport val h = (x: Number): Number => f(x) + 1\n",
    )
    .unwrap();
    let lib = dir.join("imp/lib");
    let lib = lib.to_str().unwrap();
    let bad = [
        ("print(g(2.5))\n", "has type Float64, expected Int32"),
        ("val big: Int64 = 5000000000\nprint(g(big))\n", "has type Int64, expected Int32"),
        ("val v: UInt32 = 4000000000\nprint(g(v))\n", "has type UInt32, expected Int32"),
    ];
    for (body, msg) in bad {
        let err = run_expect_err(&format!("import {{ print }} from \"std/io\"\nimport {{ g }} from \"{lib}\"\n{body}"));
        assert!(err.contains(msg), "expected {msg:?} for:\n{body}\ngot:\n{err}");
        assert!(err.contains("`g` with type arguments"), "the chain names `g`:\n{err}");
    }
    // Several bad instantiations in one program are reported in source order.
    let err = run_expect_err(&format!(
        "import {{ print }} from \"std/io\"\nimport {{ g }} from \"{lib}\"\nval big: Int64 = 5\nval v: UInt32 = 4\nprint(g(2.5))\nprint(g(big))\nprint(g(v))\n"
    ));
    let (a, b, c) = (
        err.find("with type arguments [Float64]").unwrap(),
        err.find("with type arguments [Int64]").unwrap(),
        err.find("with type arguments [UInt32]").unwrap(),
    );
    assert!(a < b && b < c, "errors must be in source order:\n{err}");
    let ok = run(&format!(
        "import {{ print }} from \"std/io\"\nimport {{ g, h }} from \"{lib}\"\nval s: Int16 = -7\nval u: UInt8 = 200\nprint(g(s))\nprint(g(u))\nprint(g(3))\nprint(h(u))\n"
    ));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(ok, vec!["-7", "200", "3", "201"]);
}

/// #525 review round 4: the post-mono verifier must accept every body the checker accepted.
/// `&&`/`||` take any operand (truthiness), so a nullable operand in a generic body
/// stays valid after specialisation.
#[test]
fn test_generic_body_truthiness_operands_survive_verification() {
    let src = r#"import { print } from "std/io"
val run = <T>(xs: T[], cfg: { "verbose": Boolean | Null }): Int32 => if cfg["verbose"] && true then 1 else 0
val run3 = <T>(xs: T[], cfg: { "verbose": Boolean | Null }): Int32 => if cfg["verbose"] || false then 1 else 0
print(run([1], { "verbose": null }))
print(run3([1], { "verbose": true }))
"#;
    assert_eq!(run(src), vec!["0", "1"]);
}

/// #525 review round 4: a counter seed stays an integer, as in the concrete program.
#[test]
fn test_generic_number_reduce_counter_seed_keeps_its_own_type() {
    let src = r#"import { print } from "std/io"
import { reduce } from "std/iter"
val countPos = (xs: Number[]) => xs.reduce(0, (n, x, k) => if x > 0 then n + 1 else n)
val one: UInt8 = 1
val a: UInt8[] = [one, one, one]
print(countPos(a))
print(countPos([1.5, -2.0, 3.0]))
"#;
    assert_eq!(run(src), vec!["3", "2"]);
}

/// #508 regression guard: a generic calling a generic whose literal-joined return (`h` returns the
/// `Int32` join) differs from its parameter type passes the verifier and computes as before:
/// `h(n) + 1` at `UInt8` is `256`. A bare `Number` return is the body's type, as an un-annotated
/// return is.
#[test]
fn test_generic_number_nested_call_follows_the_callee_return() {
    let src = r#"import { print } from "std/io"
val h = (n: Number): Number => if n > 0 then n else 0
val f = (n: Number) => h(n) + 1
val r = (n: Number) => { "b": if n > 0 then n else 9 }
val a: UInt8 = 255
val b: Int8 = 127
val c: Int16 = 32767
print(f(a))
print(f(b))
print(f(c))
print(r(a))
"#;
    // Not `Int64`: there the `0` branch makes the join `Int32` in the generic body (literal typing,
    // unchanged by #508), so `9000000000` truncates as it did before.
    assert_eq!(run(src), vec!["256", "128", "32768", "{\"b\": 255}"]);
}

/// #525 re-review: a direct self-recursive call re-instantiates the generic's own type parameters
/// (polymorphic recursion), so the rigid rule must not treat the callee's `T` as a concrete
/// target. A rigid misuse INSIDE such an argument is still reported.
#[test]
fn test_generic_polymorphic_recursion_is_accepted() {
    let src = r#"import { print } from "std/io"
val g = <T>(x: T, n: Int32): Int32 =>
  return if n <= 0 then 0 else 1 + g([x], n - 1)
val d = <T>(x: T, n: Int32): Int32 =>
  return if n <= 0 then 0 else 1 + d(if n > 2 then x else null, n - 1)
print(g(1, 3))
print(d(1, 4))
"#;
    assert_eq!(run(src), vec!["3", "4"]);

    let err = run_expect_err(
        "import { print } from \"std/io\"\nval takesInt = (v: Int32): Int32 => v + 1\nval f = <T>(x: T, n: Int32): Int32 =>\n  return if n <= 0 then 0 else f(takesInt(x), n - 1)\nprint(f(1, 2))\n",
    );
    assert!(err.contains("Argument 1 has type T, expected Int32"), "got:\n{err}");
}

/// #508 (ADR-022): the rigid rule only applies inside the function's own body and only to concrete
/// targets. Generic targets, `AnyVal`, `==`, `Number` arithmetic, a callee's leftover unbound
/// parameter (`E` of `ok(1)`) and a generic function passed by name keep working.
#[test]
fn test_generic_body_rigid_params_keep_generic_uses_working() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { reduce } from "std/iter"
type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }
val ok = <T, E>(v: T): Result<T, E> => { "type": "success", "value": v }
val idf = <T>(x: T): T => x
val orNull = <T>(x: T): T | Null => x
val app = <T, U>(x: T, f: (T) => U): U => f(x)
val wrap = <T>(x: T): T[] => [idf(x)]
val same = <T>(a: T, b: T): Boolean => a == b
val show = <T>(x: T): String => toString(x)
val dyn = <T>(x: T): AnyVal => x
val inc = (x: Number): Number => x + 1
val clamp = (x: Number): Number => if x > 1 then 1 else x
val total = (xs: Number[]): Number => xs.reduce(xs[0] - xs[0], (a, b, i) => a + b)
val ap2 = (g: (Int32, Int32) => Int32, v: Int32): Int32 => g(v, v)
val first = <T>(a: T, b: T): T => a
val r: Result<Int32, String> = ok(1)
print(show(app(3, n => n + 1)))
print(show(wrap("w")))
print(show(same(2, 2)))
print(show(orNull(5)))
print(show(dyn(6)))
print(show(inc(7)))
print(show(clamp(2.5)))
print(show(total([1.5, 2.25])))
print(show(ap2(first, 8)))
print(match r
  is { "type": "success", "value": Int32 } => "ok"
  else => "err")
"#;
    assert_eq!(run(src), vec!["4", "[\"w\"]", "true", "5", "6", "8", "1.0", "3.75", "8", "ok"]);
}

/// ADR-017: a generic predicate passed to a combinator inside a generic body is instantiated in each
/// specialisation; the dropped generic original is not reported as a first-class use. (A genuinely
/// unanchored value use is still reported: `test_generic_function_value_with_no_concrete_expected_type_is_a_clear_error`.)
#[test]
fn test_generic_predicate_passed_inside_a_specialised_generic_body() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { filter } from "std/iter"
import { length } from "std/array"
val isErr = <T>(x: T): Boolean =>
  return match x
    is Error => true
    else => false
val countErrors = <T>(xs: T[]): Int32 => xs.filter(isErr).length()
val e: Int32 | Error = { "type": "error", "message": "m" }
val xs: (Int32 | Error)[] = [1, e, 3, e]
val se: String | Error = { "type": "error", "message": "s" }
val ys: (String | Error)[] = ["a", se]
print(toString(countErrors(xs)))
print(toString(countErrors(ys)))
"#;
    assert_eq!(run(src), vec!["2", "1"]);
}

/// #529 review: the record-item binding is limited to `std/array` `push`. Other `<T>(arr: T[], item: T)`
/// generics (`append`, `prepend`, a user generic) keep `T = AnyVal`, so reading the result of a mixed
/// array is a clean dynamic fault, not a segfault from a record-typed read of a non-record element.
#[test]
fn test_generic_over_an_anyval_array_and_a_record_item_stays_dynamic() {
    for (imp, call) in [
        ("import { append } from \"std/array\"", "append(xs, { \"a\": 1 })[0][\"a\"] * 2"),
        ("import { prepend } from \"std/array\"", "prepend(xs, { \"a\": 1 })[1][\"a\"] * 2"),
        ("val first = <T>(arr: T[], item: T): T => arr[0]", "first(xs, { \"a\": 1 })[\"a\"] * 2"),
    ] {
        let src = format!(
            "import {{ print }} from \"std/io\"\n{imp}\nval run = (xs: AnyVal) => print({call})\nrun([1, \"s\"])\n"
        );
        let err = run_expecting_fault(&src);
        assert!(err.contains("cannot apply operator"), "{imp}: {err}");
    }
}

// #555: a generic over an array of a self-recursive record (`type Tree = { ..., "l": Tree | Null }`)
// segfaulted. The sealed-array gate admitted the `Named("Tree") | Null` row only when the element
// Object's `name` was `Tree`, and the monomorphizer drops names, so `Tree[]` was a packed pointer
// array at the call site and a boxed array inside `first$SObj_...`. The gate now matches the alias by
// layout. Covers first/last/index, a generic map/filter, an anonymous record of the same shape, and a
// nested recursive record.
#[test]
fn test_generic_over_recursive_record_array_keeps_the_packed_repr() {
    let out = run_rc_exact(r#"import { print } from "std/io"
import { map, filter, take, drop } from "std/iter"
import { length, at, reverse, zip, slice } from "std/array"
import { toString } from "std/string"
type Tree = { "v": Int32, "tag": String, "l": Tree | Null }
type S = { "x": Int32, "nxt": S | Null }
type Inner = { "x": Int32, "s": String }
type Deep = { "in": Inner, "name": String, "next": Deep | Null }
val first = <T>(xs: T[]): T => xs[0]
val lastOf = <T>(xs: T[]): T => xs[length(xs) - 1]
val pick = <T>(xs: T[], i: Int32): T => xs[i]
val ident = <T>(xs: T[]): T[] => xs
val t0: Tree = { "v": 0, "tag": "leaf", "l": null }
val t1: Tree = { "v": 1, "tag": "a", "l": t0 }
val t2: Tree = { "v": 2, "tag": "b", "l": t1 }
val ts: Tree[] = [t1, t2]
print(first(ts)["tag"])
print(lastOf(ts)["tag"])
print(pick(ts, 1)["v"])
val la = ts.at(1)
print(if la is Null then "none" else la["tag"])
val l = first(ts)["l"]
print(if l is Null then "null" else l["tag"])
print(ident(ts).map(t => t["tag"]))
print(ts.filter(t => t["v"] > 1).map(t => t["tag"]))
print(ts.map(t => first([t, t])["v"]))
print(first(ident(ts))["tag"])
val anon = [{ "v": 7, "tag": "anon", "l": null }]
print(first(anon)["tag"])
val d1: Deep = { "in": { "x": 1, "s": "p" }, "name": "d1", "next": null }
val d2: Deep = { "in": { "x": 2, "s": "q" }, "name": "d2", "next": d1 }
val ds: Deep[] = [d2, d1]
print(first(ds)["in"]["s"])
print(lastOf(ds)["name"])
val dn = first(ds)["next"]
print(if dn is Null then "null" else dn["in"]["x"].toString())
print(ident(ds).map(d => d["name"]))
val ss: S[] = [{ "x": 1, "nxt": { "x": 2, "nxt": null } }, { "x": 3, "nxt": null }]
print(ss.reverse())
print(ts.reverse().map(t => t["tag"]))
print(ts.zip(ts).map(p => p[0]["tag"]))
print(ts.take(1).map(t => t["tag"]))
print(ts.drop(1).map(t => t["tag"]))
print(ts.slice(1, 2).map(t => t["tag"]))
"#);
    assert_eq!(
        out,
        vec![
            "a", "b", "2", "b", "leaf", "[\"a\", \"b\"]", "[\"b\"]", "[1, 2]", "a", "anon", "q", "d1", "1", "[\"d2\", \"d1\"]",
            "[{\"x\": 3, \"nxt\": null}, {\"x\": 1, \"nxt\": {\"x\": 2, \"nxt\": null}}]",
            "[\"b\", \"a\"]", "[\"a\", \"b\"]", "[\"a\"]", "[\"b\"]", "[\"b\"]",
        ]
    );
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
type Tree = {{ "v": Int32, "tag": String, "l": Tree | Null }}
val first = <T>(xs: T[]): T => xs[0]
var total = 0
range(0, {n}).for(i =>
  val t: Tree = {{ "v": i, "tag": "t${{i}}", "l": {{ "v": i + 1, "tag": "c", "l": null }} }}
  val ts: Tree[] = [t, t]
  total = total + first(ts)["v"])
print(total)
"#);
    assert_eq!(run_rc_exact(&prog(3)), vec!["3"]);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "generic_rec_arr_a"),
        live_allocs_with_leak_runtime(&prog(30), "generic_rec_arr_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with iterations ({a} -> {b})");
}

// #555: the same crossing through generics imported from another module, at a record type that
// module exports.
#[test]
fn test_imported_generic_over_recursive_record_array() {
    let dir = std::env::temp_dir().join(format!("lin_555_xmod_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("lib.lin"), r#"export type Node = { "id": Int32, "label": String, "next": Node | Null }
export val head = <T>(xs: T[]): T => xs[0]
export val mk = (id: Int32, label: String, next: Node | Null): Node => { "id": id, "label": label, "next": next }
"#).unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ head, mk, Node }} from "{}/lib"
val first = <T>(xs: T[]): T => xs[0]
val n1 = mk(1, "one", null)
val n2 = mk(2, "two", n1)
val ns: Node[] = [n2, n1]
print(head(ns)["label"])
print(first(ns)["label"])
val nx = head(ns)["next"]
print(if nx is Null then "null" else nx["label"])
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["two", "two", "one"]);
}

// #566: a generic whose type argument is a recursive record's own self-reference field
// (`T = Node | Null`) — both the bracket read (`r["next"]`) and the destructured binding
// (`{ next }`). Monomorphization left the binding as `Named("Node") | Null`, so the specialized
// body read the field off its boxed (anon-layout) record parameter as a boxed union and handed the
// box back where the caller expects the raw nullable `*sealed Node`. The binding is now unrolled one
// level (PERFORMANCE.md § Nullable records), and a nullable sealed-record field of a boxed record destructures through the
// projecting `o["k"]` read instead of a borrowed `FieldGet`.
#[test]
fn test_generic_over_recursive_records_self_reference_field() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
type Node = { "v": Int32, "next": Node | Null, "s": String }
val nextOf = <T>(r: { "v": Int32, "next": T, "s": String }): T => r["next"]
val nextDes = <T>({ next }: { "v": Int32, "next": T, "s": String }): T => next
val tail: Node = { "v": 2, "next": null, "s": "b" }
val n: Node = { "v": 1, "next": tail, "s": "a" }
print(toString(nextOf(n)))
print(toString(nextDes(n)))
val m = nextOf(n)
print(if m is Null then "null" else m["s"])
print(toString(nextDes(tail)))
"#;
    let expected = vec![r#"{"v": 2, "next": null, "s": "b"}"#, r#"{"v": 2, "next": null, "s": "b"}"#, "b", "null"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
}

#[test]
fn test_generic_call_into_wider_union_keeps_the_value_736() {
    let prog = |k: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ range, for }} from "std/iter"
val pick = <T>(c: Boolean, a: T, b: T): T => if c then a else b
range(0, {k}).for(i =>
  val u: String | Null = pick(true, "u${{i}}", null)
  print(toString(u))
  val w: String | Int32 | Null = pick(true, "w${{i}}", null)
  print(toString(w))
  val x: String | Int32 | Null = pick(false, "x", 3)
  print(toString(x))
  val z: Int32 | Null = pick(true, 5, null)
  return print(toString(z))
)
"#
        )
    };
    assert_looped_program_sound(&prog, &["u0", "w0", "3", "5", "u1", "w1", "3", "5"], "generic_wider_union_736");
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_generics_1() {
    run_cases(&[
        // `<T>(a: T, b: T)`: a fresh literal after `a` is checked against the `T` that `a` fixed, so it adopts that
        // type instead of rebinding `T` to its own default (`String`, `Float64`, `Int32[]`).
        ("test_later_literal_argument_adopts_the_type_an_earlier_argument_bound", r####"import { print } from "std/io"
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
"####, &["3", "error", "error", "0.25", "251"]),
        // `Result<T, E>` is a union of two records: `E` binds from the failure arm of the argument, so the call result
        // is fully typed (`E` is `String`, not a free type variable).
        ("test_generic_union_param_binds_each_variant_from_a_tagged_union_argument", r####"import { print } from "std/io"

type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }

val mapOk = <T, U, E>(r: Result<T, E>, f: (T) => U): Result<U, E> =>
  return match r
    has { "type": "success", value } => { "type": "success", "value": f(value) }
    has { "type": "failure", error } => { "type": "failure", "error": error }

val id = <T>(x: T): T => x
val dbl = (n: Int32): Int32 => n * 2
val r: Result<Int32, String> = { "type": "failure", "error": "boom" }
val e: String | Null = id(mapOk(r, dbl)["error"])
print("${e}")
"####, &["boom"]),
        ("test_unary_negation_in_generic_function", r####"import { print } from "std/io"
import { toString } from "std/string"

val flip = (x: Number) => -x
print(toString(flip(4)))
print(toString(flip(1.5)))
"####, &["-4", "-1.5"]),
        ("test_is_generic_typevar_if_form", r####"import { print } from "std/io"
import { toString } from "std/string"

val genIfT = <T>(v: T | Null, d: T): T =>
  return if v is T then v else d

val run = (): Null =>
  print(toString(genIfT(42, -1)))
  print(toString(genIfT("yo", "x")))

run()
"####, &["42", "yo"]),
        // A multi-param alias `Pair<A, B>`: each param resolves independently at the use-site.
        ("test_generic_alias_multi_param", r####"import { print } from "std/io"
type Pair<A, B> = { "fst": A, "snd": B }
val p: Pair<Int32, String> = { "fst": 3, "snd": "hi" }
print("${p["fst"]} ${p["snd"]}")
"####, &["3 hi"]),
        // A generic `push`/`append` of a genuinely-`AnyVal` (dynamic) element into a CONCRETE flat-scalar
        // array monomorphizes DYNAMICALLY (`$AnyVal` → lin_push_dyn coerces the boxed element into the flat
        // slot at runtime), matching the non-generic `push` behaviour. Previously the concrete `push$UInt8`
        // monomorph received a raw boxed AnyVal pointer it box_value'd as a scalar (`zext ptr` codegen error).
        ("test_generic_push_json_element_into_flat_array", r####"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
val appendBytes = (buf: UInt8[], src: AnyVal, i: Int32): Null =>
  return if i < length(src) then
    push(buf, src[i])
    appendBytes(buf, src, i + 1)
val src: AnyVal = [10, 20, 30]
val buf: UInt8[] = []
appendBytes(buf, src, 0)
print(toString(buf))
"####, &["[10, 20, 30]"]),
        // The asymmetric counterpart of the omission rejection: a record with EXTRA fields (width
        // subtyping) MUST still flow through the generic call, and a COMPLETE record obviously must too.
        // This is the whole point of the fix — close omission WITHOUT breaking width-subtyping.
        ("test_generic_push_record_extras_and_complete_accepted", r####"import { print } from "std/io"
import { push } from "std/array"
type Token = { "kind": String, "text": String }
val toks: Token[] = []
// COMPLETE record: every required field present.
push(toks, { "kind": "lparen", "text": "(" })
// EXTRAS (width subtyping): more fields than the type requires.
push(toks, { "kind": "rparen", "text": ")", "line": 1 })
print(toks[0]["text"])
print(toks[1]["text"])
"####, &["(", ")"]),
        // ---------------------------------------------------------------------------
        // Phase 0: monomorphized generic functions (single-module `identity<T>`).
        // ---------------------------------------------------------------------------
        // The canonical Phase-0 slice: one generic `val` instantiated at several types in the same
        // module — Int32 (which must run native, see the IR-proof test below), String, and Bool — with
        // Int32 used TWICE to exercise specialization de-duplication. (Merged from the former
        // `int_and_string` + `three_types_and_reuse` tests; the second already subsumed the first.)
        ("test_generic_identity_int_string_and_reuse", r####"import { print } from "std/io"
import { toString } from "std/string"
val identity = <T>(x: T): T => x
print(toString(identity(5)))
print(toString(identity(42)))
print(identity("hello"))
print(toString(identity(true)))
"####, &["5", "42", "hello", "true"]),
        // Regression guard: a (non-generic) function passed directly as a callback argument and
        // applied inside the callee must keep working alongside the generic machinery.
        ("test_generic_higher_order_passed_directly_still_works", r####"import { print } from "std/io"
import { toString } from "std/string"
val applyTwice = (g: (Int32) => Int32, x: Int32): Int32 => g(g(x))
val inc = (n: Int32): Int32 => n + 1
print(toString(applyTwice(inc, 5)))
"####, &["7"]),
        // ── `Number` as a numerically-bounded generic parameter (ADR-008, reversed) ─────────────────────
        // `(x: Number)` is sugar for `<T: numeric>(x: T)`: the body type-checks (the bound permits
        // arithmetic), and monomorphization specializes per call-site family to native unboxed ops.
        // The canonical example: one `Number` parameter, called at Int32 AND Float64. Each call
        // monomorphizes to a native specialization (`isEven$Int32` srem, `isEven$Float64` frem).
        ("test_number_param_specializes_int_and_float", r####"import { print } from "std/io"
import { toString } from "std/string"
val isEven = (x: Number) => x % 2 == 0
print(toString(isEven(4)))
print(toString(isEven(3.0)))
print(toString(isEven(7)))
print(toString(isEven(8.0)))
"####, &["true", "false", "false", "true"]),
        // Two `Number` params; each CALL uses a single family. Distinct calls specialize independently
        // (`add$Int32_Int32`, `add$Float64_Float64`).
        ("test_number_multi_param_same_family_per_call", r####"import { print } from "std/io"
import { toString } from "std/string"
val add = (a: Number, b: Number) => a + b
print(toString(add(3, 4)))
print(toString(add(1.5, 2.5)))
"####, &["7", "4.0"]),
        // `Number` is also usable as a return-type annotation (its own fresh bounded var).
        ("test_number_return_type_annotation", r####"import { print } from "std/io"
import { toString } from "std/string"
val twice = (x: Number): Number => x + x
print(toString(twice(21)))
print(toString(twice(1.25)))
"####, &["42", "2.5"]),
        // `Number[]` direct numeric use also works: indexing and a reduce whose seed pins the family.
        ("test_number_nested_array_reduce_and_index", r####"import { print } from "std/io"
import { reduce } from "std/iter"
import { toString } from "std/string"
val sum = (xs: Number[]) => xs.reduce(0, (a, b) => a + b)
val firstTwo = (xs: Number[]) => xs[0] + xs[1]
print(toString(sum([10, 20, 30])))
print(toString(firstTwo([5, 6])))
"####, &["60", "11"]),
        // An AnyVal-int through a `Number` param USED IN ARITHMETIC (a Number-returning body, not just a
        // Bool predicate) must monomorphize to `triple$AnyVal` (param unboxed Int32, native `mul i32`),
        // box the scalar result back to the AnyVal the surrounding `toString` expects, and return the
        // RIGHT number. Both the direct `AnyVal` binding and the `config[...]` projection of 14 ⇒ 42.
        ("test_number_json_arg_arithmetic_returns_right_number", r####"import { print } from "std/io"
import { toString } from "std/string"
val triple = (x: Number) => x * 3
val direct: AnyVal = 14
val config: AnyVal = { "count": 14 }
print(toString(triple(direct)))
print(toString(triple(config["count"])))
"####, &["42", "42"]),
        // Selection considers the whole argument tuple, not just the first.
        ("test_overload_dispatches_on_all_arguments", r####"import { print } from "std/io"
val combine = (a: Int32, b: Int32): String => "ints:${a + b}"
val combine = (a: Int32, b: String): String => "mix:${a}${b}"
print(combine(1, 2))
print(combine(7, "x"))
"####, &["ints:3", "mix:7x"]),
        // A concrete overload beats a generic one that matched only by instantiation.
        ("test_overload_concrete_preferred_over_generic", r####"import { print } from "std/io"
val describe = <T>(x: T): String => "generic"
val describe = (x: Int32): String => "int"
print(describe(5))
print(describe("hi"))
"####, &["int", "generic"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_generics_2() {
    run_cases(&[
        // A generic function named where the context fixes the function type (an annotated array literal, the
        // branches of an annotated `if`, an annotated `val`, a call argument that is an array of them) is
        // instantiated at that type.
        ("test_generic_function_value_is_instantiated_at_the_annotated_context", r####"import { print } from "std/io"
import { toString } from "std/string"
import { filter } from "std/iter"
import { length } from "std/array"
val isE = <T>(x: T): Boolean =>
  return match x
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
"####, &["false", "true", "true", "true", "2"]),
        // A generic result whose type parameter is fixed only by a later use, by the enclosing return type, or not
        // needed at all builds and runs (so `check` must not reject it).
        ("test_generic_call_result_fixed_by_context_is_not_rejected", r####"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
val alloc = <T>(n: Int32): T[] => []
val g = (): Int32[] =>
  val a = alloc(3)
  return a
val h = (): Int32 =>
  val a = alloc(3)
  return length(a)
val b: Int32[] = alloc(2)
val outer = <U>(n: Int32): U[] =>
  val a = alloc(n)
  return a
val o: Int32[] = outer(2)
print(toString(g()))
print(toString(h()))
print(toString(b))
print(toString(o))
"####, &["[]", "0", "[]", "[]"]),
        // ADR-026 review regression: two same-module overloads of one generic, instantiated at the
        // SAME type args, must mint distinct specialization symbols (they used to collide and codegen
        // bound one overload's call to the other's body).
        ("test_same_named_generic_overloads_get_distinct_specializations", r####"import { print } from "std/io"
import { toString } from "std/string"
val pick = <T>(a: T[]): T => a[0]
val pick = <T>(a: T[], i: Int32): T => a[i]
val xs = [10, 20, 30]
print(toString(pick(xs) + pick(xs, 2)))
"####, &["40"]),
        // ---------------------------------------------------------------------------
        // Phase 3.5: hardening single-module generics (nested calls, aliasing, budget,
        // type-param hygiene, uninferrable type parameters).
        // ---------------------------------------------------------------------------
        // BUG 1: a generic function whose body calls ANOTHER generic must re-monomorphize the inner
        // call under the composed substitution. `wrap$Int32` must call the native `id$Int32`, not a
        // half-generic copy. Previously printed garbage.
        ("test_generic_nested_call_remonomorphized", r####"import { print } from "std/io"
import { toString } from "std/string"
val id = <T>(x: T): T => x
val wrap = <U>(y: U): U => id(y)
print(toString(wrap(42)))
"####, &["42"]),
        // ADR-008 (reversed) §AnyVal: an `AnyVal` value is ACCEPTED at a `Number` parameter — consistent
        // with the `AnyVal → Int32` scalar coercion gap (ADR-009), monomorphizing to the default `Int32`
        // family with an unchecked unbox. This was previously INCONSISTENT: a DIRECT `AnyVal`
        // (`val x: AnyVal = 42`, the bare `TypeVar(u32::MAX)` marker) was REJECTED while an `AnyVal`
        // PROJECTION (`config["count"]`, a fresh inference var) slipped past the bound guard and ran.
        // BOTH forms must now compile AND produce the SAME runtime answer (`isEven$AnyVal` unboxes the
        // AnyVal as Int32 and `srem`s — byte-identical specializations). 42 is even ⇒ `true` for both.
        ("test_number_json_arg_accepted_direct_and_projected_consistent", r####"import { print } from "std/io"
import { toString } from "std/string"
val isEven = (x: Number) => x % 2 == 0
val direct: AnyVal = 42
val config: AnyVal = { "count": 42 }
print(toString(isEven(direct)))
print(toString(isEven(config["count"])))
"####, &["true", "true"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_generics_3() {
    run_cases(&[
        // #412 review: (1) a variant with more than 8 String fields must project every field correctly
        // (`lin_map_get` results live in an 8-entry scratch ring, so fields must be consumed one by one);
        // (2) a whole-number JSON value (`3`, boxed as an integer) is a valid Float field.
        ("test_narrowing_anyval_to_a_sum_with_many_fields_and_whole_number_floats", r####"import { print } from "std/io"

type Wide = { "k": "wide", "a": String, "b": String, "c": String, "d": String, "e": String, "f": String, "g": String, "h": String, "i": String, "j": String }
type Price = { "k": "price", "p": Float64, "q": Float32 }
type S = Wide | Price
val w: AnyVal = { "k": "wide", "a": "A", "b": "B", "c": "C", "d": "D", "e": "E", "f": "F", "g": "G", "h": "H", "i": "I", "j": "J" }
val s: S = w
match s
  is Wide => print("${s["a"]}${s["b"]}${s["c"]}${s["d"]}${s["e"]}${s["f"]}${s["g"]}${s["h"]}${s["i"]}${s["j"]}")
  is Price => print("price")
val p: AnyVal = { "k": "price", "p": 3, "q": 2 }
val t: S = p
match t
  is Wide => print("wide")
  is Price => print("${t["p"]} ${t["q"]}")
"####, &["ABCDEFGHIJ", "3.0 2.0"]),
        // A multi-param GENERIC TAGGED UNION `Result<T, E>` consumed with match/has: substitution
        // applies inside every union variant, and field-presence narrowing discriminates them.
        ("test_generic_tagged_union_match_has", r####"import { print } from "std/io"
type Result<T, E> = { "value": T } | { "error": E }
val describe = (r: Result<Int32, String>): String =>
  return match r
    has { "value" } => "ok:${r["value"]}"
    has { "error" } => "err:${r["error"]}"
    else => "?"
val ok: Result<Int32, String> = { "value": 42 }
val bad: Result<Int32, String> = { "error": "boom" }
print(describe(ok))
print(describe(bad))
"####, &["ok:42", "err:boom"]),
        // Mixed numeric families in ONE call of a `Number`-returning function are SUPPORTED (ADR-008,
        // reversed): `add$Int32_Float64` is monomorphized and the arithmetic re-widens to the same
        // family the concrete `(a:Int32,b:Float64)` equivalent produces. `add(10, 2.5)` ⇒ Float64
        // `12.5`; `add(10, 2)` stays Int (both Int32); `add(1.5, 2.5)` is Float64. Native widening
        // (sitofp+fadd), no boxed `lin_tagged_arith` — see the monomorphize fix.
        ("test_number_mixed_family_in_one_call_widens", r####"import { print } from "std/io"
import { toString } from "std/string"
val add = (a: Number, b: Number) => a + b
print(toString(add(10, 2.5)))
print(toString(add(10, 2)))
print(toString(add(1.5, 2.5)))
print(toString(add(2.5, 10)))
"####, &["12.5", "12", "4.0", "12.5"]),
        // ---------------------------------------------------------------------------
        // Regression: generic inner-function LLVM symbol collision.
        // When a generic function's body contains a NAMED inner function (`val inner = () => …`), every
        // specialisation previously emitted the same LLVM symbol for `inner`. Codegen's
        // `get_function`/`add_function` name-dedup silently kept the first body for ALL
        // specialisations — so e.g. `pick$Int32` and `pick$String` both ran the first-minted closure
        // body, causing a misaligned-pointer deref (Int32 tag `0x7` dereferenced as a pointer).
        // Fix: `rename_inner_fns` in the worklist drain appends the spec's `$…` suffix to every inner
        // named function so each spec has distinct LLVM symbols.
        // ---------------------------------------------------------------------------
        // Repro from the original bug report: three specialisations of `pick` — two Int32 and one
        // String — each must run ITS OWN `inner` closure and return the correct first argument.
        ("test_generic_inner_named_fn_collision_basic", r####"import { print } from "std/io"
val pick = <T>(x: T, y: T): T =>
  val inner = () => x
  return inner()
val main = () =>
  print("int=${pick(7, 8)}")
  print("str=${pick("a", "b")}")
  print("int2=${pick(42, 43)}")
main()
"####, &["int=7", "str=a", "int2=42"]),
        // `val id: Function = (x) => x` must stay callable at several types (as before ADR-018).
        ("test_val_fn_annotation_function_alias_keeps_unannotated_literal_generic", r####"import { print } from "std/io"
val id: Function = (x) => x
print(id(1))
print(id("a"))
"####, &["1", "a"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_generics_4() {
    run_cases(&[
        // A user generic type alias `Box<T>` type-checks AND runs end-to-end: the param `T` is
        // bound while resolving the declaration body, so `Box<Int32>` substitutes correctly.
        ("test_generic_alias_single_param", r####"import { print } from "std/io"
type Box<T> = { "value": T }
val a: Box<Int32> = { "value": 5 }
print("${a["value"]}")
"####, &["5"]),
        // `minBy`/`maxBy`/`sortBy` over an OBJECT array still work as before (the genericization keeps the
        // heterogeneous `[key, item]` pair path sound — pairs built via the raw `lin_map` builtin on the
        // `T` ABI, the sorted result unpacked back into a `T[]` in the generic body).
        ("test_generic_keyed_array_fns_over_objects", r####"import { print } from "std/io"
import { toString } from "std/string"
import { sortBy, minBy, maxBy } from "std/array"
val people = [{ "name": "Bob", "age": 30 }, { "name": "Alice", "age": 25 }, { "name": "Cy", "age": 40 }]
val byName = people.sortBy(p => p["name"])
print(byName[0]["name"])
print(byName[2]["name"])
val youngest = people.minBy(p => p["age"])
print(toString(youngest["age"]))
val oldest = people.maxBy(p => p["age"])
print(toString(oldest["age"]))
"####, &["Alice", "Cy", "25", "40"]),
        // A generic `push` of a CONCRETE-OBJECT element into a record-typed array (`Field[]`) reads back
        // correctly. The element is materialized into a boxed LinObject for the tagged array (gap #2: a
        // sealed-projected struct must NOT be stored raw under TAG_OBJECT — it crashed at object.rs:195 /
        // a misaligned scalar deref). Covers both an exact-type item and a field-WIDENING item (UInt8 →
        // the Int32 field of Field).
        ("test_generic_push_concrete_object_element_reads_back", r####"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { map } from "std/iter"
type Field = { "tag": Int32, "bytes": Int32[] }
val out: Field[] = []
push(out, { "tag": 5, "bytes": [1, 2, 3] })
val b: UInt8[] = [7, 8]
push(out, { "tag": b[0], "bytes": b.map((x: UInt8): Int32 => x) })
print(toString(out[0]["tag"]))
print(toString(out[1]["tag"]))
print(toString(out[1]["bytes"]))
"####, &["5", "7", "[7, 8]"]),
        // BUG 2: a generic bound to another val (`val f = id`) then called indirectly must
        // monomorphize, not crash codegen. Previously panicked in boxing.rs.
        ("test_generic_aliased_then_called", r####"import { print } from "std/io"
import { toString } from "std/string"
val id = <T>(x: T): T => x
val f = id
print(toString(f(5)))
"####, &["5"]),
        // Regression: a generic fn whose only use of a type parameter is inside a generic UNION-typed
        // argument type-checked fine but FAILED at monomorphization ("cannot infer a concrete type for
        // the type parameter(s) ... 'isOk'"). The monomorphizer's `collect_subs` did not recurse into
        // `Type::Union` members, so `T`/`E` (appearing only inside union arms) were left unbound. The
        // generic-record control case worked because it recursed into object fields.
        ("test_generic_union_typed_arg_monomorphizes", r####"import { print } from "std/io"
import { toString } from "std/string"
type Res<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }
val isOk = <T, E>(r: Res<T, E>): Boolean =>
  return r["type"] == "success"
val r: Res<Int32, String> = { "type": "success", "value": 5 }
print(r.isOk().toString())
"####, &["true"]),
        ("test_overload_anyval_unambiguous_still_works", r####"import { print } from "std/io"
val g = (x: AnyVal): String => "dyn"
val g = (x: Int32): String => "int"
val h = (x: Int32): String => "h"
val viaDyn = (v: AnyVal): String => g(v)
val viaH = (v: AnyVal): String => h(v)
print(viaDyn(3))
print(g(3))
print(viaH(3))
"####, &["dyn", "int", "h"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_generics_5() {
    run_cases(&[
        // Nested application `Box<Box<Int32>>`: substitution recurses through the alias body.
        ("test_generic_alias_nested_application", r####"import { print } from "std/io"
type Box<T> = { "value": T }
val b: Box<Box<Int32>> = { "value": { "value": 7 } }
print("${b["value"]["value"]}")
"####, &["7"]),
        // The alias resolves to the underlying generic at EACH call site independently.
        ("test_generic_aliased_multiple_types", r####"import { print } from "std/io"
import { toString } from "std/string"
val id = <T>(x: T): T => x
val f = id
print(toString(f(7)))
print(f("hi"))
"####, &["7", "hi"]),
        // PERFORMANCE.md § Combinator inlining and fusion: stdlib `at`/`set`/`indexOf` carry generic `<T>(T[], …)` signatures. They must stay
        // representation-consistent and correct on both a flat concrete-scalar `Int32[]` and a tagged
        // `String[]`, including negative-index wrap and the in-place `set` round-trip.
        ("test_stdlib_generic_accessors_at_set_indexof", r####"import { print } from "std/io"
import { toString } from "std/string"
import { at, set, indexOf } from "std/array"
val a = [10, 20, 30]
print(toString(a.at(1)))
print(toString(a.at(-1)))
set(a, 0, 99)
print(toString(a.at(0)))
print(toString(a.indexOf(30)))
val s = ["x", "y", "z"]
print(s.at(-1))
print(toString(s.indexOf("y")))
"####, &["20", "30", "99", "2", "z", "1"]),
        // ---- Function overloading (ADR-014 / spec §14.6) ----
        // Overloads distinguished by parameter types; each call selects the right one.
        ("test_overload_resolves_by_param_types", r####"import { print } from "std/io"
import { toString } from "std/string"
type Circle = { "radius": Float64 }
type Rect = { "width": Float64, "height": Float64 }
val area = (c: Circle): Float64 => 3.14159 * c["radius"] * c["radius"]
val area = (r: Rect): Float64 => r["width"] * r["height"]
val c: Circle = { "radius": 2.0 }
val r: Rect = { "width": 3.0, "height": 4.0 }
print(toString(area(c)))
print(toString(area(r)))
"####, &["12.56636", "12.0"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_generics_6() {
    run_cases(&[
        // A bare integer-LITERAL item adopts the array's element WIDTH (the literal-width inference fix):
        // `b.append(3)` on a `UInt8[]` stays `UInt8[]` (not `Int32[]`), preserving the flat representation.
        ("test_generic_append_literal_width_adopts_element_type", r####"import { print } from "std/io"
import { toString } from "std/string"
import { append, prepend } from "std/array"
val b: UInt8[] = [10, 20]
val r: UInt8[] = b.append(30)
print(toString(r[2]))
val p: UInt8[] = b.prepend(5)
print(toString(p[0]))
"####, &["30", "5"]),
        // Type-param hygiene: a generic param `<T>` must not leak past the function body and clobber
        // an outer `type T = Int32` alias. `use: T` must still resolve to Int32 after `id`.
        ("test_generic_type_param_hygiene_outer_alias_survives", r####"import { print } from "std/io"
import { toString } from "std/string"
type T = Int32
val id = <T>(x: T): T => x
val use: T = 7
print(toString(id(3)))
print(toString(use))
"####, &["3", "7"]),
        // Nested `Number` (ADR-008, reversed, bug #4): `Number[]` and a `Number` callback over it.
        // `resolve_type_with_number_in` recurses into the Array element; the callback's `Number` param
        // reuses the receiver element's bounded var (so its family is pinned by the argument) and its
        // body type is surfaced as the lambda return, letting the outer call infer. `f([1,2,3])` ⇒
        // element Int32 (native `mul i32` loop); `f([1.5,2.5])` ⇒ Float64.
        ("test_number_nested_array_map_specializes", r####"import { print } from "std/io"
import { map } from "std/iter"
import { toString } from "std/string"
val f = (xs: Number[]) => xs.map((v: Number) => v * 2)
print(toString(f([1, 2, 3])))
print(toString(f([1.5, 2.5])))
"####, &["[2, 4, 6]", "[3.0, 5.0]"]),
        // #505 review (ADR-021): a record literal is exact for overload selection too, so `g({})` picks
        // the record overload (it was "no matching overload").
        ("test_overloaded_call_accepts_a_literal_omitting_an_optional_field", r####"import { print } from "std/io"
import { toString } from "std/string"
val g = (o: { "a": Int32 | Null }): Int32 => o["a"] ?? 9
val g = (o: Int32): Int32 => o
print(toString(g({})))
print(toString(g({ "a": 3 })))
print(toString(g(4)))
"####, &["9", "3", "4"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_generics_7() {
    run_cases(&[
        // Literal tags survive generic substitution in BOTH orderings of the type params.
        ("test_literal_type_survives_generic_substitution", r####"import { print } from "std/io"
import { toString } from "std/string"
type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }
val a: Result<Int32, String> = { "type": "success", "value": 42 }
val b: Result<String, Int32> = { "type": "failure", "error": 7 }
val showA = (r: Result<Int32, String>): String =>
  return match r
    has { "type": "success", value } => "A ok ${toString(value)}"
    has { "type": "failure", error } => "A err ${error}"
    else => "?"
val showB = (r: Result<String, Int32>): String =>
  return match r
    has { "type": "success", value } => "B ok ${value}"
    has { "type": "failure", error } => "B err ${toString(error)}"
    else => "?"
print(showA(a))
print(showB(b))
"####, &["A ok 42", "B err 7"]),
        // A generic (or an alias of one) handed to a parameter with a CONCRETE function type is
        // instantiated at that use site (ADR-017); it used to be the "first-class value" diagnostic.
        // The diagnostic remains for an expected type that is not concrete (see
        // `test_generic_function_value_with_no_concrete_expected_type_is_a_clear_error`).
        ("test_generic_alias_passed_to_a_concrete_function_param_is_instantiated", r####"import { print } from "std/io"
import { toString } from "std/string"
val id = <T>(x: T): T => x
val f = id
val apply = (g: (Int32) => Int32, x: Int32): Int32 => g(x)
print(toString(apply(f, 5)))
"####, &["5"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_generics_8() {
    run_cases(&[
        // An overload with a default parameter is a candidate at every arity its default permits.
        ("test_overload_with_default_parameter", r####"import { print } from "std/io"
val g = (a: Int32, b: Int32 = 10): String => "int:${a + b}"
val g = (a: String): String => "str:${a}"
print(g(5))
print(g(5, 2))
print(g("hi"))
"####, &["int:15", "int:7", "str:hi"]),
        // Regression: a generic andThen that returns f(value) (a sum-eligible union) through a
        // boxed-ABI Function call must NOT release the SumNode in the wrapper. The reverted fix
        // db634a79 added a lin_sumnode_release in boxed_abi_wrapper_full after materializing,
        // which freed the SumNode while the caller still owned it → UAF → garbage value (e.g.
        // out["value"] printed as "49" instead of "5").
        // Fix: the wrapper is unchanged (no release added there). Only the Push store-site was
        // fixed in intrinsics.rs.
        ("test_sumunion_generic_and_then_direct_return", r####"import { print } from "std/io"
type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }
val ok = <T, E>(v: T): Result<T, E> => { "type": "success", "value": v }
val err = <T, E>(e: E): Result<T, E> => { "type": "failure", "error": e }
val andThen = <T, U, E>(r: Result<T, E>, f: (T) => Result<U, E>): Result<U, E> =>
  return match r
    has { "type": "success", value } => f(value)
    has { "type": "failure", error } => err(error)
val checkPos = (n: Int32): Result<Int32, String> => if n > 0 then ok(n) else err("neg")
val out: Result<Int32, String> = andThen(ok(5), checkPos)
print(out["type"])
print(out["value"])
"####, &["success", "5"]),
        // #195: `X | Null` passed to a `T | Null` parameter binds `T = X` (the shared `Null` cancels).
        ("test_generic_nullable_param_binds_inner_type", r####"import { print } from "std/io"
type P = { "x": Int32 }

val mapOpt = <T, U>(x: T | Null, f: (T) => U): U | Null =>
  return match x
    is Null => null
    else => f(x)

print(mapOpt(3, n => n + 1))
val nn: Int32 | Null = null
print(mapOpt(nn, n => n + 1))
val pn: P | Null = { "x": 5 }
print(mapOpt(pn, p => p["x"] * 2))
"####, &["4", "null", "10"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_generics_9() {
    run_cases(&[
        // ADR-014: incomparable UInt64 vs Int64 overloads — an unsigned arg prefers the unsigned
        // overload, a signed/computed one the signed overload, via the numeric-conversion tie-break.
        ("test_overload_numeric_signedness_tiebreak", r####"import { print } from "std/io"
val f = (v: UInt64): String => "u64"
val f = (v: Int64): String => "i64"
val a: UInt16 = 5
val b: Int32 = 7
val c: UInt64 = 9
val d: Int64 = 11
print(f(a))
print(f(b))
print(f(c))
print(f(d))
"####, &["u64", "i64", "u64", "i64"]),
        // Issue #174: an integral JSON number decoded into a Float64/Float32 record field, array
        // element or nullable must be stored as a float, not keep its integer representation.
        ("test_fromjson_float_targets_convert_integral_json_numbers", r####"import { print } from "std/io"
import { fromJson } from "std/json"

type Item = { "id": Int32, "price": Float64 }
type Box = { "items": Item[] }
type FA = Float64[]
type F32 = Float32[]
type NF = { "x": Float64 | Null, "y": Float32 | Null }
type NA = (Float64 | Null)[]
type Wide = { "w": Float32, "xs": Float64[] }
type I = { "n": Int32 }

val r = Item.fromJson({ "id": 1, "price": 3 })
match r
  is Error => print("ERR")
  is Item =>
    print(r["price"])
    print(r["price"] + 0.5)
    print(r)

val rb = Box.fromJson({ "items": [{ "id": 1, "price": 3 }, { "id": 2, "price": 4 }] })
match rb
  is Error => print("ERR")
  is Box => print(rb["items"][1]["price"] + 0.5)

val ra = FA.fromJson([1, 2])
match ra
  is Error => print("ERR")
  is FA =>
    print(ra[0] + 0.5)
    print(ra[1] + 0.5)

val r32 = F32.fromJson([1, 2])
match r32
  is Error => print("ERR")
  is F32 => print(r32[1] + 0.5)

val rn = NF.fromJson({ "x": 4, "y": 5 })
match rn
  is Error => print("ERR")
  is NF =>
    val xv = rn["x"]
    match xv
      is Float64 => print(xv + 0.25)
      is Null => print("null")
    val yv = rn["y"]
    match yv
      is Float32 => print(yv + 0.5)
      is Null => print("null")

val rna = NA.fromJson([1, null, 3])
match rna
  is Error => print("ERR")
  is NA =>
    val e0 = rna[0]
    match e0
      is Float64 => print(e0 + 0.5)
      is Null => print("null")
    val e2 = rna[2]
    match e2
      is Float64 => print(e2 + 0.5)
      is Null => print("null")

val rw = Wide.fromJson({ "w": 2, "xs": [1, 2] })
match rw
  is Error => print("ERR")
  is Wide =>
    print(rw["w"] + 0.5)
    print(rw["xs"][1] + 0.5)

val ri = I.fromJson({ "n": 4.0 })
match ri
  is Error => print("ERR")
  is I => print(ri["n"] + 1)
"####, &["3.0", "3.5", "{\"id\": 1, \"price\": 3.0}", "4.5", "1.5", "2.5", "2.5", "4.25", "5.5", "1.5", "3.5", "2.5", "2.5", "5"]),
    ]);
}

// #535: an annotated binding of a generic function value instantiates inside nested function bodies
// and lambdas, as it does at top level.
#[test]
fn test_annotated_generic_function_value_binding_inside_function_bodies() {
    let src = r##"import { print } from "std/io"
import { isError, isNull } from "std/object"
val viaVal = (f: (Int32) => Boolean): Boolean =>
  val p: (Int32) => Boolean = isError
  return p(1)
val viaArray = (n: Int32): Boolean =>
  val ps: ((Int32 | Null) => Boolean)[] = [isNull, isError]
  return ps[0](n)
val viaIf = (c: Boolean): Boolean =>
  val p: (Int32 | Null) => Boolean = if c then isNull else isError
  return p(null)
val viaVar = (n: Int32): Boolean =>
  var p: (Int32) => Boolean = isError
  p = isNull
  return p(n)
print(viaVal(isNull))
print(viaArray(3))
print(viaIf(true))
print(viaIf(false))
print(viaVar(3))
"##;
    let expected = vec!["false", "false", "true", "false", "false"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// #535: an unanchored generic function value has no concrete type to instantiate at, so `lin check` rejects
// it (imported generics included) with a hint to annotate, instead of only `lin build` failing.
#[test]
fn test_unanchored_imported_generic_function_value_is_rejected_by_check() {
    for body in ["val ps = [isNull, isError]", "val q = if c then isError else isNull"] {
        let err = run_expect_err(&format!(
            "import {{ print }} from \"std/io\"\nimport {{ isError, isNull }} from \"std/object\"\nval c = true\n{body}\nprint(\"x\")\n"
        ));
        assert!(err.contains("where its type parameters are not determined"), "{body}: {err}");
        assert!(err.contains("(AnyVal) => Boolean"), "{err}");
    }
}

// A tail call to another specialisation of the same generic (or another overload of the name) is a call of
// another function, not a jump to the start of the current one (#1180).
#[test]
fn test_a_tail_call_to_another_specialisation_calls_it() {
    let lib = r#"export val pick = <A, B>(a: A, b: B, n: Int32): Boolean => if n == 0 then a == 1 else pick(b, a, n - 1)
"#;
    let src = r#"import { print } from "std/io"
import { pick } from "./{LIB}"
type P = { "n": Int32 }
val own = <A, B>(a: A, b: B, n: Int32): Boolean => if n == 0 then a == 1 else own(b, a, n - 1)
val show = <A, B>(a: A, b: B, n: Int32): String => if n == 0 then "${a} ${b}" else show(b, a, n - 1)
val turn = <A, B, C>(a: A, b: B, c: C, n: Int32): String => if n == 0 then "${a} ${b} ${c}" else turn(b, c, a, n - 1)
val tree = <A, B>(a: A, b: B, n: Int32): String => if n < 2 then "${a}" else "${tree(b, a, n - 1)}${tree(b, a, n - 2)}"
val outer = (): String =>
  val inner = <A, B>(a: A, b: B, n: Int32): String => if n == 0 then "${a} ${b}" else inner(b, a, n - 1)
  return "${inner(1, 2.5, 3)} | ${inner("s", 1, 3)}"
val name = (x: Int32): String => "int ${x}"
val name = (x: String): String => if x == "" then "empty" else name(1)
val p: P = { "n": 7 }
print("${pick(1, 2.5, 3)} ${pick(1, 2.5, 4)} ${own(1, 2.5, 3)} ${own(1, 2.5, 4)}")
print(show(1, 2.5, 3))
print(show("s", 1, 2001))
print(show(p, [1, 2], 5))
print(show([p], "x", 2))
print(turn(1, "two", [3], 4))
print(tree(1, "b", 4))
print(outer())
print(name("go"))
"#;
    let want = [
        "false true false true",
        "2.5 1",
        "1 s",
        r#"[1, 2] {"n": 7}"#,
        r#"[{"n": 7}] x"#,
        "two [3] 1",
        "bb111",
        "2.5 1 | 1 s",
        "int 1",
    ];
    if let Some(out) = run_asan_case_lib(src, Some(lib), false, false) {
        assert_eq!(out, want);
    }
    if let Some(out) = run_asan_case_lib(src, Some(lib), true, true) {
        assert_eq!(out, want);
    }
}

// A tail call that keeps the type arguments is still a loop: it runs in constant stack.
#[test]
fn test_a_generic_tail_call_at_the_same_type_arguments_is_a_loop() {
    let out = run(r#"import { print } from "std/io"
val count = <A, B>(a: A, b: B, n: Int32): A => if n == 0 then a else count(a, b, n - 1)
print(count(1, "s", 20000000))
print(count("s", 1.5, 20000000))
"#);
    assert_eq!(out, ["1", "s"]);
}

// #1205: `is T` in a generic function tests, and converts, as `is` of the type written out.
#[test]
fn test_is_a_type_parameter_tests_the_type_it_is_instantiated_at() {
    let out = run(r#"
import { print } from "std/io"
type R = { "x": Int32, "k": String }
type O = { "y": Boolean }
type Z = R | O
type N = { "v": Int32, "next": N | Null }
val test = <T>(v: AnyVal, d: T): String => if v is T then "yes" else "no"
val arm = <T>(v: AnyVal, d: T): String =>
  return match v
    is T => "yes"
    else => "no"
val negated = <T>(v: AnyVal, d: T): String => if !(v is T) then "no" else "yes"
val items = <T>(v: AnyVal, d: T): String => if v is T[] then "yes" else "no"
val entries = <T>(v: AnyVal, d: T): String => if v is { String: T } then "yes" else "no"
val say = <T>(v: AnyVal, d: T): String => "${test(v, d)} ${arm(v, d)} ${negated(v, d)}"

val r: R = { "x": 9, "k": "d" }
val good: AnyVal = { "x": 1, "k": "a" }
val missing: AnyVal = { "zz": 1 }
val badField: AnyVal = { "x": "no", "k": "a" }
val o: O = { "y": true }
print("${say(good, r)} | ${say(missing, r)} | ${say(badField, r)} | ${say(o, r)} | ${say("s", r)}")
val z: Z = r
print("${say(o, z)} | ${say(missing, z)}")
val nz: R | Null = r
print("${say(null, nz)} | ${say(missing, nz)}")
val t: [R, Int32] = [r, 1]
val badTuple: AnyVal = [{ "zz": 1 }, 1]
print("${say(t, t)} | ${say(badTuple, t)}")
val map: { String: R } = { "q": r }
print("${say(map, map)} | ${say({ "q": missing }, map)}")
print("${items([good], r)} ${items([missing], r)} ${entries({ "q": good }, r)} ${entries({ "q": missing }, r)}")
val n: N = { "v": 1, "next": null }
val badNext: AnyVal = { "v": 1, "next": { "v": "two", "next": null } }
print("${say({ "v": 1, "next": { "v": 2, "next": null } }, n)} | ${say(badNext, n)}")
"#);
    assert_eq!(
        out,
        [
            "yes yes yes | no no no | no no no | no no no | no no no",
            "yes yes yes | no no no",
            "yes yes yes | no no no",
            "yes yes yes | no no no",
            "yes yes yes | no no no",
            "yes no yes no",
            "yes yes yes | no no no",
        ]
    );
}

#[test]
fn test_a_value_an_is_test_proves_to_be_a_type_parameter_is_converted_to_it() {
    let out = run(r#"
import { print } from "std/io"
type R = { "x": Int32, "k": String }
type W = { "x": Int32, "k": String | Null }
val early = <T>(v: AnyVal, d: T): T | Int32 =>
  if v is T then return v
  return 0
val value = <T>(v: AnyVal, d: T): T | Null => if v is T then v else null
val annotated = <T>(v: AnyVal, d: T): T | Int32 =>
  if v is T then
    val got: T = v
    return got
  return 0
val w: W = { "x": 1, "k": "a" }
val l: W[] = [w]
val r: R = { "x": 0, "k": "d" }
val rs: R[] = [r]
val a: R | Int32 = early(w, r)
val b: R | Null = value(w, r)
val c: R | Int32 = annotated(w, r)
val e: R[] | Int32 = early(l, rs)
w["k"] = null
print("${a} ${b} ${c} ${e}")
"#);
    assert_eq!(out, [r#"{"x": 1, "k": "a"} {"x": 1, "k": "a"} {"x": 1, "k": "a"} [{"x": 1, "k": "a"}]"#]);
}

// #1209: an `AnyVal`, or a list or map of them, met with a type parameter is checked.
#[test]
fn test_an_anyval_taken_as_a_type_parameter_is_checked() {
    let program = |body: &str, value: &str| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ push }} from "std/array"
type R = {{ "x": Int32, "k": String }}
val dflt: R = {{ "x": 0, "k": "d" }}
val value: AnyVal = {value}
{body}
print(f(value, dflt))
"#
        )
    };
    let bodies = [
        "val f = <T>(v: AnyVal, d: T): T => v",
        "val f = <T>(v: AnyVal, d: T): T =>\n  var u: T = d\n  u = v\n  return u",
        "val f = <T>(v: AnyVal, d: T): T | Null => v",
        "val g = <U>(a: U, b: U): U => b\nval f = <T>(v: AnyVal, d: T): T => g(d, v)",
        "val f = <T>(v: AnyVal, d: T): T =>\n  val a: T[] = []\n  a.push(v)\n  return a[0]",
        "val f = <T>(v: AnyVal, d: T): T =>\n  val m: { String: T } = {}\n  m[\"z\"] = v\n  val r = m[\"z\"]\n  return if r is Null then d else r",
        "val f = <T>(v: AnyVal, d: T): T =>\n  val g = (): T => v\n  return g()",
    ];
    for body in bodies {
        assert_eq!(run(&program(body, r#"{ "x": 1, "k": "a" }"#)), [r#"{"x": 1, "k": "a"}"#], "{body}");
        let err = run_expecting_fault(&program(body, r#"{ "zz": 1 }"#));
        assert!(err.contains("an AnyVal value used as"), "{body}: {err}");
    }
    let containers = [
        ("val f = <T>(v: AnyVal, d: T): T[] =>\n  val l: AnyVal[] = [v]\n  return l", r#"[{"x": 1, "k": "a"}]"#),
        ("val f = <T>(v: AnyVal, d: T): { String: T } =>\n  val m: { String: AnyVal } = { \"q\": v }\n  return m", r#"{"q": {"x": 1, "k": "a"}}"#),
        ("val take = <U>(a: U[], b: U): U[] => a\nval f = <T>(v: AnyVal, d: T): T[] =>\n  val l: AnyVal[] = [v]\n  return take(l, d)", r#"[{"x": 1, "k": "a"}]"#),
    ];
    for (body, expected) in containers {
        assert_eq!(run(&program(body, r#"{ "x": 1, "k": "a" }"#)), [expected], "{body}");
        let err = run_expecting_fault(&program(body, r#"{ "zz": 1 }"#));
        assert!(err.contains("an AnyVal value used as"), "{body}: {err}");
    }
}

#[test]
fn test_an_anyval_taken_as_a_type_parameter_is_checked_all_the_way_down() {
    // (the type `T` is bound to, its default, a value that fits, one that does not)
    let cases = [
        ("{ String: Int32 }", r#"{ "z": 0 }"#, r#"{ "a": 1 }"#, r#"{ "a": "k" }"#),
        ("{ String: Float32 }", r#"{ "z": 0 }"#, r#"{ "a": 1 }"#, r#"{ "a": null }"#),
        ("{ String: UInt8 }", r#"{ "z": 0 }"#, r#"{ "a": 1 }"#, r#"{ "a": true }"#),
        ("{ String: Boolean }", r#"{ "z": false }"#, r#"{ "a": true }"#, r#"{ "a": 1 }"#),
        ("{ String: { String: Int32 } }", r#"{ "z": { "y": 0 } }"#, r#"{ "a": { "b": 1 } }"#, r#"{ "a": { "b": "k" } }"#),
        ("{ String: Int32[] }", r#"{ "z": [0] }"#, r#"{ "a": [1] }"#, r#"{ "a": ["k"] }"#),
        ("[Int32, String]", r#"[0, "d"]"#, r#"[1, "a"]"#, "[1, 2]"),
        ("Int32[] | { String: Int32 }", r#"{ "z": 0 }"#, r#"{ "a": 1 }"#, r#"{ "a": "k" }"#),
        ("{ String: Int32 } | Null", r#"{ "z": 0 }"#, r#"{ "a": 1 }"#, r#"{ "a": "k" }"#),
    ];
    for (ty, default, good, bad) in cases {
        for name in [ty, "A"] {
            let program = |value: &str| {
                format!(
                    r#"
import {{ print }} from "std/io"
type A = {ty}
val dflt: {name} = {default}
val value: AnyVal = {value}
val direct = <T>(v: AnyVal, d: T): T => v
val inMap = <T>(v: {{ String: AnyVal }}, d: T): {{ String: T }} =>
  val u: {{ String: T }} = v
  return u
print("${{direct(value, dflt)}}")
val held: {{ String: AnyVal }} = {{ "h": value }}
print("${{inMap(held, dflt)}}")
"#
                )
            };
            assert_eq!(run(&program(good)).len(), 2, "{name}: {ty}");
            let err = run_expecting_fault(&program(bad));
            assert!(err.contains("an AnyVal value used as"), "{name}: {ty}: {err}");
        }
    }
}

// An integer-keyed map checks its keys.
#[test]
fn test_an_anyval_taken_as_an_int_keyed_type_parameter_is_checked() {
    let err = run_expecting_fault(
        r#"
import { print } from "std/io"
val dflt: { Int32: String } = {}
val value: AnyVal = { "a": "b" }
val f = <T>(v: AnyVal, d: T): T => v
print("${f(value, dflt)}")
"#,
    );
    assert!(err.contains("an AnyVal value used as"), "{err}");
}

// A type parameter bound to a literal type keeps it where the body tests or converts a value,
// although the specialisation holds its values as `String` / `Int32`.
#[test]
fn test_a_type_parameter_bound_to_a_literal_type_tests_and_converts_to_it() {
    let lib = r#"
export val inner = <T>(v: AnyVal, d: T): String => if v is T then "y" else "n"
export val outer = <T>(v: AnyVal, d: T): String => inner(v, d)
export val keep = <T>(v: AnyVal, d: T): T =>
  val u: T = v
  return u
"#;
    let src = r#"
import { print } from "std/io"
import { map } from "std/iter"
import { inner, outer, keep } from "./{LIB}"
type S = "on" | "off"
type R = { "s": S, "n": 0 | 1 }
val mid = <T>(v: AnyVal, d: T): String => outer(v, d)
val arr = <T>(v: AnyVal, d: T[]): String => if v is T[] then "y" else "n"
val dict = <T>(v: AnyVal, d: T): String => if v is { String: T } then "y" else "n"
val arm = <T>(v: AnyVal, d: T): String => match v
  is T => "y"
  else => "n"
val lam = <T>(vs: AnyVal[], d: T): String[] => vs.map(v => if v is T then "y" else "n")
val run = (bad: AnyVal, good: AnyVal, s: S, i: 0 | 1, r: R): Null =>
  print("${mid(bad, s)} ${mid(good, s)} ${mid(5, i)} ${mid(1, i)}")
  print("${arr([bad], [s])} ${arr([good], [s])} ${dict({ "k": bad }, s)} ${dict({ "k": good }, s)}")
  print("${arm(bad, s)} ${arm(good, s)} ${lam([bad, good], s)}")
  print("${inner({ "s": "x", "n": 0 }, r)} ${inner({ "s": "on", "n": 7 }, r)} ${inner({ "s": "off", "n": 1 }, r)}")
  print("${inner(bad, "plain")} ${keep(good, s)} ${keep(1, i)}")
val on: S = "on"
val zero: 0 | 1 = 0
val rec: R = { "s": "on", "n": 0 }
run("x", "off", on, zero, rec)
"#;
    let want = ["n y n y", "n y n y", r#"n y ["n", "y"]"#, "n n y", "y off 1"];
    if let Some(out) = run_asan_case_lib(src, Some(lib), false, false) {
        assert_eq!(out, want);
    }
    if let Some(out) = run_asan_case_lib(src, Some(lib), true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_an_anyval_taken_as_a_literal_type_parameter_is_checked() {
    let program = |body: &str| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ push }} from "std/array"
type S = "on" | "off"
val direct = <T>(v: AnyVal, d: T): T => v
val element = <T>(x: T, v: AnyVal): T[] =>
  val xs: T[] = [x]
  xs.push(v)
  return xs
val write = <T>(x: T, v: AnyVal): T[] =>
  val xs: T[] = [x]
  xs[0] = v
  return xs
val run = (raw: AnyVal, s: S, i: 0 | 1): Null =>
  {body}
val on: S = "on"
val zero: 0 | 1 = 0
run("x", on, zero)
"#
        )
    };
    for body in [
        "print(direct(raw, s))",
        "print(direct(5, i))",
        "print(element(s, raw))",
        "print(write(s, raw))",
        "val f: (AnyVal, S) => S = direct\n  print(f(raw, s))",
        "val f: (AnyVal, S) => S = if true then direct else direct\n  print(f(raw, s))",
        "val fs: ((AnyVal, S) => S)[] = [direct]\n  print(fs[0](raw, s))",
        "val h = (f: (AnyVal, S) => S): S => f(raw, s)\n  print(h(direct))",
    ] {
        let err = run_expecting_fault(&program(body));
        assert!(err.contains("an AnyVal value used as"), "{body}: {err}");
    }
}
