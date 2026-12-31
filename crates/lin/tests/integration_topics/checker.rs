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
        ("read in a for callback", "async(() =>\n  range(0, 3).for(j =>\n    val keep = [items, items]\n    null\n  )\n  return 1\n)"),
        ("read in a map callback", "async(() => range(0, 3).map(j => items))"),
        ("assigned in a nested lambda", "async(() =>\n  range(0, 3).for(j =>\n    items = [\"x\"]\n    null\n  )\n  return 1\n)"),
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
  return n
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

// Regression for stack-allocated non-escaping `var` cells (escape::analyze_cells). A `var`
// accumulator mutated inside a `range().for()` callback is a heap cell PROVEN non-escaping (it has
// a scope-exit FreeCell and its pointer is never captured by a surviving closure), so the pass
// lowers it to an entry-block alloca. This pins that the stack path computes the SAME sum as the
// heap path. The SECOND half exercises the ESCAPING case in the SAME program: a `makeCounter`
// factory whose `var count` IS captured by a returned closure that outlives the frame MUST stay
// heap (the direct-use scan sees the MakeClosure capture and refuses the stack alloca). Two
// independent counters must not share state — a use-after-return or aliased stack cell would
// corrupt one of them.
#[test]
fn test_var_cell_stack_accumulator_and_escaping_counter() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

// Non-escaping accumulator -> stack alloca path.
val sumRange = (n: Int32) =>
  var sum = 0
  range(0, n).for(i =>
    sum = sum + i
  )
  return sum

// Escaping captured var -> must stay heap.
val makeCounter = () =>
  var count = 0
  return () =>
    count = count + 1
    return count

print(toString(sumRange(1000)))
val c = makeCounter()
val d = makeCounter()
print(toString(c()))
print(toString(c()))
print(toString(d()))
print(toString(c()))
"#);
    // sum 0..999 = 499500; c counts 1,2,_,3 ; d counts independently 1.
    assert_eq!(output, vec!["499500", "1", "2", "1", "3"]);
}

// Regression (scalar variant): a non-owning (Int32) plain-SSA `var` reassigned only in the THEN
// branch and read after the join must merge correctly via the join phi (no heap cell involved).
#[test]
fn test_local_int_var_reassigned_in_if_read_after_join() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val f = (c: Boolean): Int32 =>
  var n = 1
  if c then
    n = 42
  return n
print(toString(f(true)))
print(toString(f(false)))
"#);
    assert_eq!(output, vec!["42", "1"]);
}

// Regression: nested loops where the outer `.for` body mutates a top-level var by calling a
// helper that itself runs a `.for` over an inner mutable var.
#[test]
fn test_nested_loops_with_var_accumulators() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

val work = (n: Int32): Int32 =>
  var s = 0
  range(0, n).for(i => s = s + i)
  return s

var total = 0
range(0, 5).for(i => total = total + work(10))
print(toString(total))
"#);
    // work(10) = 0+1+..+9 = 45; summed 5 times = 225.
    assert_eq!(output, vec!["225"]);
}

#[test]
fn test_if_old_syntax_error() {
    let err = run_expect_err(r#"val x = if true
  then "yes"
  else "no"
"#);
    assert!(err.contains("same line"), "got: {}", err);
}

#[test]
fn test_division_by_zero_error() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"

val x = 10 / 0
print(toString(x))
"#);
    assert!(err.contains("division") || err.contains("zero"), "got: {}", err);
}

#[test]
fn test_assignment_as_expression() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

var count = 0
val result = count = count + 1
print(toString(result))
print(toString(count))
"#);
    assert_eq!(output, vec!["1", "1"]);
}

#[test]
fn test_non_exhaustive_match_error() {
    let err = run_expect_err(r#"import { print } from "std/io"

val x = 42
val y = match x
  is String => "string"
print(y)
"#);
    assert!(err.contains("non-exhaustive") || err.contains("match"), "got: {}", err);
}

#[test]
fn test_logical_not_non_bool_error() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"

val x = !5
print(toString(x))
"#);
    assert!(
        err.contains("logical operator !") || err.contains("boolean operand"),
        "got: {}",
        err
    );
}

/// A non-exhaustive match on an integer-literal union emits a compile-time error listing
/// the uncovered cases.
#[test]
fn test_int_lit_type_non_exhaustive_match_is_error() {
    let err = run_expect_err(r#"type DaysOfWeek = 0 | 1 | 2 | 3 | 4 | 5 | 6
val dayName = (d: DaysOfWeek): String =>
  return match d
    is 0 => "Sunday"
    is 1 => "Monday"
"#);
    assert!(
        err.contains("non-exhaustive") && err.contains("2"),
        "expected non-exhaustive match error, got: {err}"
    );
}

#[test]
fn test_compound_base_narrowing_invalidated_by_key_reassignment() {
    // Soundness: reassigning the KEY variable after the null-test means `o["a"][k]` may denote a
    // different slot, so the narrowing must be dropped and the re-read re-widened to `T | Null`.
    // (`place_path_mentions` finds `k` as an identifier key in the path.)
    let err = run_expect_err(r#"type Inner = { String: Int32 }
type Outer = { "a": Inner }
val f = (o: Outer): Int32 =>
  var k = "x"
  return if o["a"][k] != null then
    k = "y"
    o["a"][k]
  else
    0
"#);
    assert!(
        err.contains("Int32 | Null"),
        "expected re-widened `Int32 | Null` after key reassignment, got:\n{err}"
    );
}

#[test]
fn test_compound_base_narrowing_invalidated_by_write_through_root() {
    // Soundness: a write through the same root (`o["a"][j] = …`) may alias the narrowed slot
    // (`o["a"]["x"]`), so the narrowing rooted at `o` is conservatively cleared and the sibling
    // re-read re-widens to `T | Null`.
    let err = run_expect_err(r#"type Inner = { String: Int32 }
type Outer = { "a": Inner }
val f = (o: Outer, j: String): Int32 =>
  return if o["a"]["x"] != null then
    o["a"][j] = 5
    o["a"]["x"]
  else
    0
"#);
    assert!(
        err.contains("Int32 | Null"),
        "expected re-widened `Int32 | Null` after write through the root, got:\n{err}"
    );
}

#[test]
fn test_assign_narrowing_invalidated_by_key_reassignment() {
    // Soundness: reassigning the KEY variable after the assignment means `m[k]` may denote a
    // different slot, so the narrowing is dropped and the re-read re-widens to `String[] | Null`.
    let err = run_expect_err(r#"import { push } from "std/array"
val f = (m: { String: String[] }, otherKey: String) =>
  var k: String = "a"
  m[k] = m[k] ?? []
  k = otherKey
  return m[k].push("x")
"#);
    assert!(
        err.contains("String[] | Null"),
        "expected re-widened `String[] | Null` after key reassignment, got:\n{err}"
    );
}

#[test]
fn test_assign_narrowing_invalidated_by_nested_key_root_reassignment() {
    // Soundness: the nested key path `row["id"]` mentions `row`; reassigning `row` may make the
    // place denote a different slot, so the narrowing is dropped (re-widened to `String[] | Null`).
    let err = run_expect_err(r#"import { push } from "std/array"
val f = (m2: { String: String[] }, other: AnyVal) =>
  var row: AnyVal = { "id": "a" }
  m2[row["id"]] = m2[row["id"]] ?? []
  row = other
  return m2[row["id"]].push("x")
"#);
    assert!(
        err.contains("String[] | Null"),
        "expected re-widened `String[] | Null` after nested-key root reassignment, got:\n{err}"
    );
}

#[test]
fn test_assign_narrowing_invalidated_by_base_reassignment() {
    // Soundness: reassigning the BASE map binding means `m[k]` reads a different map, so the
    // narrowing rooted at `m` is cleared and the re-read re-widens to `String[] | Null`.
    let err = run_expect_err(r#"import { push } from "std/array"
val f = (k: String) =>
  var m: { String: String[] } = {}
  var m2: { String: String[] } = {}
  m[k] = m[k] ?? []
  m = m2
  return m[k].push("x")
"#);
    assert!(
        err.contains("String[] | Null"),
        "expected re-widened `String[] | Null` after base reassignment, got:\n{err}"
    );
}

#[test]
fn test_assign_narrowing_cleared_by_intervening_call() {
    // Soundness: a function CALL between the assignment and the read could mutate the map (delete
    // the key), so all index-narrowings are conservatively cleared after a call — the re-read
    // re-widens to `String[] | Null`. (The receiver of `m[k].push(...)` is evaluated BEFORE the
    // push call, so the narrowed-read idiom itself is unaffected — see the positive tests above.)
    let err = run_expect_err(r#"import { push } from "std/array"
val touch = (m: { String: String[] }): Int32 => 1
val f = (m: { String: String[] }, k: String) =>
  m[k] = m[k] ?? []
  val z = touch(m)
  return m[k].push("x")
"#);
    assert!(
        err.contains("String[] | Null"),
        "expected re-widened `String[] | Null` after an intervening call, got:\n{err}"
    );
}

#[test]
fn test_modulo_by_zero_error() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"

val x = 10 % 0
print(toString(x))
"#);
    assert!(err.contains("modulo") || err.contains("zero") || err.contains("division"), "got: {}", err);
}

#[test]
fn test_intrinsic_rejected_in_user_code() {
    // ADR-032: `lin_*` compiler intrinsics must not be callable from user code; they are
    // resolvable only when type-checking a trusted stdlib module (or with the LIN_ALLOW_INTRINSICS
    // test escape hatch). This test invokes `lin check` WITHOUT the escape hatch.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_intr_{}.lin", id));
    fs::write(
        &src_path,
        "import { print } from \"std/io\"\nvar o: AnyVal = {}\nlin_object_set(o, \"k\", 1)\nprint(\"x\")\n",
    )
    .unwrap();
    // NOTE: bare Command, no .env("LIN_ALLOW_INTRINSICS", ...) — the gate must be ACTIVE.
    let out = Command::new(lin_bin())
        .args(["check", src_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "expected check to fail; stderr:\n{}",
        stderr
    );
    assert!(
        stderr.contains("compiler-internal intrinsic"),
        "wrong error:\n{}",
        stderr
    );

    // The escape hatch re-enables intrinsics for the compiler's own fixtures.
    let out_hatch = Command::new(lin_bin())
        .args(["check", src_path.to_str().unwrap()])
        .env("LIN_ALLOW_INTRINSICS", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let _ = fs::remove_file(&src_path);
    assert!(
        out_hatch.status.success(),
        "LIN_ALLOW_INTRINSICS escape hatch should permit the intrinsic; stderr:\n{}",
        String::from_utf8_lossy(&out_hatch.stderr)
    );
}

/// Issue #37 / #77: the unsigned-subtraction warning no longer fires where contextual widening
/// applies (the wrap cannot happen), including the sort-comparator case.
#[test]
fn test_unsigned_subtraction_into_signed_no_warning() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let check = |name: &str, src: &str| -> (bool, String) {
        let p = ws.join(format!("target/lin_test_usub_{}_{}.lin", id, name));
        fs::write(&p, src).unwrap();
        let out = Command::new(lin_bin())
            .args(["check", p.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin binary");
        let _ = fs::remove_file(&p);
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout),
        )
    };
    let msg = "wraps on underflow";
    let (ok, o) = check(
        "cmp",
        "val apply = (f: (UInt8, UInt8) => Int32): Int32 => f(1, 5)\nval r = apply((a, b) => b - a)\n",
    );
    assert!(ok && !o.contains(msg), "comparator must not warn: {o}");
    let (ok, o) = check("val", "val a: UInt8 = 1\nval b: UInt8 = 5\nval d: Int32 = a - b\n");
    assert!(ok && !o.contains(msg), "annotated val must not warn: {o}");
    let (ok, o) = check(
        "arg",
        "val k = (n: Int32): Int32 => n\nval a: UInt8 = 1\nval b: UInt8 = 5\nval z = k(a - b)\n",
    );
    assert!(ok && !o.contains(msg), "signed param arg must not warn: {o}");
}

#[test]
fn test_default_args_too_few_is_error() {
    // Supplying fewer than the required (non-defaulted) arguments is an error.
    let err = run_expect_err(r#"import { print } from "std/io"
val f = (a: Int32, b: Int32 = 1) => a + b
print(f())
"#);
    assert!(err.contains("Too few arguments"), "got: {}", err);
}

#[test]
fn test_default_args_required_after_optional_is_error() {
    // A required parameter may not follow one with a default value.
    let err = run_expect_err(r#"
val bad = (a: Int32, b: Int32 = 1, c: Int32) => a + b + c
"#);
    assert!(err.contains("cannot follow a parameter with a default"), "got: {}", err);
}

#[test]
fn test_undefined_variable_error() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"

print(toString(xyz))
"#);
    assert!(err.contains("Undefined") || err.contains("undefined") || err.contains("xyz"), "got: {}", err);
}

#[test]
fn test_cannot_assign_immutable_error() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"

val x = 5
x = 10
print(toString(x))
"#);
    assert!(
        err.contains("Cannot assign") || err.contains("immutable") || err.contains("not a mutable") || err.contains("expected"),
        "got: {}", err
    );
}

#[test]
fn test_at_omitted_default_is_t_or_null_sound() {
    // SOUNDNESS: with the default OMITTED, `at = <T, D>(…, default: D = null)` must infer `D = Null`,
    // so `arr.at(i)` is `T | Null` — NOT bare `T`. Binding it to a bare `Int32` must be REJECTED.
    let err = run_expect_err(
        r#"import { at } from "std/array"
import { print } from "std/io"

val ints: Int32[] = [1, 2, 3]
val bad: Int32 = ints.at(9)
print("unreachable")
"#,
    );
    assert!(
        err.contains("Int32 | Null") || (err.contains("Int32") && err.contains("Null")),
        "expected a `T | Null` type error for an omitted-default `at`, got: {}",
        err
    );
}

#[test]
fn test_get_independent_default_type_t_or_d() {
    // `std/object.get` mirrors `at`: an independent default type `D` over a `{ String: Int32 }`
    // map. `get(k, "x")` is `Int32 | String`; an omitted default would be `Int32 | Null`.
    let output = run(r#"import { get } from "std/object"
import { print } from "std/io"
import { toString } from "std/string"

var m: { String: Int32 } = {}
m["a"] = 7
val present = m.get("a", "n/a")
match present
  is String => print("then-str")
  else => print(toString(present))
val fallback = m.get("z", "n/a")
match fallback
  is String => print(fallback)
  else => print("else-int")
"#);
    assert_eq!(output, vec!["7", "n/a"]);
}

#[test]
fn test_is_error_matches_faulted_thunk() {
    // §24.2.2: a thunk fault surfaces as an Error value; `is Error` discriminates it, and a
    // successful result falls through to `else`.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"

val z = 0
match await(async(() => 42 / z))
  is Error => print("error")
  else => print("value")

match await(async(() => 99))
  is Error => print("error")
  else => print("value")
"#);
    assert_eq!(output, vec!["error", "value"]);
}

/// #882: `Scalar | Null` and `Scalar | Error` values are register pairs. Inside a function the pair
/// merges as two scalar phis (LLVM does not if-convert a branch whose join is an aggregate phi), an
/// `is Error` test on `Int64 | Error` is decided by the tag (every non-`Int64` inhabitant is an
/// `Error` by typing), and a record enters the pair by pointer with no box.
#[test]
fn test_pair_unions_merge_as_scalars_and_is_error_is_a_tag_test() {
    let source = r#"import { print } from "std/io"
import { toString } from "std/string"
import { error } from "std/object"
import { for, range } from "std/iter"
val DIV_ZERO = error("division by zero")
val halve = (x: Int64): Int64 | Null =>
  return if x % 2i64 == 0i64 then
    x / 2i64
  else
    null
val divide = (a: Int64, b: Int64): Int64 | Error =>
  return if b == 0i64 then
    DIV_ZERO
  else
    a / b
val addOne = (v: Int64 | Error): Int64 | Error =>
  return match v
    is Error => v
    else => v + 1i64
var sum = 0i64
var errs = 0i64
var misses = 0i64
range(0, 50).for(i =>
  val x: Int64 = i
  val h = halve(x)
  match h
    is Int64 => sum = sum + h
    else => misses = misses + 1i64
  val r = addOne(divide(x, x % 5i64))
  match r
    is Error => errs = errs + 1i64
    else => sum = sum + r
)
print("${toString(sum)} ${toString(errs)} ${toString(misses)} ${DIV_ZERO["message"]}")
"#;
    assert_eq!(run(source), vec!["840 10 25 division by zero"]);
    let ir = build_ir(source);
    for f in ["halve", "divide", "addOne"] {
        let body = ir_function(&ir, f);
        assert!(!body.contains("= phi { i"), "{f}: a pair must merge as scalar phis:\n{body}");
    }
    let add_one = ir_function(&ir, "addOne");
    assert!(
        !add_one.contains("@lin_value_has_field") && !add_one.contains("@lin_value_field_is_str"),
        "`is Error` on `Int64 | Error` must be a tag test:\n{add_one}"
    );
    let divide = ir_function(&ir, "divide");
    assert!(
        !divide.contains("@lin_box_record") && !divide.contains("@lin_tagged_release"),
        "the error record must enter the pair without a box:\n{divide}"
    );
}

/// #882: the static `is` fold applies only when the union's static type decides the pattern. An
/// object member that does not declare the pattern's fields, a nullable field, a value constraint
/// the type does not fix, or a dynamic member all keep the structural probe; and the fold agrees with
/// the probe for values that reach a union through `AnyVal`, `fromJson` and a generic.
#[test]
fn test_static_is_fold_only_when_the_type_decides() {
    let out = run_env(r#"import { print } from "std/io"
import { toString } from "std/string"
import { error } from "std/object"
type Tagged = { "kind": String, "n": Int32 }
type Opt = { "a": Int32 | Null }
val viaAny = (j: AnyVal): String =>
  return match j
    is Error => "err"
    is Int64 => "int"
    else => "other"
val open = (v: Int64 | Tagged): String =>
  return match v
    is { "kind": "a" } => "kind-a"
    is { "kind": k } => "kind-${k}"
    else => "int"
val nullable = (v: Int32 | Opt): String =>
  return match v
    has { "a": a } => "has-a"
    is Int32 => "int"
    else => "no-a"
val res = (v: String | Error): String =>
  return match v
    is Error => "E:${v["message"]}"
    else => v
val orErr = (b: Boolean): Int64 | Error => if b then error("bad") else 7i64
val toAny = (s: String): AnyVal => s
val dec: Int64 | Error = Int64.fromJson(toAny("x"))
print(viaAny(error("x")))
print(viaAny({ "type": "error" }))
print(viaAny(5i64))
print(open({ "kind": "a", "n": 1 }))
print(open({ "kind": "b", "n": 1 }))
print(open(3i64))
print(nullable({ "a": 1 }))
print(nullable({ "a": null }))
print(nullable(4))
print(res("ok"))
print(res(error("no")))
print(match orErr(true)
  is Error => "err"
  else => "val")
print(if orErr(false) is Error then "err" else "val")
print(match dec
  is Error => "decode-err"
  else => "decoded")
"#, &[("LIN_VERIFY_STATIC_IS", "1")]);
    assert_eq!(
        out,
        vec!["err", "other", "int", "kind-a", "kind-b", "int", "has-a", "has-a", "int", "ok", "E:no", "err", "val", "decode-err"]
    );
}

#[test]
fn test_retry_all_fail_returns_error() {
    let output = run(r#"import { print } from "std/io"
import { async, await, retry } from "std/async"

val z = 0
val p = retry(() => 1 / z, 3)
val r = await(p)
print(r["type"])
"#);
    assert_eq!(output, vec!["error"]);
}

#[test]
fn test_if_else_wrapped_inside_parens_parses_and_round_trips() {
    // Regression: a WRAPPED (multi-line) `if/else` as the RHS of a `val`
    // INSIDE a parenthesised closure body (`.for(... => …)`) used to fail with
    // `unexpected token Else`. ADR-001 suppresses Indent/Dedent inside `()`, so the branch
    // offside floor must anchor on the indentation of the LINE the `if` sits on, not on the
    // `if` keyword's (far-right) column — else the then-branch collapses to empty and the
    // newline `else` is orphaned. The one-line form always parsed; only the wrapped form broke.
    let src = "\
import { print } from \"std/io\"
import { for } from \"std/iter\"
val f = (raptor: AnyVal, marked: AnyVal): Null =>
  marked.for(stopP =>
    val transfers = if raptor[stopP] != null then
      raptor[stopP]
    else
      []
    transfers.for(t => print(t))
  )
val run = (): Null => f({ \"a\": [\"x\"] }, [\"a\"])
run()
";
    // It must compile and run (this was the original failure).
    assert_eq!(run(src), vec!["x"], "wrapped if/else inside .for(...) should run");

    // And the formatter must round-trip it: `fmt()` panics on a parse error, so if the
    // formatted output were unparseable (the bug that corrupted raptor.lin), this fails.
    let out = fmt(src);
    assert_eq!(out, fmt(&out), "wrapped if/else inside parens not idempotent:\n{}", out);
}

#[test]
fn test_nested_if_else_if_in_parens_outer_else_attaches_to_outer_if() {
    // Regression: a nested `if … else if …` chain inside a parenthesised lambda body
    // (`.for(... => …)`, where ADR-001 suppresses Indent/Dedent) used to mis-attach the OUTER
    // `else if` to the nearest INNER `if`, making it DEAD whenever the inner condition path was
    // not taken. With no Dedent to close the inner `if`, the `else` was bound greedily; the fix
    // is an offside guard — an `else` whose line-start column is left of the chain's `if` belongs
    // to the ENCLOSING `if`, so it is left for the outer parser. (This silently produced 0
    // journeys in the RAPTOR scanRoutes port: boarding's outer `else if prevArrival != 0` never
    // ran, so setTrip never fired.)
    let src = "\
import { print } from \"std/io\"
import { for, range } from \"std/iter\"
val go = (): Null =>
  range(0, 2).for(i =>
    var t = false
    if t then
      print(\"then\")
      if i == 0 then
        print(\"inner-then\")
      else if i == 1 then
        print(\"inner-elseif\")
    else if i == 0 then
      print(\"outer-elseif\")
  )
go()
";
    // `t` is always false, so neither the outer `then` nor the inner chain runs; only the OUTER
    // `else if i == 0` may fire — exactly once, for i == 0. Before the fix this printed nothing.
    assert_eq!(
        run(src),
        vec!["outer-elseif"],
        "outer else-if inside .for(...) must attach to the outer if, not the inner one"
    );

    // The formatter must also round-trip the structure without changing meaning.
    let out = fmt(src);
    assert_eq!(out, fmt(&out), "nested else-if inside parens not idempotent:\n{}", out);
}

#[test]
fn test_bitwise_boxed_projection_operand() {
    // Regression: a bitwise op whose operand is a boxed-AnyVal projection (`bytes[i]` out of a
    // AnyVal array), used in a recursive call argument, must unbox the operand before the LLVM
    // integer op. Previously only Add/Sub/Mul/Div/Mod unboxed union operands; bitwise ops did
    // not, so the boxed `TaggedVal*` reached codegen as an int operand → codegen type-mismatch
    // crash. A recursive XOR checksum exercises exactly this path.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

val checksum = (bytes: AnyVal, i: Int32, acc: Int32): Int32 =>
  return if i >= length(bytes) then acc
  else checksum(bytes, i + 1, acc ^ bytes[i])

print(toString(checksum([1, 2, 3], 0, 0)))
print(toString(checksum([255, 1, 2], 0, 0)))
"#);
    // 1^2^3 = 0 ; 255^1^2 = 252
    assert_eq!(output, vec!["0", "252"]);
}

#[test]
fn test_bitwise_float_operand_rejected() {
    // A floating-point operand to a bitwise operator is a compile-time type error.
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"

val x = 3.0 & 1
print(toString(x))
"#);
    assert!(
        err.contains("requires integer operand"),
        "expected a bitwise integer-operand type error, got:\n{}",
        err
    );
}

#[test]
fn test_match_binding_pattern_matches_and_unboxes() {
    // Two bugs in `is <binding>` match arms:
    // (1) the binding was bound to the BOXED scrutinee pointer, so a concrete binding
    //     (`is n` where n: Int32) used in a guard reinterpreted the pointer as the scalar
    //     (`ptrtoint`) — `when n > 5` compared a heap address (always true).
    // (2) the binding pattern was lowered as a type-CHECK (IsType against the binding's
    //     declared type), so `match req["path"] is p when ...` never matched a concrete
    //     value inside an AnyVal scrutinee. A binding is a named catch-all: it always matches.
    let out = run(r#"import { print } from "std/io"
val f = (x: Int32): String =>
  return match x
    is n when n > 5 => "big"
    is m when m > 0 => "pos"
    else => "other"
print(f(10))
print(f(3))
print(f(0 - 1))
"#);
    assert_eq!(out, vec!["big", "pos", "other"]);

    // A binding over an AnyVal scrutinee mixed with a literal arm: the binding must match
    // unconditionally (it was lowered as a type-check that failed for a concrete value
    // inside an AnyVal scrutinee, so the literal-or-else path was taken instead).
    // `examples/web-server/router.test.lin` exercises the full guarded router shape.
    let out = run(r#"import { print } from "std/io"
val classify = (req: AnyVal): String =>
  return match req["kind"]
    is "a" => "is-a"
    is other => "bound-other"
print(classify({ "kind": "a" }))
print(classify({ "kind": "z" }))
"#);
    assert_eq!(out, vec!["is-a", "bound-other"]);
}

#[test]
fn test_void_function_body_may_end_in_assignment() {
    // A `: Null` (void) function's body value is DISCARDED, so it may now END in an assignment
    // expression (value-typed per spec §8) without an artificial `; null` tail. This is the
    // `addPair`-style multimap accumulator from `std/encoding`'s query parser. The heap (`String[]`)
    // value the assignment produces must be RELEASED at scope exit (void functions `Return(None)`),
    // not leaked — the ASan CI leg and the constant-RSS check guard that; here we assert behaviour.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"

val addPair = (m: { String: String[] }, k: String, v: String): Null =>
  val cur = m[k]
  if cur == null then
    val fresh: String[] = [v]
    m[k] = fresh
  else
    push(cur, v)

var m: { String: String[] } = {}
addPair(m, "a", "x")
addPair(m, "a", "y")
addPair(m, "b", "z")
print(toString(length(m["a"])))
print(toString(length(m["b"])))
"#);
    assert_eq!(out, vec!["2", "1"]);
}

// Regression: `==` against a boxed-key projection operand was ORDER-DEPENDENT. Inside a
// for/map callback, `m[k]` (with `k` the boxed callback param) is a boxed-AnyVal projection,
// not a raw value. `compile_eq` dispatched on the static operand type and called
// `lin_string_eq`/etc. expecting a raw pointer, so it misread the box: `m[k] == "abc"` was
// true but `"abc" == m[k]` was FALSE. The fix routes BOTH orderings through the tagged
// runtime ops (lin_tagged_eq) when either operand is a boxed union, boxing the concrete
// side — so the comparison is symmetric. This silently broke `schema[k]["type"] == "string"`
// validation.
#[test]
fn eq_boxed_key_projection_is_order_symmetric() {
    // String: boxed-key projection vs literal, both orderings.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"
val m = { "host": "abc" }
["host"].for(k =>
  print(toString(m[k] == "abc"))
  print(toString("abc" == m[k]))
  print(toString(m[k] == "nope"))
  print(toString("nope" == m[k]))
)
"#);
    assert_eq!(out, vec!["true", "true", "false", "false"]);

    // Int: boxed-key projection vs literal, both orderings.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"
val m = { "n": 42 }
["n"].for(k =>
  print(toString(m[k] == 42))
  print(toString(42 == m[k]))
  print(toString(m[k] == 7))
  print(toString(7 == m[k]))
)
"#);
    assert_eq!(out, vec!["true", "true", "false", "false"]);

    // Nested projection-in-closure config-validation shape: sch[k]["type"] == "string"
    // compared both orderings (and `!=`).
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"
val sch = { "host": { "type": "string" }, "port": { "type": "number" } }
["host", "port"].for(k =>
  print(toString(sch[k]["type"] == "string"))
  print(toString("string" == sch[k]["type"]))
  print(toString(sch[k]["type"] != "string"))
)
"#);
    assert_eq!(out, vec!["true", "true", "false", "false", "false", "true"]);
}

#[test]
fn test_keys_rejects_scalar_argument() {
    // `keys`/`values`/`entries` take `{ String: AnyVal } | {}`, so a scalar argument is a
    // compile error (closing the old `keys(obj: AnyVal)` hole where `keys(1)` type-checked).
    let err = run_expect_err(r#"import { keys } from "std/object"
import { print } from "std/io"
val r = keys(1)
print("${r}")
"#);
    assert!(
        err.contains("Int32") || err.contains("String") || err.to_lowercase().contains("expected"),
        "expected a type error rejecting a scalar to keys, got:\n{}",
        err
    );
}

// ── Generalized complement narrowing: ANY guard-free `is X` arm subtracts `X` from the union in
// the branch that excluded it (not just `is Null`). The motivating category is `T | Error`. ──

#[test]
fn test_complement_narrow_forms() {
    // Consolidated generalized complement narrowing (5 former one-build tests → one program; each
    // case keeps a uniquely-named function and its assertions in order). ANY guard-free `is X` arm
    // subtracts `X` from the union in the branch that excluded it (not just `is Null`).
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"

// match_error_else: `match r / is Error => fallback / else => r` narrows the else arm to bare
// `String`, even though `Error` is the STRUCTURAL alias { "type", "message" }, not a named member.
val unwrapMatch = (r: String | Error): String =>
  return match r
    is Error => "fallback"
    else => r
print(unwrapMatch("hello"))
print(unwrapMatch({ "type": "error", "message": "boom" }))

// if_error_else: if-form of the Error case narrows the else branch (Error excluded) to `String`.
val unwrapIf = (r: String | Error): String =>
  return if r is Error then "fallback" else r
print(unwrapIf("hi"))
print(unwrapIf({ "type": "error", "message": "bad" }))

// match_nonerror_member: `Int32 | String` minus the `is Int32` arm = `String` in the else arm.
val pickStr = (v: Int32 | String): String =>
  return match v
    is Int32 => "was int"
    else => v
print(pickStr(42))
print(pickStr("plain"))

// three_member_minus_two: two guard-free `is` arms subtract BOTH tested types, leaving `String`.
val classify = (v: Int32 | String | Boolean): String =>
  return match v
    is Boolean => "bool"
    is Int32 => "int"
    else => v
print(classify(true))
print(classify(7))
print(classify("hi"))

// guard_does_not_exclude (SOUNDNESS): a `when`-guarded `is` arm does NOT guarantee exclusion, so
// it must NOT contribute to the complement. The only Int32-testing arm here is guarded, so the
// `else` can still be reached with an Int32 (guard false) — it must STAY `Int32 | String`, NOT
// narrow to `String`. Proven by declaring the return `Int32 | String` and flowing an unnarrowed
// Int32 through `else`.
val guarded = (v: Int32 | String): Int32 | String =>
  return match v
    is Int32 when v > 100 => "big"
    else => v
print(guarded(5).toString())
print(guarded("hi").toString())
"#);
    assert_eq!(
        out,
        vec![
            "hello", "fallback",  // match_error_else
            "hi", "fallback",     // if_error_else
            "was int", "plain",   // match_nonerror_member
            "bool", "int", "hi",  // three_member_minus_two
            "5", "hi",            // guard_does_not_exclude
        ]
    );
}

#[test]
fn test_intermediate_alloc_user_annotation_is_respected() {
    // A user-annotated intermediate binding (`val result: AnyVal[] = lin_array_allocate(n)`)
    // must NOT be re-pinned by the refinement — the explicit annotation wins, so the
    // binding stays tagged and the program is correct under the tagged accessor it uses.
    // Guards the `type_ann.is_some()` bail in intermediate_array_allocate_binding.
    let out = run(r#"import { length } from "std/array"
import { for as afor } from "std/iter"
import { print } from "std/io"
import { toString } from "std/string"
val mymap = <T>(arr: T[]): AnyVal[] =>
  val n = length(arr)
  val result: AnyVal[] = lin_array_allocate(n)
  var i = 0
  arr.afor(x =>
    result[i] = x
    i = i + 1
  )
  return result
val ys: AnyVal[] = mymap([7, 8, 9])
print(toString(length(ys)))
print(toString(ys[0]))
"#);
    assert_eq!(out, vec!["3", "7"]);
}

#[test]
#[cfg(unix)]
fn test_print_broken_pipe_exits_cleanly() {
    // A Lin program that prints a lot, piped into a reader that closes early (`head -1`), must
    // NOT panic across the `extern "C"` boundary in `lin_print` (a `writeln!(..).unwrap()` on
    // EPIPE used to abort the process). We assert the Lin process terminates without an abort
    // signal (SIGABRT/SIGSEGV) and emits no Rust panic message.
    use std::os::unix::process::ExitStatusExt;

    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_pipe_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_pipe_{}", id));

    fs::write(
        &src_path,
        r#"import { print } from "std/io"
import { range, for } from "std/iter"
range(0, 1000000).for(i => print("line ${i}"))
"#,
    )
    .unwrap();

    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(
        compile.status.success(),
        "compilation failed:\nstderr: {}",
        String::from_utf8_lossy(&compile.stderr)
    );

    // Spawn the Lin program with piped stdout, feed it into `head -1`, then drop the reader so
    // the pipe closes while the Lin process is still trying to print.
    let mut producer = Command::new(&bin_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn lin producer");

    let producer_stdout = producer.stdout.take().unwrap();
    let head = Command::new("head")
        .arg("-1")
        .stdin(Stdio::from(producer_stdout))
        .stdout(Stdio::null())
        .output()
        .expect("failed to run head");
    assert!(head.status.success(), "head should succeed");

    let out = producer.wait_with_output().expect("failed to wait on producer");
    let _ = fs::remove_file(&bin_path);

    let stderr = String::from_utf8_lossy(&out.stderr);

    // Must not have been killed by an abort/segv signal (a panic-across-FFI aborts with SIGABRT).
    if let Some(sig) = out.status.signal() {
        assert!(
            sig != libc_sigabrt() && sig != 11,
            "lin process died from signal {} (abort/segv) on broken pipe:\nstderr: {}",
            sig,
            stderr
        );
    }
    // And no Rust panic should have leaked to stderr.
    assert!(
        !stderr.contains("panicked") && !stderr.contains("BrokenPipe"),
        "lin process panicked on broken pipe:\nstderr: {}",
        stderr
    );
}

#[test]
fn test_coalesce_short_circuits_rhs() {
    // The RHS is only evaluated when the left is Null. A side-effecting default function must
    // NOT run when the left is non-null, and MUST run (exactly once) when it is null.
    let output = run(r#"import { print } from "std/io"

val sideEffect = (label: String): Int32 =>
  print("evaluated ${label}")
  return -1

val nonNull: Int32 | Null = 5
val nullVal: Int32 | Null = null

print("${nonNull ?? sideEffect("A")}")
print("${nullVal ?? sideEffect("B")}")
"#);
    // "A" never printed (left non-null); "B" printed once before its result is used.
    assert_eq!(output, vec!["5", "evaluated B", "-1"]);
}

#[test]
fn test_coalesce_chaining() {
    // `x ?? y ?? z` is left-associative. First-wins and fall-through-to-last.
    let output = run(r#"import { print } from "std/io"

val a: Int32 | Null = null
val b: Int32 | Null = null
val c: Int32 | Null = 3

val firstWins: Int32 | Null = 1
print("${firstWins ?? b ?? 7}")
print("${a ?? c ?? 7}")
print("${a ?? b ?? 7}")
"#);
    assert_eq!(output, vec!["1", "3", "7"]);
}

#[test]
fn test_coalesce_continuation_line() {
    // The RHS may sit on a continuation line, mirroring `||`/`&&` (ADR-001).
    let output = run(r#"import { print } from "std/io"
val a: Int32 | Null = null
val r = a
  ?? 42
print("${r}")
"#);
    assert_eq!(output, vec!["42"]);
}

#[test]
fn test_coalesce_precedence_below_equality() {
    // `a ?? b == c` groups as `a ?? (b == c)` (`??` is the lowest binary rung, like JS).
    let output = run(r#"import { print } from "std/io"
val a: Boolean | Null = null
val r = a ?? 1 == 1
print("${r}")
"#);
    // a is null → result is `1 == 1` → true. (If `??` bound tighter than `==`, this would be a
    // type error comparing a Boolean to an Int32.)
    assert_eq!(output, vec!["true"]);
}

#[test]
fn test_coalesce_never_null_left_is_compile_error() {
    let err = run_expect_err(r#"import { print } from "std/io"
val x = 5 ?? 1
print("${x}")
"#);
    assert!(
        err.contains("never null"),
        "expected never-null diagnostic, got: {}",
        err
    );
}

#[test]
fn test_coalesce_unparenthesized_mix_or_is_parse_error() {
    // `a || b ?? c` — left operand mixes `||` with `??` unparenthesised.
    let err = run_expect_err(r#"val x = true || false ?? false
"#);
    assert!(
        err.contains("cannot mix") && err.contains("??"),
        "expected mixing diagnostic, got: {}",
        err
    );
}

#[test]
fn test_coalesce_unparenthesized_mix_rhs_is_parse_error() {
    // `a ?? b || c` — right operand mixes `??` with `||` unparenthesised.
    let err = run_expect_err(r#"val y: Boolean | Null = null
val x = y ?? false || true
"#);
    assert!(
        err.contains("cannot mix") && err.contains("??"),
        "expected mixing diagnostic, got: {}",
        err
    );
}

#[test]
fn test_coalesce_mismatched_default_still_unions() {
    // When the RHS default is genuinely a different type, `??` still produces a union result
    // (the documented `stripped | D` behaviour is preserved — no regression).
    // ADR-026: the present-key read is sourced from a function-PARAM map (`use`), so it stays the
    // nullable map-read `Int32 | Null` and the mismatched `?? "fallback"` is a live union — an
    // assign-then-coalesce of the SAME key would narrow to non-null `Int32` and make the default
    // dead. The absent-key coalesce (`"missing"`) is unaffected either way.
    let output = run(r#"import { print } from "std/io"

val use = (m: { String: Int32 }) =>
  val r = m["x"] ?? "fallback"
  val s = m["missing"] ?? "fallback"
  match r
    is String => print("string: ${r}")
    is Int32 => print("int: ${r}")
    else => print("other")
  match s
    is String => print("string: ${s}")
    is Int32 => print("int: ${s}")
    else => print("other")
var m: { String: Int32 } = {}
m["x"] = 7
use(m)
"#);
    assert_eq!(output, vec!["int: 7", "string: fallback"]);
}

/// #931: a nested mismatch header is always followed by a concrete leaf explanation.
#[test]
fn test_check_nested_leaf_mismatch_has_explanation() {
    let (ok, output) = check_source(
        r#"import { map } from "std/iter"
val xs: Int32[] = [1]
val f = (g: (Int32) => String[]): Int32 => 1
val r = f((x: Int32) => "a")
"#,
    );
    assert!(!ok, "expected type error");
    assert!(
        output.contains("expected an array (`String[]`), found `String`"),
        "got:\n{output}"
    );
    assert!(!output.contains("flatMap's callback"), "hint must be flatMap-only, got:\n{output}");
}

/// A simple scalar-vs-scalar mismatch must NOT produce a drill-down (message stays byte-identical).
#[test]
fn test_check_no_drill_down_scalar_mismatch() {
    let (ok, output) = check_source(
        r#"import { trim } from "std/string"
val x = trim(42)
"#,
    );
    assert!(!ok, "expected type error");
    // The ↳ character must NOT appear for a plain scalar mismatch.
    assert!(
        !output.contains("\u{21b3}"),
        "unexpected drill-down for scalar mismatch, got:\n{}",
        output
    );
}

/// Passing a bare function to a data-typed `AnyVal` param is now a compile-time type error.
#[test]
fn test_function_as_anyval_param_is_type_error() {
    let (ok, output) = check_source(r#"
val acceptsData = (x: AnyVal): Null => null
acceptsData(n => n + 1)
"#);
    assert!(
        !ok,
        "Expected a type error for passing a lambda to AnyVal param, got Ok"
    );
    // The error should mention the argument type is a function.
    assert!(
        output.contains("Argument") || output.contains("argument"),
        "Expected argument error in output, got:\n{}",
        output
    );
}

// ── ADR-016: inner-scope shadowing is a hard error ──────────────────────────

/// A nested `val` that reuses an outer `val` name is a compile-time error.
#[test]
fn test_shadowing_nested_val_is_rejected() {
    // `y` is bound in the outer scope; the inner lambda tries to rebind it.
    let (ok, output) = check_source(
        r#"import { print } from "std/io"
val y = 1
val f = (): Int32 =>
  val y = 2
  return y
print("${f()}")
"#,
    );
    assert!(
        !ok,
        "expected shadowing to be rejected, but it compiled:\n{}",
        output
    );
    assert!(
        output.contains("shadows a binding from an enclosing scope"),
        "expected the shadowing diagnostic, got:\n{}",
        output
    );
}

/// A `val` in the same scope that binds a name already bound at that scope level is still
/// accepted (same-scope redefinition is not shadowing — it is sequencing in the same block).
#[test]
fn test_shadowing_same_scope_reuse_accepted() {
    // Both `val n` bindings are in the *same* block scope; the second is a sequenced rebind,
    // not an inner-scope shadow.
    let (ok, output) = check_source(
        r#"import { print } from "std/io"
val f = (): Int32 =>
  val n = 1
  val n = 2
  return n
print("${f()}")
"#,
    );
    // Same-scope rebind is currently accepted (not a shadowing error). If the language later
    // disallows it this test should be updated to assert !ok.
    assert!(
        ok,
        "expected same-scope rebind to be accepted (not a shadowing error), got:\n{}",
        output
    );
}

#[test]
fn test_utility_pick_bad_key_errors() {
    // Pick with a key that is not a field of T must be a compile error naming the bad key.
    let err = run_expect_err(r#"import { print } from "std/io"

type User = { "id": Int32, "name": String }
type Bad = Pick<User, "naem">

print("unreachable")
"#);
    assert!(err.contains("naem"), "expected error to name bad key, got: {}", err);
}

/// Regression: flow-narrowing a `var` binding (e.g. `var x: Int32|Null`) inside an `if x != null`
/// guard used to flip the binding to immutable, so `x = 5` inside the narrowed branch errored with
/// "Cannot assign to immutable binding". The narrowed shadow now preserves the `var` mutability.
#[test]
fn test_narrowed_var_is_still_assignable() {
    // Basic repro: assign through a narrowed var.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val main = () =>
  var x: Int32 | Null = null
  if x != null then
    x = 5
  print(toString(x))
main()
"#);
    assert_eq!(output, vec!["null"]);

    // After assignment inside a narrowing scope, the stale refinement is invalidated:
    // a subsequent `val y: Int32 = x` must fail because `x` is back to `Int32 | Null`.
    let err = run_expect_err(r#"import { print } from "std/io"
val main = () =>
  var x: Int32 | Null = 42
  if x != null then
    x = null
    val y: Int32 = x
  return x
main()
"#);
    assert!(err.contains("Int32 | Null") || err.contains("Null"), "expected type error after assignment invalidates narrowing, got: {}", err);
}

/// Regression: assigning through a narrowed var in a loop must converge correctly at runtime.
#[test]
fn test_narrowed_var_assign_in_loop() {
    let output = run(r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

val main = () =>
  var best: Int32 | Null = null
  range(0, 5).for(i =>
    if best == null || i < best then
      best = i
  )
  print(toString(best))
main()
"#);
    assert_eq!(output, vec!["0"]);
}

#[test]
fn test_or_right_operand_narrows_into_negated_call_arg() {
    // `x == null || !isBefore(x, stop)` — the `!` wraps the call; `x` must still be narrowed
    // to String when the call argument is checked. Before this fix the checker rejected this too.
    let out = run(r#"import { print } from "std/io"
val isBefore = (a: String, b: String): Boolean => a < b
val pick = (cur: String | Null, stop: String): String =>
  return if cur == null || !isBefore(cur, stop) then stop else cur
print(pick(null, "x"))
print(pick("z", "b"))
print(pick("a", "b"))
"#);
    // pick(null,"x")  -> null → take stop → "x"
    // pick("z","b")   -> !isBefore("z","b") = !("z"<"b") = true → take stop → "b"
    // pick("a","b")   -> !isBefore("a","b") = !("a"<"b") = false → take cur → "a"
    assert_eq!(out, vec!["x", "b", "a"]);
}

#[test]
fn test_is_elision_no_cross_numeric_widening() {
    // REGRESSION (CK.2 `is`/null elision): `is T` elision must mirror the runtime TAG check
    // (`lin_get_tag`), NOT assignment-compatibility. `is_compatible` returns true for numeric
    // *widening* (Int32 -> Int64/Float64), but an `Int32` value carries TAG_INT32, so
    // `(x: Int32) is Int64` is FALSE at runtime. An earlier version of the elision used
    // `is_compatible` and folded it to `true` (the full suite still passed — the unsound path had
    // no test). The fix requires exact tag identity in `definitely_is_tag`. The legitimate
    // same-type elision (`a is Int32`) and genuine union narrowing must still behave correctly.
    let out = run(r#"
import { print } from "std/io"
val a: Int32 = 5
print(if a is Int32 then "a:yes" else "a:no")
print(if a is Int64 then "a:is64" else "a:not64")
print(if a is Float64 then "a:isf" else "a:notf")
val b: Int32 | Null = 7
print(if b is Int32 then "b:int" else "b:other")
val c: Int32 | Null = null
print(if c is Int32 then "c:int" else "c:other")
"#);
    assert_eq!(out, vec!["a:yes", "a:not64", "a:notf", "b:int", "c:other"]);
}

// Regression (perf/loopvar-stack-promote): scalar `var` cells (`Int32`/`Bool`) captured only by
// an inlined `while` body (no `MakeClosure`) must be stack-promoted (entry-block `alloca`) even
// when the `MakeCell` instruction lands in a NON-entry block (e.g. after an RC-release
// continuation block). Previously, `escape::analyze_cells` required a `FreeCell` (signal 1) as a
// gate; `FreeCell` is only emitted for entry-block cells, so these were stuck on the heap.
// Fix: scalar cells with no RC requirement are promoted on signal-2 alone (direct-use scan).
//
// Test structure:
//   (a) Correctness — `sumDown` with 3 Int32 vars (models RAPTOR `getTrip`'s `i`/`lastFoundPosition`
//       /`lastFound`) computes the right answer across multiple calls.
//   (b) Stack safety — the same function called 100 k times verifies no per-call stack growth from
//       alloca-in-loop-body (the brief's prior-bug). The alloca must be in the ENTRY block so it
//       is allocated once per call, not once per iteration.
//   (c) Escaping counter stays heap — a `var` returned via a closure still behaves correctly
//       (stack-promotion must not fire when the pointer escapes into a `MakeClosure`).
#[test]
fn test_scalar_var_cell_stack_promote_non_entry_block() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { while } from "std/iter"
import { range, for } from "std/iter"

// (a) correctness: 3-var backwards scan, mirrors RAPTOR getTrip structure.
// var i/lastPos/lastFound all land in a non-entry block after RC-release.
val scan = (n: Int32): Int32 =>
  var i = n
  var lastPos = i
  var lastFound: Int32 = -1
  while(() =>
    if i < 0 then
      false
    else
      val hi = i > 50
      if hi then lastFound = i
      val lo = i < lastPos
      if lo then lastPos = i
      i = i - 1
      true
  )
  return lastFound

print(toString(scan(100)))
print(toString(scan(49)))

// (b) stack-safety: 100k rounds with 101-iteration inner loop = 10.1M total loop steps.
// Stack overflow would occur here if alloca were placed inside the loop body (not entry block).
var total = 0
range(0, 100000).for(_ =>
  total = total + scan(100)
)
print(toString(total))

// (c) escaping counter must stay heap-allocated — must not corrupt independent counters.
val makeCounter = () =>
  var count = 0
  return () =>
    count = count + 1
    return count
val c = makeCounter()
val d = makeCounter()
print(toString(c()))
print(toString(c()))
print(toString(d()))
"#);
    // scan(100) = 51 (first i > 50 found descending from 100 is 51); scan(49) = -1 (none > 50).
    // 100k * 51 = 5100000.
    // Counters c,d independent: c→1, c→2, d→1.
    assert_eq!(output, vec!["51", "-1", "5100000", "1", "2", "1"]);
}

#[test]
fn test_scalar_match_native_compare_semantics_preserved() {
    // Native-compare correctness across the scalar families the fast path now covers: negative
    // literals against a WIDE scrutinee (must sign-extend, not zero-extend), unsigned scrutinees
    // (must zero-extend), floats, Boolean, and a binding arm with a guard.
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
val id = (a: Int64): Int64 => a
val neg = (n: Int64): String =>
  return match n
    is -1 => "minus-one"
    is -2 => "minus-two"
    is 0 => "zero"
    else => "other"
val u = (n: UInt8): Int32 =>
  return match n
    is 250 => 1
    is 0 => 2
    else => 3
val f = (x: Float64): Int32 =>
  return match x
    is 0.5 => 1
    is 2 => 2
    else => 3
val b = (v: Boolean): String =>
  return match v
    is true => "T"
    else => "F"
val g = (n: Int64): String =>
  return match n
    is 0 => "z"
    is m when m > 10 => "big"
    else => "small"
print("${neg(id(-1))} ${neg(id(-2))} ${neg(id(0))} ${neg(id(5))}")
print("${u(250).toString()}${u(0).toString()}${u(9).toString()}")
print("${f(0.5).toString()}${f(2.0).toString()}${f(9.0).toString()}")
print("${b(true)}${b(false)}")
print("${g(id(0))} ${g(id(99))} ${g(id(3))}")
"#);
    assert_eq!(
        out,
        vec!["minus-one minus-two zero other", "123", "123", "TF", "z big small"]
    );
}

#[test]
fn test_run_rejects_a_non_suite_argument() {
    let (ok, stderr) = run_test_human(
        r#"import { run } from "std/test"

run([1, 2])
"#,
    );
    assert!(!ok);
    assert!(stderr.contains("no matching overload"), "got:\n{}", stderr);
}

#[test]
fn bundled_toolchain_examples_match_system_cc_output() {
    let Some(tc) = bundled_toolchain_dir() else { return };
    for example in ["calc", "int-lit-types", "int-map", "overloading", "report"] {
        let main = workspace_root().join(format!("examples/{}/main.lin", example));
        assert_bundled_matches_system(&tc, &main, &format!("example_{}", example), true);
    }
}

#[test]
fn forced_bundled_linker_rejects_foreign_libraries_clearly() {
    if !cfg!(target_os = "linux") {
        return;
    }
    // No toolchain needed: the rejection happens before the toolchain is located.
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_bundled_foreign_{}.lin", id));
    let bin = ws.join(format!("target/lin_bundled_foreign_{}", id));
    fs::write(
        &src_path,
        r#"import foreign "examples/sdl/clib/libmathlib.a"
  val gcd: (Int32, Int32) => Int32
import { print } from "std/io"
print("unreachable")
"#,
    )
    .unwrap();
    let out = lin_cmd()
        .env("LIN_LINKER", "bundled")
        .args(["build", src_path.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .unwrap();
    let _ = fs::remove_file(&src_path);
    let _ = fs::remove_file(&bin);
    let msg = format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    assert!(!out.status.success());
    assert!(msg.contains("LIN_LINKER=bundled cannot be used"), "got:\n{msg}");
    assert!(msg.contains("import foreign"), "got:\n{msg}");
}

#[test]
fn missing_c_compiler_gives_actionable_error() {
    // System linker forced, nothing on PATH: the user must get an install hint, not
    // "No such file or directory (os error 2)".
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_no_cc_{}.lin", id));
    let bin = ws.join(format!("target/lin_no_cc_{}", id));
    fs::write(&src_path, "import { print } from \"std/io\"\nprint(\"hi\")\n").unwrap();
    let out = lin_cmd()
        .env("PATH", empty_path_dir())
        .env("LIN_LINKER", "system")
        .args(["build", src_path.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .unwrap();
    let _ = fs::remove_file(&src_path);
    let _ = fs::remove_file(&bin);
    let msg = format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    assert!(!out.status.success());
    assert!(msg.contains("no C compiler was found"), "got:\n{msg}");
    assert!(!msg.contains("os error"), "got:\n{msg}");
}

#[test]
fn test_val_fn_annotation_function_alias_and_anyval_thunks() {
    let out = run(r#"import { print } from "std/io"
val f: Function = (a: Int32): Int32 => a + 1
val a: () => AnyVal = () => 5
val b: () => AnyVal = () => "s"
val ts: (() => AnyVal)[] = [a, b]
print(f(1))
print(ts[0]())
print(ts[1]())
"#);
    assert_eq!(out, vec!["2", "5", "s"]);
}

#[test]
fn test_val_fn_annotation_function_typed_param_must_match_exactly() {
    for src in [
        "val apply: ((Int32) => Int32) => Int64 = (g: (Int64) => Int64) => g(5)\n",
        "val apply: ((Int32) => Int32) => Int64 = (g: (Int32) => Int64) => g(5)\n",
    ] {
        let err = run_expect_err(&format!("import {{ print }} from \"std/io\"\n{}print(1)\n", src));
        assert!(err.contains("function-typed parameters"), "got:\n{}", err);
    }
    let out = run(r#"import { print } from "std/io"
val apply: ((Int32) => Int32) => Int32 = (g: (Int32) => Int32) => g(5)
val inc: (Int32) => Int32 = (x) => x + 1
print(apply(inc))
"#);
    assert_eq!(out, vec!["6"]);
}

#[test]
fn test_exhaustiveness_genuine_gaps_still_error() {
    for src in [
        // missing discriminant variant (is arms)
        "type R = { \"type\": \"a\", \"v\": Int32 } | { \"type\": \"b\", \"w\": String }\nval f = (r: R): String =>\n  return match r\n    is { \"type\": \"a\", v } => \"a\"\n",
        // `is true` alone
        "val f = (x: Boolean | Null): String =>\n  return match x\n    is true => \"t\"\n    is Null => \"n\"\n",
        // missing arity
        "val f = (x: [Int32] | [Int32, Int32]): Int32 =>\n  return match x\n    is [a] => a\n",
    ] {
        let (ok, output) = check_source(src);
        assert!(!ok && output.contains("non-exhaustive"), "expected error for:\n{src}\ngot: {output}");
    }
}

#[test]
fn coalesce_right_operand_still_tail_calls_no_opt() {
    let out = run_no_opt(r#"import { print } from "std/io"
val lookup = (i: Int32): Int32 | Null => if i >= 10000000 then 42 else null
val find = (i: Int32): Int32 | Null => lookup(i) ?? find(i + 1)
print(find(0))
"#);
    assert_eq!(out, vec!["42"]);
}

#[test]
fn test_float_display_consistent() {
    // Issue #111: Float32 shows its shortest f32 round-trip decimal; whole floats keep `.0`
    // everywhere (scalar, interpolation, objects, maps, arrays, JSON).
    let out = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { toJson } from "std/json"
type P = { "x": Float32, "y": Float64 }
val a: Float32 = 0.1
val b: Float64 = 1.0
val c: Float32 = 2.0
val big: Float32 = 16777216.0
print(a)
print(toString(a))
print("i ${a} ${b} ${c}")
print(c)
print(big)
print(0.1)
print({ "a": 1.0, "b": a, "c": 0.1 })
print(toString({ "a": 1.0 }))
print({ "o": { "a": 1.0 } })
print([1.0, 2.5])
val fa: Float32[] = [0.1, 2.0]
print(fa)
val m: { String: Float64 } = { "k": 3.0 }
print(m)
val mf: { String: Float32 } = { "k": 0.1 }
print(mf)
val p: P = { "x": 0.1, "y": 2.0 }
print(p)
print(toJson({ "a": 1.0, "b": a }))
print(toJson(fa))
"#);
    assert_eq!(
        out,
        vec![
            "0.1",
            "0.1",
            "i 0.1 1.0 2.0",
            "2.0",
            "16777216.0",
            "0.1",
            r#"{"a": 1.0, "b": 0.1, "c": 0.1}"#,
            r#"{"a": 1.0}"#,
            r#"{"o": {"a": 1.0}}"#,
            "[1.0, 2.5]",
            "[0.1, 2.0]",
            r#"{"k": 3.0}"#,
            r#"{"k": 0.1}"#,
            r#"{"x": 0.1, "y": 2.0}"#,
            r#"{"a":1.0,"b":0.1}"#,
            "[0.1,2.0]",
        ]
    );
}

#[test]
fn test_float32_boxed_agrees_with_static() {
    // Issue #111 rework: boxing a Float32 is EXACT (TAG_FLOAT32, f32 bits). Only display formats it
    // at f32 precision, so every boxed (AnyVal / object / union) computation matches the static one.
    let out = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
val a: Float32 = 0.1
val a2z: Float32 = 0.0
val j: AnyVal = a
val o: AnyVal = { "x": a }
val n: Float32 | Null = a
print(a * 3.0)
print(j * 3.0)
print(o["x"] * 3.0)
print(a == 0.1)
print(j == 0.1)
print({ "x": a } == { "x": 0.1 })
print(a > 0.1)
print(j > 0.1)
print(o["x"] > 0.1)
print(j == a)
print(a < 0.2)
print(j < 0.2)
val r1 = match n
  is 0.1 => "lit"
  is Float32 => "f32"
  else => "null"
print(r1)
val r2 = match j
  is Float32 => "isf32"
  else => "no"
print(r2)
val un = (v: AnyVal): Float32 =>
  return match v
    is Float32 => v
    else => a2z
val back = un(j)
print(back == a)
print(back)
print(toString(n))
print("${n}")
val fa: Float32[] = [0.1, 0.2]
val ja: AnyVal = fa
print(ja[0] == a)
print(ja[0] * 3.0)
"#);
    assert_eq!(
        out,
        vec![
            // arithmetic: static == boxed == object field (all exact f32 widened to f64)
            "0.30000000447034836", "0.30000000447034836", "0.30000000447034836",
            // equality: Float32 0.1 is not the Float64 literal 0.1, boxed or not
            "false", "false", "false",
            // ordering
            "true", "true", "true", "true", "true", "true",
            // match on Float32 | Null: literal arm does not match, `is Float32` does
            "f32", "isf32",
            // round trip through AnyVal is lossless and displays as f32
            "true", "0.1", "0.1", "0.1",
            // flat Float32[] element vs scalar Float32 agree
            "true", "0.30000000447034836",
        ]
    );
}

/// #183: a `var` assigned in match arms and read after the match referenced an arm-local SSA temp
/// (codegen panic "Binary: undefined lhs temp"); the join now merges plain var slots with phis.
#[test]
fn test_match_arms_assign_var_read_after_183() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { for } from "std/iter"
type N = { "v": Int32, "next": N | Null }
val mkN = (v: Int32): N | Null => { "v": v, "next": null }
val f = (x: Int32 | Null): Int32 =>
  var c = 0
  match x
    is Null => c = 0
    is Int32 => c = x
  return c + 1
print(f(3))
print(f(null))
val g = (x: Int32 | Null): String =>
  var s = "init"
  match x
    is Null => s = "null"
    is Int32 when x > 5 => s = "big${x}"
    else => print("small")
  return s
print(g(null))
print(g(9))
print(g(2))
var sink = 0
[1, 2, 3].for(i =>
  val cur = mkN(i)
  var c = 0
  match cur
    is Null => c = 0
    is N => c = cur["v"]
  sink = sink + c)
print(sink)
"#);
    assert_eq!(output, vec!["4", "1", "null", "big9", "small", "init", "6"]);
}

/// #197 review: a bad escape in an object-type key, a string singleton type, an object pattern
/// key and an import path reports the escape error, not a generic one.
#[test]
fn test_invalid_escape_reported_in_type_and_pattern_positions() {
    for (src, what) in [
        ("type T = { \"a\\q\": Int32 }\n", "type key"),
        ("type T = \"a\\q\"\n", "string singleton type"),
        ("val f = (x: AnyVal) =>\n  match x\n    is { \"a\\q\": v } => v\n    else => 0\n", "pattern key"),
        ("import { z } from \"a\\q\"\n", "import path"),
    ] {
        let err = run_expect_err(src);
        assert!(err.contains("unknown escape sequence `\\q`"), "{what}: {err}");
    }
}

/// #295 review (4): declaration ids (`Name@<tag>`) are an internal identity; no diagnostic may show
/// them. Covers the generic-arity message, the recursive-map key message, and a recursive type that
/// reaches the error through an import.
#[test]
fn test_diagnostics_never_show_declaration_ids() {
    // Generic recursive alias used without its type argument: the FULL message, display name only.
    let err = run_expect_err("type Box<T> = { \"v\": T, \"self\": Box<T> | Null }\nval f = (b: Box): Int32 => 1\n");
    assert!(err.contains("Type 'Box' requires 1 type argument(s)"), "{err}");
    assert!(!err.contains('@'), "{err}");
    // Recursive map keyed by String indexed by Int32.
    let err = run_expect_err("type Tree = { String: Tree }\nval f = (t: Tree, k: Int32): Int32 => t[k]\n");
    assert!(err.contains("a `Tree` is keyed by `String`, but the key is `Int32`"), "{err}");
    assert!(!err.contains('@'), "{err}");
    // An imported recursive record in a mismatch diagnostic.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_diag_{}", id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("lib.lin"), "export type Node = { \"v\": Int32, \"next\": Node | Null }\nexport val one = (): Node => { \"v\": 1, \"next\": null }\n").unwrap();
    let main = dir.join("main.lin");
    fs::write(&main, "import { Node, one } from \"./lib\"\nval f = (n: Node): Int32 => n\nval g = (n: Node): Int32 => n[\"next\"][\"v\"]\nval x: Int32 = one()\n").unwrap();
    let out = lin_cmd().args(["check", main.to_str().unwrap()]).current_dir(&ws).output().unwrap();
    let _ = fs::remove_dir_all(&dir);
    let text = format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    assert!(!out.status.success(), "{text}");
    assert!(text.contains("Node"), "{text}");
    assert!(!text.contains('@'), "{text}");
}

#[test]
fn test_slot_store_cse_alias_escape_and_self_assign_stage8() {
    // Stage 8: one record-slot store (`Codegen::store_field_slot`) serves literal construction and
    // field writes. CSE aliases (read, write, read), two names for one record, a record stored into a
    // literal and mutated afterwards, self-assignment of heap / tagged / nullable-record slots (master
    // released the old value BEFORE the new one was retained: a use-after-free that printed garbage),
    // function-local records escaping through a union / closure / record field, and narrowed union
    // values written to heap and tagged slots.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { range, for } from "std/iter"

type Pt = { "x": Int32, "y": Int32 }
type Node = { "name": String, "tag": String | Null, "pt": Pt, "opt": Pt | Null, "xs": Int32[], "any": AnyVal }

val mk = (n: Int32): Node => { "name": "n${n}", "tag": null, "pt": { "x": n, "y": n }, "opt": null, "xs": [n], "any": n }

// CSE alias: a read, a write to the same field, a second read must see the write
val cse1 = (r: Node): String =>
  val a = r["name"]
  r["name"] = "changed"
  val b = r["name"]
  return "${a}/${b}"

// two names for one record: writes through one are visible through the other
val cse2 = (r: Node): String =>
  val alias = r
  val before = r["pt"]["x"]
  alias["pt"]["x"] = 99
  return "${before}/${r["pt"]["x"]}"

// record stored into a fresh literal, original mutated afterwards
val cse3 = (): String =>
  val orig: Pt = { "x": 1, "y": 2 }
  val w: { "f": Pt } = { "f": orig }
  orig["x"] = 50
  return "${w["f"]["x"]}"

// self assignment of heap / tagged / nullable-record slots (retain before release)
val selfAssign = (r: Node): String =>
  range(0, 50).for(i =>
    r["name"] = r["name"]
    r["xs"] = r["xs"]
    r["tag"] = r["tag"]
    r["any"] = r["any"]
    r["opt"] = r["opt"]
    r["pt"] = r["pt"]
  )
  return "${r["name"]} ${length(r["xs"])} ${toString(r["any"])}"

// escape: a function-local record leaves through a union, an array, a closure and a record field
val escUnion = (n: Int32): Pt | String =>
  val p: Pt = { "x": n, "y": n + 1 }
  return if n > 0 then p else "none"

val escClosure = (n: Int32): () => Int32 =>
  val p: Pt = { "x": n, "y": 7 }
  return () => p["x"] + p["y"]

val escField = (r: Node, n: Int32): Null =>
  val p: Pt = { "x": n, "y": n * 2 }
  r["opt"] = p
  r["pt"] = p
  null

// narrowed union value written to a heap field and a tagged field
val narrowSet = (r: Node, v: String | Int32): String =>
  if v is String then
    r["name"] = v
    r["tag"] = v
  else
    r["any"] = v
  return "${r["name"]} ${toString(r["tag"])} ${toString(r["any"])}"

val r = mk(3)
print(cse1(r))
print(cse2(r))
print(cse3())
print(selfAssign(mk(4)))
val u = escUnion(5)
print(toString(u))
val c = escClosure(6)
var acc: Int32 = 0
range(0, 3).for(i => acc = acc + c())
print(toString(acc))
val n2 = mk(8)
escField(n2, 9)
n2["pt"]["x"] = 1
print("${n2["opt"]["x"]} ${n2["pt"]["x"]}")
print(narrowSet(mk(1), "word"))
print(narrowSet(mk(2), 77))
var arr: Node[] = []
range(0, 5).for(i => push(arr, mk(i)))
arr[2]["name"] = "two"
arr[2]["pt"]["y"] = 20
print("${arr[2]["name"]} ${arr[2]["pt"]["y"]} ${arr[1]["name"]}")
"#);
    assert_eq!(
        output,
        vec![
            r#"n3/changed"#,
            r#"3/99"#,
            r#"50"#,
            r#"n4 1 4"#,
            r#"{"x": 5, "y": 6}"#,
            r#"39"#,
            r#"1 1"#,
            r#"word word 1"#,
            r#"n2 null 77"#,
            r#"two 20 n1"#,
        ]
    );
}

/// Review of #335 (7), DEFAULT build: the clone of a mutable module variable (or a captured `var`) is
/// not elided across a call that assigns it, which freed the value the read still pointed at.
#[test]
fn test_clone_of_a_mutable_slot_survives_a_call_that_assigns_it() {
    let global = r#"import { print } from "std/io"
var g: String | Int32 = "a${1}"
val set = () => g = 5
val f = (): Int32 =>
  val x = g
  set()
  print(x)
  return 0
f()
"#;
    let cell = r#"import { print } from "std/io"
val cellCase = (n: Int32): Int32 =>
  var v: String | Int32 = "c${n}"
  val set = () => v = 7
  val x = v
  set()
  print(x)
  return 0
cellCase(1)
"#;
    for (src, want) in [(global, "a1"), (cell, "c1")] {
        for asan in [false, true] {
            if let Some(output) = run_asan_case(src, asan, false) {
                assert_eq!(output, vec![want], " asan={asan}\n{src}");
            }
        }
    }
}

/// Review of #336, default build: the borrowed read of a mutable module slot / cell must stay valid across
/// every way of assigning it. Each case is run with and without ASan.
#[test]
fn test_borrowed_read_of_a_mutable_variable_survives_every_assigning_call() {
    // (1) an import stores a closure that assigns the variable and runs it from a call with no code argument
    let lib = r#"export var cb: () => String | Int32 = () => 0
export val on = (f: () => String | Int32): Null =>
  cb = f
  null
export val fire = (): String | Int32 => cb()
"#;
    let imported = r#"import { print } from "std/io"
import { on, fire } from "./{LIB}"
var g: String | Int32 = "a${1}"
on(() => g = 5)
val f = (): Int32 =>
  val x = g
  fire()
  print(x)
  return 0
f()
"#;
    // (2) an alias (a `val` binding of the read) between the read and the clone
    let alias = r#"import { print } from "std/io"
var g: String | Int32 = "b${1}"
val set = () => g = 5
val f = (): Int32 =>
  val x = g
  val y = x
  set()
  print(y)
  return 0
f()
"#;
    // (3) a plain refcounted global and a captured cell: the retain/release pair of the owning read
    let plain_global = r#"import { print } from "std/io"
var g: String = "c${1}"
val set = () => g = "d${2}"
val f = (): Int32 =>
  val x = g
  set()
  print(x)
  return 0
f()
"#;
    let plain_cell = r#"import { print } from "std/io"
val run = (n: Int32): Int32 =>
  var v: String = "e${n}"
  val set = () => v = "f${n}"
  val x = v
  set()
  print(x)
  return 0
run(1)
"#;
    let cases: [(&str, Option<&str>, &str); 4] =
        [(imported, Some(lib), "a1"), (alias, None, "b1"), (plain_global, None, "c1"), (plain_cell, None, "e1")];
    for (src, l, want) in cases {
        for asan in [false, true] {
            if let Some(output) = run_asan_case_lib(src, l, asan, false) {
                assert_eq!(output, vec![want], " asan={asan}\n{src}");
            }
        }
    }
}

/// Review of #340 (1): a `fresh` tail-call argument that equals an ENTRY pointer owns its own +1, so the next back-edge
/// must still drop it (the entry guard applies only to values merely borrowed from the caller). Counted with ASan's
/// leak detector over many runs: a leaked reference keeps one array alive per run.
#[test]
fn test_tail_call_fresh_arg_equal_to_an_entry_pointer_is_released() {
    let src = r#"import { print } from "std/io"
import { length } from "std/array"
import { for, range } from "std/iter"
val f = (a: Int32[], b: Int32[][], n: Int32): Int32 =>
  return if n == 0 then length(a) + length(b)
  else
    val q = b[0]
    f(q, b, n - 1)
val run = (k: Int32): Int32 =>
  val o: Int32[][] = [[k, 2], [3]]
  return f(o[0], o, 5)
range(0, 200).for(i => run(i))
print("done")
"#;
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, vec!["done"]);
    }
}

/// #344: a read of a map / record held in a mutable module slot or a captured cell must not be reused
/// across a call that assigns the variable (`redundant_read` aliased the two `GlobalValGet`s and kept the
/// first `Index` / `FieldGet` available). Covers global map + record, a cell, an import that runs a stored
/// closure which assigns the variable, and a loop. Run with and without ASan.
#[test]
fn test_issue_344_repeated_read_of_a_mutable_variable_is_not_reused_across_an_assigning_call() {
    let global = r#"import { print } from "std/io"
var m: { String: Int64 } = {"a": 1}
type P = { "x": Int64, "y": Int64 }
var p: P = { "x": 1, "y": 2 }
val swap = () =>
  m = {"a": 5}
  p = { "x": 10, "y": 20 }
val f = () =>
  val a = m["a"]
  val b = p["x"]
  swap()
  print(a)
  print(m["a"])
  print(b)
  print(p["x"])
f()
"#;
    let cell = r#"import { print } from "std/io"
val run = (n: Int64): Int64 =>
  var c: { String: Int64 } = {"a": n}
  val set = () => c = {"a": n + 4}
  val a = c["a"]
  set()
  print(a)
  print(c["a"])
  return 0
run(1)
"#;
    let lib = r#"export var cb: () => Int64 = () => 0
export val on = (f: () => Int64): Null =>
  cb = f
  null
export val fire = (): Int64 => cb()
"#;
    let imported = r#"import { print } from "std/io"
import { on, fire } from "./{LIB}"
var m: { String: Int64 } = {"a": 1}
on(() =>
  m = {"a": 5}
  return 0
)
val f = () =>
  val a = m["a"]
  fire()
  print(a)
  return print(m["a"])
f()
"#;
    let looped = r#"import { print } from "std/io"
import { range, for } from "std/iter"
var m: { String: Int64 } = {"a": 1}
var n: Int64 = 1
val bump = () =>
  n = n + 1
  m = {"a": n}
val f = () =>
  range(0, 3).for(i =>
    val before = m["a"]
    bump()
    print(before)
    print(m["a"])
  )
f()
"#;
    let cases: [(&str, Option<&str>, Vec<&str>); 4] = [
        (global, None, vec!["1", "5", "1", "10"]),
        (cell, None, vec!["1", "5"]),
        (imported, Some(lib), vec!["1", "5"]),
        (looped, None, vec!["1", "2", "2", "3", "3", "4"]),
    ];
    for (src, l, want) in cases {
        for asan in [false, true] {
            if let Some(output) = run_asan_case_lib(src, l, asan, false) {
                assert_eq!(output, want, " asan={asan}\n{src}");
            }
        }
    }
}

#[test]
fn test_anyval_function_too_few_args_is_a_checker_error() {
    // #347: params + return all AnyVal used to bypass the arity check (garbage read / segfault).
    for call in ["id()", "h3(1)", "h3(1, 2)"] {
        let out = run_expect_err(&format!(
            "import {{ print }} from \"std/io\"\n\
             val id = (a: AnyVal): AnyVal => a\n\
             val h3 = (a: AnyVal, b: AnyVal, c: AnyVal): AnyVal => c\n\
             print(\"${{{call}}}\")\n"
        ));
        assert!(out.contains("Too few arguments"), "{call}: got: {out}");
    }
}

#[test]
fn test_type_variable_callee_arity_mismatch_is_a_user_error() {
    // `f` is a type variable at check time; the 2-param argument is only seen after
    // specialisation. That must be a normal diagnostic, not a panic or a garbage read.
    let out = run_expect_err(
        r#"
import { print } from "std/io"
val call1 = (f) => f(1)
val two = (a: Int32, b: Int32): Int32 => a + b
print("${call1(two)}")
"#,
    );
    assert!(out.contains("Too few arguments: expected at least 2, got 1"), "got: {out}");
    assert!(!out.contains("panicked"), "got: {out}");
}

#[test]
fn test_defaulted_anyval_function_too_many_args_is_a_checker_error() {
    let out = run_expect_err(
        "import { print } from \"std/io\"\nval d = (a: AnyVal = null): AnyVal => a\nprint(\"${d(1, 2)}\")\n",
    );
    assert!(out.contains("Too many arguments"), "got: {out}");
}

#[test]
fn lin_version_rejects_a_malformed_version() {
    let out = Command::new(lin_bin()).args(["version", "1.3"]).output().expect("failed to invoke lin");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a version"));
}

#[test]
fn test_emitter_is_typed_by_payload_and_state() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { emitter, send, drain, stop, Emitter } from "std/event"

val sink: Emitter<Int32, Int32> = emitter((x: Int32, n: Int32): Int32 => n + x, 0, 0)
send(sink, 4)
send(sink, 6)
val total: Int32 | Error = drain(sink, 0)
stop(sink)
print(toString(total))
"#);
    assert_eq!(out, vec!["10"]);
    let bad = run_expect_err(r#"import { emitter, send } from "std/event"
val sink = emitter((x: Int32, n: Int32): Int32 => n + x, 0, 0)
send(sink, "not an int")
"#);
    assert!(bad.contains("Int32"), "{bad}");
}

/// #454 follow-up: `std/test` discriminates its assertion and result records with `is Fail` /
/// `match ... is Fail` / `is TestPass` / `is TestFail` / `is TestSkip` (the `x["type"] == ...` workaround for #455 is
/// gone). A failing assertion that carries `null` expected/actual fields, and one that carries
/// real pairs, must both be reported as failures, and the pass/fail counts must be exact.
#[test]
fn test_std_test_reports_failures_via_is_checks() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { expect, toBe, toSatisfy, test, suite, report } from "std/test"

val s = suite("is-checks", [
  test("passes", () => [expect(1).toBe(1)]),
  test("fails with a pair", () => [expect(1).toBe(2)]),
  test("fails with null fields", () => [expect(5).toSatisfy(x => false)]),
  test("passes again", () => [expect("a").toBe("a")])
])
val failures = report(s)
print("failures=${toString(failures)}")
"#);
    assert!(out.iter().any(|l| l == "2 failed, 2 passed"), "{out:?}");
    assert!(out.iter().any(|l| l == "  FAIL  fails with a pair"), "{out:?}");
    assert!(out.iter().any(|l| l == "  FAIL  fails with null fields"), "{out:?}");
    assert!(out.iter().any(|l| l == "  ok  passes again"), "{out:?}");
    assert_eq!(out.last().map(String::as_str), Some("failures=2"));
}

/// #477 review: the stdlib exemption for a function-containing value reaching an `AnyVal` parameter is a NAMED allowlist of
/// pure observers (`length`, `toString`, `print`, ...). A std function that returns or forwards its `AnyVal` argument
/// (`unwrapOr`, `request`) must still reject it, or the closure is called back with unchecked arguments / sent to another thread.
#[test]
fn test_a_std_function_that_forwards_its_anyval_rejects_a_function_containing_value() {
    let unwrap = run_expect_err(r#"import { print } from "std/io"
import { jq } from "std/jq"
val hs = jq([(y: Int32): Int32 => y + 1], ".")
print("unreachable")
"#);
    assert!(unwrap.contains("Argument 1 has type ((Int32) => Int32)[], expected AnyVal"), "unexpected error: {unwrap}");
    let request = run_expect_err(r#"import { print } from "std/io"
import { worker, request, close } from "std/async"
val cb = (y: Int32): Int32 => y + 1
val w = worker((msg: AnyVal): AnyVal => msg, () => null)
val r = request(w, { "cb": cb })
close(w)
print("unreachable")
"#);
    // With a typed `request` (ADR-040) the closure-carrying record cannot reach the worker's
    // `AnyVal` message either: it is rejected against the handle's message type.
    assert!(
        request.contains("expected AnyVal") || request.contains(r#"expected Worker<{ "cb": (Int32) => Int32 }, AnyVal>"#),
        "unexpected error: {request}"
    );
}

/// #491 review: a `match` on a raw sum builds one boxed copy for its schema walks, owned by the
/// match's scope. An `x is R` after that scope (here: the match sits in an `if` branch) must not reuse
/// that already-released box; it read freed memory and answered `false`.
#[test]
fn test_is_after_branch_local_match_does_not_reuse_its_released_box() {
    let src = format!(
        "{SUM_491_TYPES}{}",
        r#"val g = (r: TestResult, c: Boolean): Boolean =>
  val a = if c then (match r
    is TestFail => true
    else => false) else false
  return a && r is TestFail
print(toString(g(mk("a", [f]), true)))
print(toString(g(mk("a", [f]), false)))
print(toString(g(mk("s", []), true)))
"#
    );
    let expected = vec!["true", "false", "false"];
    assert_eq!(run(&src), expected);
    if let Some(output) = run_asan_case(&src, true, true) {
        assert_eq!(output, expected);
    }
}

/// #525 review round 5: an integer of at most 24 bits with a `Float32` is typed `Float32` by the
/// checker (`widen_int_float`), so codegen must compute in `float`, not `double`. Computing in
/// `double` and boxing with `lin_box_float32(float)` was an LLVM signature mismatch, which
/// `(n + 1) * f` with `n = UInt8` reached once the literal adopted `UInt8`. Every int width, every
/// arithmetic op, both operand orders, and an unsigned int that must convert as unsigned.
#[test]
fn test_int_float32_mixed_arith_all_widths() {
    let types = ["Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32", "UInt64"];
    let mut src = String::from("import { print } from \"std/io\"\nval f: Float32 = 2.5\n");
    for t in types {
        let v = t.to_lowercase();
        src.push_str(&format!("val {v}: {t} = 5\n"));
        src.push_str(&format!(
            "print(\"{t} ${{{v} + f}} ${{{v} - f}} ${{{v} * f}} ${{{v} / f}} ${{f + {v}}} ${{f - {v}}} ${{f * {v}}} ${{f / {v}}} ${{{v} < f}}\")\n"
        ));
    }
    src.push_str(
        r#"val scale = (n: Number, g: Float32) => (n + 1) * g
val b: UInt8 = 3
print(scale(b, 1.5))
val gen = (n: Number, m: Number) => (n + 1) * m
val i8: Int8 = 3
print(gen(i8, f))
val u: UInt8 = 250
print(u + f)
"#,
    );
    let mut expected: Vec<String> = types
        .iter()
        .map(|t| format!("{t} 7.5 2.5 12.5 2.0 7.5 -2.5 12.5 0.5 false"))
        .collect();
    expected.extend(["6.0", "10.0", "252.5"].map(String::from));
    assert_eq!(run(&src), expected);
}

/// ADR-030: `unwrapOr` is `<T, D>(T | Error | Null, D): T | D`, so its result is the success type when the default
/// is a `T`, and `T | D` otherwise (a `null` default gives `T | Null`, as before the retyping).
#[test]
fn test_unwrapor_is_typed_as_the_success_type() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { unwrapOr, error } from "std/object"
val parse = (s: String): Int32 | Error => if s == "1" then 1 else error("bad")
val m: { String: String } = { "a": "x" }
val n = parse("1").unwrapOr(9)
val d = parse("2").unwrapOr(9)
val s = m["b"].unwrapOr("anon")
val j: AnyVal = 5
val w = parse("2").unwrapOr("none")
print(toString(n + d))
print(s)
print(toString(j.unwrapOr(0)))
print(toString(w))
"#;
    assert_eq!(run(src), vec!["10", "anon", "5", "none"]);
    let err = run_expect_err(r#"import { unwrapOr, error } from "std/object"
val parse = (s: String): Int32 | Error => if s == "1" then 1 else error("bad")
val n: Int32 = parse("2").unwrapOr("none")
"#);
    assert!(err.contains("Int32 | String"), "expected the result to be typed Int32 | String: {err}");
}

/// ADR-030 review (u7, u8): over an `AnyVal` receiver `unwrapOr`'s result is `AnyVal | D`. Into an `Int32`
/// slot with an `Int32` default that is a checked unbox (ADR-009), so a `String` behind the key is a clear
/// runtime fault (it used to be read as an integer, then segfault); into a `String` slot with an `Int32`
/// default it is a compile error, because the default's arm is not a `String`.
#[test]
fn test_unwrapor_over_anyval_does_not_launder_into_a_concrete_slot() {
    let e = run_expecting_fault(r#"import { print } from "std/io"
import { unwrapOr } from "std/object"
import { range, for } from "std/iter"
val run = (j: AnyVal) =>
  val b: Int32 = j["b"].unwrapOr(5)
  print(b * 2)
  var t = 0
  range(0, 3).for(i =>
    t = t + j["b"].unwrapOr(1))
  print(t)
  val a: Int32 = j["a"].unwrapOr(5)
  print(a * 2)
run({ "a": "str", "b": 41 })
"#);
    assert!(e.contains("AnyVal value used as Int32 is String"), "{e}");
    let out = run_failing_binary_stdout(r#"import { print } from "std/io"
import { unwrapOr } from "std/object"
import { range, for } from "std/iter"
val run = (j: AnyVal) =>
  val b: Int32 = j["b"].unwrapOr(5)
  print(b * 2)
  var t = 0
  range(0, 3).for(i =>
    t = t + j["b"].unwrapOr(1))
  print(t)
  val a: Int32 = j["a"].unwrapOr(5)
  print(a * 2)
run({ "a": "str", "b": 41 })
"#);
    assert_eq!(out, "82\n123\n");
    let err = run_expect_err(r#"import { print } from "std/io"
import { unwrapOr } from "std/object"
val run = (j: AnyVal) =>
  val q: String = j["b"].unwrapOr(5)
  return print(q)
run({ "a": "str", "b": 41 })
"#);
    assert!(err.contains("AnyVal | Int32"), "expected the AnyVal | Int32 result to be rejected: {err}");
}

/// ADR-009 (#536, u9): an `AnyVal` value crossing into a concretely typed slot (a parameter, an
/// annotated `val`, a generic bound to `AnyVal` returned into an `Int32`) is a checked unbox: a value of the
/// wrong kind is a clear runtime fault instead of its payload being read as an integer.
#[test]
fn test_anyval_into_a_typed_slot_is_a_checked_unbox() {
    let prelude = "import { print } from \"std/io\"\nval dbl = (x: Int32): Int32 => x * 2\nval id = <T>(x: T, d: T): T => x\n";
    let e = run_expecting_fault(&format!("{prelude}val run = (j: AnyVal) =>\n  return print(dbl(j[\"a\"]))\nrun({{ \"a\": \"str\" }})\n"));
    assert!(e.contains("AnyVal value used as Int32 is String"), "{e}");
    let e = run_expecting_fault(&format!("{prelude}val run = (j: AnyVal) =>\n  val b: Int32 = id(j[\"a\"], 5)\n  return print(b * 2)\nrun({{ \"a\": \"str\" }})\n"));
    assert!(e.contains("AnyVal value used as Int32 is String"), "{e}");
    let e = run_expecting_fault(&format!("{prelude}val s = (x: String): String => x\nval run = (j: AnyVal) =>\n  return print(s(j[\"a\"]))\nrun({{ \"a\": 41 }})\n"));
    assert!(e.contains("AnyVal value used as String is Int32"), "{e}");
    let e = run_expecting_fault(&format!("{prelude}val run = (j: AnyVal) =>\n  return print(dbl(j[\"missing\"]))\nrun({{ \"a\": 1 }})\n"));
    assert!(e.contains("AnyVal value used as Int32 is Null"), "{e}");
    let e = run_expecting_fault(&format!("{prelude}val b8 = (x: UInt8): UInt8 => x\nval run = (j: AnyVal) =>\n  return print(b8(j[\"a\"]))\nrun({{ \"a\": 300 }})\n"));
    assert!(e.contains("AnyVal value used as UInt8 is the integer 300"), "{e}");
    // The valid encodings still convert: another integer width that fits, an integer into a float, a
    // packed record into an object type.
    let ok = run(&format!("{prelude}val f = (x: Float64): Float64 => x\nval i64 = (x: Int64): Int64 => x\nval b8 = (x: UInt8): UInt8 => x\nval run = (j: AnyVal) =>\n  print(dbl(j[\"a\"]))\n  print(f(j[\"a\"]))\n  print(i64(j[\"a\"]))\n  print(b8(j[\"a\"]))\n  return print(f(j[\"f\"]))\nrun({{ \"a\": 21, \"f\": 1.5 }})\n"));
    assert_eq!(ok, vec!["42", "21.0", "21", "21", "1.5"]);
}

/// #529 round 6: converting an inferred `if`'s record/array literal does not retype the whole `if` as
/// the slot type, so a branch that does not fit (`else null` against `P`, a `String[]` against `Int32[]`)
/// is still a compile error, as on master.
#[test]
fn test_converted_if_branch_does_not_hide_a_mismatched_branch() {
    let pre = "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\ntype P = { \"x\": Int32 }\n";
    let cases = [
        (
            "val go = (j: AnyVal, c: Int32): Int32 =>\n  val p: P = if c == 1 then { \"x\": j[\"a\"] } else null\n  return p[\"x\"] + 1\nprint(toString(go({ \"a\": 5 }, 0)))\n",
            "Expected type P, got",
        ),
        (
            "val mk = (j: AnyVal, c: Int32): P => if c == 1 then { \"x\": j[\"a\"] } else null\nprint(toString(mk({ \"a\": 5 }, 0)[\"x\"] + 1))\n",
            "Expected type P, got",
        ),
        (
            "val go = (j: AnyVal, c: Int32, names: String[]): Int32 =>\n  val xs: Int32[] = if c == 1 then [j[\"a\"]] else names\n  return xs[0] + 1\nprint(toString(go({ \"a\": 5 }, 0, [\"a\", \"b\"])))\n",
            "Expected type Int32[], got",
        ),
    ];
    for (body, want) in cases {
        let err = run_expect_err(&format!("{pre}{body}"));
        assert!(err.contains(want), "{body}\n{err}");
    }
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_checker_1() {
    run_cases(&[
        ("test_pattern_matching_is", r####"import { print } from "std/io"

val describe = (input: AnyVal): String =>
  return match input
    is Null => "null"
    is Int32 => "int"
    is String => "string"
    else => "other"

print(describe(null))
print(describe(42))
print(describe("hi"))
print(describe(true))
"####, &["null", "int", "string", "other"]),
        ("test_if_expressions", r####"import { print } from "std/io"

val a = if true then "yes" else "no"
print(a)

val b = if false then "yes" else "no"
print(b)

val x = 10
val c = if x > 5 then
  "big"
else
  "small"
print(c)
"####, &["yes", "no", "big"]),
        ("test_if_without_else", r####"import { print } from "std/io"

val arr: Int32[] = []
if true then print("ran")
if false then print("skipped")
print("done")
"####, &["ran", "done"]),
        ("test_is_has_as_boolean_expressions", r####"import { print } from "std/io"
import { toString } from "std/string"

val person = { "name": "Bob", "age": 42 }
val hasName = person has { name }
print(toString(hasName))
val isNull = null is Null
print(toString(isNull))
val isStr = "hello" is String
print(toString(isStr))
val isInt = "hello" is Int32
print(toString(isInt))
"####, &["true", "true", "true", "false"]),
        // Concrete (non-generic) `is Int32` must still work — the fix must not disturb the
        // ordinary scalar tag-check path.
        ("test_is_concrete_int32_still_works", r####"import { print } from "std/io"
import { toString } from "std/string"

val concreteIsT = (v: Int32 | Null, d: Int32): Int32 =>
  return match v
    is Int32 => v
    else => d

val run = (): Null =>
  print(toString(concreteIsT(7, -1)))
  print(toString(concreteIsT(null, -1)))

run()
"####, &["7", "-1"]),
        ("test_float_ieee754", r####"import { print } from "std/io"
import { toString } from "std/string"

val inf = 1.0 / 0.0
print(toString(inf))
val neg_inf = -1.0 / 0.0
print(toString(neg_inf))
val nan = 0.0 / 0.0
print(toString(nan))
"####, &["inf", "-inf", "NaN"]),
        // ── Integer-literal union types ─────────────────────────────────────────────────────────────────
        // `type DaysOfWeek = 0 | 1 | 2 | 3 | 4 | 5 | 6` — basic round-trip: assign a member value,
        // pass to a function, match exhaustively, get the right result.
        ("test_int_lit_type_member_ok", r####"import { print } from "std/io"

type DaysOfWeek = 0 | 1 | 2 | 3 | 4 | 5 | 6

val dayName = (d: DaysOfWeek): String =>
  return match d
    is 0 => "Sunday"
    is 1 => "Monday"
    is 2 => "Tuesday"
    is 3 => "Wednesday"
    is 4 => "Thursday"
    is 5 => "Friday"
    is 6 => "Saturday"

val today: DaysOfWeek = 3
print(dayName(today))
"####, &["Wednesday"]),
        // Float constants land in .rodata and, with a non-PIC reloc model, emit
        // R_X86_64_32S absolute relocations that the system `cc`'s default PIE link
        // rejects ("can not be used when making a PIE object"). Codegen uses RelocMode::PIC
        // so this links. A function returning different float arrays per branch is the
        // shape that reliably surfaced it. Regression for the PIE link failure.
        ("test_float_constants_link_under_pie", r####"import { print } from "std/io"
import { toString } from "std/string"

val pick = (k: Int32): Float64[] =>
  return if k == 1 then [0.5, 1.5]
  else if k == 2 then [2.5, 3.5]
  else [0.0, 0.0]

print(toString(pick(1)[0]))
print(toString(pick(2)[1]))
print(toString(pick(9)[0]))
"####, &["0.5", "3.5", "0.0"]),
        ("test_tco_in_match", r####"import { print } from "std/io"

val countdown = (n: Int32): String =>
  return match n
    is 0 => "done"
    else => countdown(n - 1)

print(countdown(50000))
"####, &["done"]),
        ("test_bitwise_basic_ops", r####"import { print } from "std/io"
import { toString } from "std/string"

print(toString(5 & 3))
print(toString(5 | 2))
print(toString(5 ^ 1))
print(toString(1 << 4))
print(toString(256 >> 2))
print(toString(~0))
"####, &["1", "7", "4", "16", "64", "-1"]),
        ("test_bitwise_precedence", r####"import { print } from "std/io"
import { toString } from "std/string"

// & binds tighter than |  =>  1 | (2 & 3) == 1 | 2 == 3
print(toString(1 | 2 & 3))
// shift looser than +  =>  (1 + 1) << 2 == 8
print(toString(1 + 1 << 2))
// hex masking
print(toString(0xFF & 0x0F))
"####, &["3", "8", "15"]),
        // The NAL-type extraction example from spec §27.2.
        ("test_bitwise_nal_masking", r####"import { print } from "std/io"
import { toString } from "std/string"

val header = 0x67
print(toString(header & 0x1F))
"####, &["7"]),
        // `^` binds between `&` and `|`:  1 | 6 ^ 3 & 2  ==  1 | (6 ^ (3 & 2))  ==  1 | (6 ^ 2)  ==  1 | 4  ==  5
        ("test_bitwise_xor_precedence", r####"import { print } from "std/io"
import { toString } from "std/string"

print(toString(1 | 6 ^ 3 & 2))
"####, &["5"]),
        // Left of type `T | Null | Error` holding an Error value: `??` yields the Error, NOT the
        // default. Lin's value-based error convention stays explicit.
        ("test_coalesce_error_passes_through", r####"import { print } from "std/io"
type Trip = { "id": Int32 }

val lookup = (k: String): Trip | Null | Error =>
  return if k == "bad" then { "type": "error", "message": "nope" }
  else if k == "miss" then null
  else { "id": 42 }

val onError = lookup("bad") ?? { "id": 0 }
match onError
  is Error => print("error: ${onError["message"]}")
  has { id } => print("value: ${id}")
  else => print("other")

val onMiss = lookup("miss") ?? { "id": 0 }
match onMiss
  is Error => print("error")
  has { id } => print("default: ${id}")
  else => print("other")
"####, &["error: nope", "default: 0"]),
        // `a ?? (b || c)` is legal (the logical op is parenthesised) and runs.
        ("test_coalesce_parenthesized_logical_rhs", r####"import { print } from "std/io"
val y: Boolean | Null = null
val z = y ?? (false || true)
print("${z}")
"####, &["true"]),
        // `!(v is Int32)` — else-branch (condition false) means `v is Int32` was true → v: Int32.
        // Also: `v is Int32 && v > 0` — then-branch knows v: Int32.
        // Before this fix both failed to type-check.
        ("test_compound_not_negation_narrows_is_type", r####"import { print } from "std/io"
import { toString } from "std/string"
type U = Int32 | String
val h1 = (v: U): Int32 =>
  return if !(v is Int32) then 0 else v
val h2 = (v: U): Int32 =>
  return if v is Int32 && v > 0 then v else 0
print(toString(h1(42)))
print(toString(h1("hello")))
print(toString(h2(10)))
print(toString(h2(0 - 5)))
"####, &["42", "0", "10", "0"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_checker_2() {
    run_cases(&[
        ("test_pattern_matching_has", r####"import { print } from "std/io"

val describe = (input: AnyVal): String =>
  return match input
    has { name, age } when age > 30 => "old: ${name}"
    has { name } => "young: ${name}"
    else => "other"

print(describe({ "name": "Bob", "age": 42 }))
print(describe({ "name": "Alice", "age": 20 }))
print(describe("hello"))
"####, &["old: Bob", "young: Alice", "other"]),
        ("test_if_block_branches", r####"import { print } from "std/io"

val x = 10
val result = if x > 5 then
  val prefix = "bi"
  "${prefix}g"
else
  val prefix = "sm"
  "${prefix}all"
print(result)
"####, &["big"]),
        // A `Float32` value (`f32FromBe` → LLVM `float`) returned where the function declares `Float64`
        // (LLVM `double`) must be `fpext`'d at the return. Previously NO coercion was inserted on the
        // scalar return path (`type_repr_differs` only covers the union/AnyVal box boundary, not a scalar
        // numeric width change), so codegen emitted invalid LLVM (a `float` operand where the signature
        // declares `double`) and the verifier aborted. The fix checks `scalar_numeric_repr_differs` on
        // the return path too, mirroring the binding/slot store — codegen's numeric arm emits the fpext.
        ("test_scalar_float32_widening_return", r####"import { print } from "std/io"
import { toString } from "std/string"
import { f32FromBe } from "std/bytes"
val read = (b: UInt8[]): Float64 =>
  return f32FromBe(b, 0)
val buf: UInt8[] = [63, 0, 0, 0]
print(read(buf).toString())  // 0.5
"####, &["0.5"]),
        // Regression: a `val` whose RHS is a self-recursive call, inside a `match` arm body
        // that is checked bidirectionally against a string-literal-discriminated union, used to
        // be mis-marked a TAIL call. TCO then replaced the call with a loop back-edge, leaving
        // its result temp undefined while the (live) inner `match` still read it — a codegen
        // "undefined lhs temp" crash. The call is NOT in tail position (its value is consumed),
        // so it must be a plain call. A recursive tree evaluator exercises exactly this shape.
        ("test_non_tail_self_call_in_discriminated_match_arm", r####"import { print } from "std/io"
import { toString } from "std/string"

type Num = { "kind": "num", "value": Int32 }
type Bin = { "kind": "bin", "op": String, "left": Expr, "right": Expr }
type Expr = Num | Bin

type Failure = { "type": "failure", "error": String }
type EvalSuccess = { "type": "success", "value": Int32 }
type Evaluated = EvalSuccess | Failure

val fail = (msg: String): Failure => { "type": "failure", "error": msg }

val apply = (op: String, a: Int32, b: Int32): Evaluated =>
  return if op == "+" then { "type": "success", "value": a + b }
  else if op == "*" then { "type": "success", "value": a * b }
  else if b == 0 then fail("division by zero")
  else { "type": "success", "value": a / b }

val evalNode = (node: Expr): Evaluated =>
  return match node
    is Num => { "type": "success", "value": node["value"] }
    is Bin =>
      val left = evalNode(node["left"])
      match left
        is EvalSuccess =>
          val right = evalNode(node["right"])
          match right
            is EvalSuccess => apply(node["op"], left["value"], right["value"])
            else => right
        else => left

val tree: Expr = { "kind": "bin", "op": "*", "left": { "kind": "bin", "op": "+", "left": { "kind": "num", "value": 2 }, "right": { "kind": "num", "value": 3 } }, "right": { "kind": "num", "value": 4 } }

match evalNode(tree)
  has { "type": "success", value } => print("= ${toString(value)}")
  else => print("error")
"####, &["= 20"]),
        // The default's type `D` is INDEPENDENT of the element type `T`: `at(ints, i, "x")` over an
        // `Int32[]` is `Int32 | String`. Both arms must survive monomorphization (a flat-scalar element
        // vs a boxed string default in one phi) and dispatch correctly at runtime.
        ("test_at_independent_default_type_t_or_d", r####"import { at } from "std/array"
import { print } from "std/io"
import { toString } from "std/string"

val ints: Int32[] = [10, 20, 30]
val present = ints.at(1, "n/a")
match present
  is String => print("then-str")
  else => print("then-int")
val fallback = ints.at(9, "n/a")
match fallback
  is String => print(toString(fallback))
  else => print("else-int")
"####, &["then-int", "n/a"]),
        // std/number toUInt8 truncates a wider integer to a byte (two's-complement / `as`).
        ("test_to_uint8_narrowing", r####"import { print } from "std/io"
import { toString } from "std/string"
import { toUInt8 } from "std/number"

val v: UInt32 = 0x11223344
print(toString(toUInt8((v >> 24) & 0xFF)))   // 17 (0x11)
print(toString(toUInt8(0x1FF)))               // 255 (truncated)
print(toString(toUInt8(256)))                 // 0 (wraps)
"####, &["17", "255", "0"]),
        // is-narrowing of an AnyVal value into a concrete branch still compiles + runs.
        ("test_is_narrowing_still_works", r####"import { print } from "std/io"
val pick = (j: AnyVal): String =>
  return if j is String then j else "not-a-string"
print(pick("hi"))
print(pick(42))
"####, &["hi", "not-a-string"]),
        ("test_val_fn_annotation_self_and_mutual_recursion_keep_tco", r####"import { print } from "std/io"
val loop: (Int32, Int32) => Int64 = (n, acc) => if n == 0 then acc else loop(n - 1, acc + 1)
val wl: (Int8, Int32) => Int64 = (n: Int32, acc: Int32): Int64 => if n == 0 then acc else wl(0, acc + 1)
val isEven: (Int32) => Boolean = (n) => if n == 0 then true else isOdd(n - 1)
val isOdd: (Int32) => Boolean = (n: Int32): Boolean => if n == 0 then false else isEven(n - 1)
print(loop(10000000, 0))
print(wl(5, 0))
print(isEven(10))
"####, &["10000000", "1", "true"]),
        // ---------------------------------------------------------------------------
        // #109: exhaustiveness for discriminated unions (is/has), Boolean literals, tuple arities
        // ---------------------------------------------------------------------------
        ("test_spec_section19_has_arms_exhaustive_and_run", r####"import { print } from "std/io"
type Result<T, E> =
  | { "type": "success", "value": T }
  | { "type": "failure", "error": E }
val divide = (a: Float64, b: Float64): Result<Float64, String> =>
  return if b == 0.0 then {
    "type": "failure",
    "error": "Cannot divide by zero"
  }
  else {
    "type": "success",
    "value": a / b
  }
val message = match divide(10.0, 2.0)
  has { "type": "success", value } =>
    "Result: ${value}"

  has { "type": "failure", error } =>
    "Error: ${error}"
print(message)
"####, &["Result: 5.0"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_checker_3() {
    run_cases(&[
        // A Float32 must widen to Float64 (fpext) across every numeric context, per spec §21
        // (widening is always to a type that represents both). Codegen's Coerce had no
        // float→float arm and its binary-op path didn't reconcile two floats of different
        // widths, so each of these failed with "Call parameter type does not match" /
        // "Both operands ... not of the same type". 0.5 is exact in both f32 and f64.
        ("test_float32_widens_to_float64", r####"import { print } from "std/io"
import { toString } from "std/string"
import { toFloat32 } from "std/number"

val a: Float32 = toFloat32(0.5)

// (C) Float32 -> Float64 binding (Coerce).
val b: Float64 = a
print(toString(b))                 // 0.5

// (A) Float32 argument to a Float64 parameter.
val takesF64 = (x: Float64): Float64 => x * 2.0
print(toString(takesF64(a)))       // 1.0

// (B) Float32 + Float64 arithmetic widens to Float64.
print(toString(a + 1.0))           // 1.5
print(toString(a + a))             // 1.0 (f32 + f32 still works)

// Narrowing back is explicit via toFloat32 and must still round-trip.
val c: Float32 = toFloat32(b)
print(toString(c))                 // 0.5
"####, &["0.5", "1.0", "1.5", "1.0", "0.5"]),
        // Regression: a `val`-bound multi-line dot-chain INSIDE a function body used to
        // misparse. The `.map` continuation line is indented deeper than the `val`, so the
        // lexer emitted an INDENT that the postfix loop consumed to continue the chain,
        // leaving the enclosing inline-block's INDENT/DEDENT accounting unbalanced — the
        // `val ys` and trailing `ys` were misattributed (→ "Undefined variable 'ys'").
        // Fix: the lexer suppresses INDENT/DEDENT for a line beginning with `.method`,
        // mirroring its `&&`/`||` continuation handling. (block/dot-chain indent-balance bug)
        ("test_val_bound_multiline_chain_in_fn_body", r####"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter } from "std/iter"

val f = (xs: Int32[]): Int32[] =>
  val ys = xs
    .map(x => x + 1)
    .filter(x => x > 2)
  return ys
print(toString(f([1, 2, 3])))
"####, &["[3, 4]"]),
        ("test_match_with_block_body", r####"import { print } from "std/io"

val describe = (x: Int32 | String): String =>
  return match x
    is Int32 =>
      val doubled = x * 2
      "int doubled: ${doubled}"
    is String => "str: ${x}"
    else => "other"

print(describe(5))
print(describe("hi"))
"####, &["int doubled: 10", "str: hi"]),
        ("test_continuation_in_if_condition", r####"import { print } from "std/io"

val age = 25
val active = true
val result = if age >= 18
  && active then "active adult"
else "other"
print(result)
"####, &["active adult"]),
        ("test_chained_if_else", r####"import { print } from "std/io"

val classify = (x: Int32): String =>
  return if x > 100 then "big"
  else if x > 10 then "medium"
  else "small"

print(classify(200))
print(classify(50))
print(classify(5))
"####, &["big", "medium", "small"]),
        // Bitwise ops on reduce-lambda params, which arrive boxed (TypeVar). The boxed
        // operand must be unboxed before the LLVM int op — regression for a panic where
        // `.into_int_value()` was called on a pointer value.
        ("test_bitwise_boxed_operands", r####"import { print } from "std/io"
import { toString } from "std/string"
import { reduce } from "std/iter"

print(toString([1, 2, 4, 8].reduce(0, (acc, x) => acc | x)))
print(toString([15, 7, 3].reduce(255, (acc, x) => acc & x)))
print(toString([1, 2, 3].reduce(1, (acc, x) => acc << x)))
"####, &["15", "3", "64"]),
        // `if x != null && x > 5 then x else 0` — then-branch: both `x != null` (true) and
        // `x > 5` (true) → `x` is non-null in the then branch.
        // Before this fix this failed: "Function body has type Int32 | Null".
        ("test_compound_and_then_branch_narrows_non_null", r####"import { print } from "std/io"
import { toString } from "std/string"
val g = (x: Int32 | Null): Int32 =>
  return if x != null && x > 5 then x else 0
print(toString(g(null)))
print(toString(g(3)))
print(toString(g(10)))
"####, &["0", "0", "10"]),
        // ---------------------------------------------------------------------------
        // ADR-018: a `val` function literal is checked AGAINST its function-type annotation (issue #38)
        // ---------------------------------------------------------------------------
        ("test_val_fn_annotation_unannotated_params_take_annotation_types", r####"import { print } from "std/io"
val inc: (Int32) => Int32 = (x) => x + 1
type H = (Int32, Int32) => Int32
val add: H = (x, y) => x + y
val first: H = (x) => x
val h: (Int32, Int32) => Null = (x) => print(x)
print(inc(3))
print(add(1, 2))
print(first(7, 9))
h(5, 6)
"####, &["4", "3", "7", "5"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_checker_4() {
    run_cases(&[
        // Issue #77 (ADR-019): integer arithmetic checked against a wider / signed integer type widens its
        // operands first, so `UInt8 - UInt8` into an `Int32` slot is a signed difference, not a wrap.
        ("test_contextual_int_widening", r####"import { print } from "std/io"
import { toString } from "std/string"
import { sort } from "std/array"

val a: UInt8 = 1
val b: UInt8 = 4
val d: Int32 = a - b
print(toString(d))
val e: Int32 = (a - b) * 2
print(toString(e))
val neg: Int32 = -a
print(toString(neg))
val k = (m: Int32): Int32 => m
print(toString(k(a - b)))
val f = (p: UInt8, q: UInt8): Int32 => p - q
print(toString(f(a, b)))
val xs: [Int32, UInt8][] = [[1, 4], [2, 1], [3, 9], [4, 5]]
val s = xs.sort(([i1, f1], [i2, f2]) => f2 - f1)
print(toString(s))
"####, &["-3", "-6", "-1", "-3", "-3", "[[3, 9], [4, 5], [1, 4], [2, 1]]"]),
        // A boxed UInt32 (now stored as TAG_INT64) still compares correctly against a boxed Int32,
        // both for equality and ordering of large values.
        ("test_unsigned_int_cross_compare", r####"import { print } from "std/io"
import { toString } from "std/string"

val x: UInt32 = 5
val y: Int32 = 5
print(toString(x == y))   // true

val big: UInt32 = 4000000000
val one: Int32 = 1
print(toString(big > one))   // true
"####, &["true", "true"]),
        // Regression (ADR-029): with required-field checking, `is Person` as the FIRST arm no longer
        // swallows a decode-error object — the ADR-028 ordering footgun is gone. A decode failure
        // (which lacks name/age) falls through to the Error arm instead of faulting on r["name"].
        ("test_is_person_first_arm_no_longer_faults", r####"import { print } from "std/io"
import { fromJson } from "std/json"
type Person = { "name": String, "age": Int32 }
val describe = (r: Person | Error): Null =>
  match r
    is Person => print("ok:${r["name"]}")
    is Error => print("err")
val main = (): Null =>
  describe(Person.fromJson({ "name": "Ada", "age": 36 }))
  describe(Person.fromJson({ "name": "Bob", "age": "old" }))
main()
"####, &["ok:Ada", "err"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_checker_5() {
    run_cases(&[
        // ADR-019: a narrow expected type, or no expected type, keeps wraparound semantics.
        ("test_contextual_int_widening_narrow_context_still_wraps", r####"import { print } from "std/io"
import { toString } from "std/string"

val a: UInt8 = 1
val b: UInt8 = 4
val c: UInt8 = a - b
print(toString(c))
val x = a - b
print(toString(x))
"####, &["253", "253"]),
        // ADR-029 regression: `is Error` (a value-constrained object pattern, NOT TypeCheckDeep) is
        // untouched and still discriminates a decode failure from a decoded value, in either arm order.
        ("test_is_error_still_discriminates_after_deep", r####"import { print } from "std/io"
import { fromJson } from "std/json"
type Person = { "name": String, "age": Int32 }
val describe = (r: Person | Error): Null =>
  match r
    is Error => print("err")
    is Person => print("ok:${r["name"]}")
val main = (): Null =>
  describe(Person.fromJson({ "name": "Ada", "age": 36 }))
  describe(Person.fromJson({ "name": "Bob", "age": "old" }))
main()
"####, &["ok:Ada", "err"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_checker_6() {
    run_cases(&[
        // Boxed unsigned integers must display as unsigned, even when their value would be a
        // negative bit pattern if read signed (u32 >= 2^31, u64 >= 2^63). Regression for the
        // "prints -1 instead of 4294967295" bug.
        ("test_unsigned_int_display", r####"import { print } from "std/io"
import { toString } from "std/string"

val a: UInt32 = 4294967295
val b: UInt32 = 2864434397
val c: UInt8 = 255
val d: UInt16 = 65535
val e: UInt64 = 18446744073709551615

print(toString(a))   // 4294967295
print(toString(b))   // 2864434397
print(toString(c))   // 255
print(toString(d))   // 65535
print(toString(e))   // 18446744073709551615
"####, &["4294967295", "2864434397", "255", "65535", "18446744073709551615"]),
        // ── Compound boolean-condition narrowing (`||`, `&&`, `!`) ──────────────────────────────────────
        // Before this change, flow-narrowing only applied to ATOMIC conditions (`x != null`,
        // `x == null`, `x is T`). Compound connectives (`||`, `&&`, `!`) now decompose into branch facts
        // using Boolean algebra:
        //   `A || B` else-branch → facts of (A-false) AND (B-false) (De Morgan: ¬A ∧ ¬B)
        //   `A && B` then-branch → facts of (A-true)  AND (B-true)
        //   `!A`                 → swap A's then/else facts
        // `if x == null || x > 5 then 0 else x` — else-branch: both `x == null` (false) and
        // `x > 5` (false) → `x` is non-null in the else branch.
        // Before this fix this failed: "Function body has type Int32 | Null".
        ("test_compound_or_else_branch_narrows_non_null", r####"import { print } from "std/io"
import { toString } from "std/string"
val f = (x: Int32 | Null): Int32 =>
  return if x == null || x > 5 then 0 else x
print(toString(f(null)))
print(toString(f(3)))
print(toString(f(10)))
"####, &["0", "3", "0"]),
        // `type Handler = (AnyVal) => AnyVal` resolves to the same shape as `Function` but is a
        // written signature: the literal is checked against it, not treated as opaque.
        ("test_val_fn_annotation_alias_of_anyval_fn_type_is_not_opaque", r####"import { print } from "std/io"
type Handler = (AnyVal) => AnyVal
val h: Handler = (x: Int32): Int32 => x + 1
val g: Handler = (x) => x
print(h(1))
print(g("s"))
"####, &["2", "s"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_checker_7() {
    run_cases(&[
        // Boxing then using a UInt32 in arithmetic preserves the high-bit value.
        ("test_unsigned_int_arithmetic_roundtrip", r####"import { print } from "std/io"
import { toString } from "std/string"

val a: UInt32 = 4294967290
val b: UInt32 = a + 3
print(toString(b))   // 4294967293
"####, &["4294967293"]),
        ("test_val_fn_annotation_numeric_widening_at_boundary", r####"import { print } from "std/io"
val w: (Int8) => Int32 = (x: Int32): Int32 => x + 1
val k: (UInt8) => Int32 = (x: UInt8): UInt8 => x
val f: (Int32) => Float64 = (x) => x
val u: (Int32) => Int32 | String = (x) => x
val g: (Int32, Int32) => Int32 = (x: Int32, y: Int32 = 1): Int32 => x + y
print(w(3))
print(k(200))
print(f(2))
print(u(3))
print(g(3, 4))
"####, &["4", "200", "2.0", "3", "7"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_checker_8() {
    run_cases(&[
        // ── `T | Null` complement narrowing on a null-test guard (== null / != null / is Null) ──
        // Before this change all four forms FAILED to type-check: the branch that excludes Null still
        // saw `v: Int32 | Null`, so a function declared `: Int32` rejected with
        // "Function body has type Int32 | Null, declared return type is Int32".
        // Consolidated `T | Null` complement narrowing on a null-test guard (4 former one-build tests
        // → one program). Each form excludes Null in the branch a function declared `: Int32` returns
        // from; before the change all four FAILED to type-check ("body has type Int32 | Null").
        ("test_null_narrow_guard_forms", r####"import { print } from "std/io"
import { toString } from "std/string"
// (a) `if v == null then 0 else v` — Null excluded in ELSE.
val eqElse = (v: Int32 | Null): Int32 =>
  return if v == null then 0 else v
// (b) `if v is Null then 0 else v` — Null excluded in ELSE.
val isElse = (v: Int32 | Null): Int32 =>
  return if v is Null then 0 else v
// (c) `match v / is Null => 0 / else => v` — else arm narrows v to Int32.
val matchElse = (v: Int32 | Null): Int32 =>
  return match v
    is Null => 0
    else => v
// (d) `if v != null then v else 0` — POSITIVE guard: Null excluded in THEN.
val neqThen = (v: Int32 | Null): Int32 =>
  return if v != null then v else 0
print(eqElse(7).toString())
print(eqElse(null).toString())
print(isElse(7).toString())
print(isElse(null).toString())
print(matchElse(7).toString())
print(matchElse(null).toString())
print(neqThen(7).toString())
print(neqThen(null).toString())
"####, &["7", "0", "7", "0", "7", "0", "7", "0"]),
        // `x == null || isBefore(x, stop)` — the right side of `||` is reached only when `x != null`,
        // so `x` must be narrowed to String inside the call argument. Before this fix the checker
        // rejected the call with "Argument 1 has type String | Null, expected String".
        ("test_or_right_operand_narrows_into_call_arg", r####"import { print } from "std/io"
val isBefore = (a: String, b: String): Boolean => a < b
val pick = (cur: String | Null, stop: String): String =>
  return if cur == null || isBefore(cur, stop) then stop else cur
print(pick(null, "x"))
print(pick("a", "b"))
print(pick("z", "b"))
"####, &["x", "b", "z"]),
        ("test_unannotated_fn_widening_int_return_is_coerced", r####"import { print } from "std/io"
val f = (x: Int8): Int32 => x
val h = (x: UInt8): Int16 => x
print(f(3))
print(h(200))
"####, &["3", "200"]),
    ]);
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

// #711: `-1` into an unsigned type reports a negative literal, not the bit pattern of 18446744073709551615.
#[test]
fn test_negative_literal_into_unsigned_type_is_reported_as_negative() {
    for ty in ["UInt8", "UInt32", "UInt64"] {
        let err = run_expect_err(&format!("val x: {ty} = -1\n"));
        assert!(err.contains("negative literal -1 cannot be a"), "{ty}: {err}");
        assert!(!err.contains("18446744073709551615"), "{ty}: {err}");
    }
    let err = run_expect_err("import { print } from \"std/io\"\nval x: UInt32 = 18446744073709551615\nprint(x)\n");
    assert!(err.contains("out of range for type UInt32") || err.contains("UInt64"), "{err}");
    assert_eq!(run("import { print } from \"std/io\"\nval x: UInt64 = 18446744073709551615\nprint(x)\nval y: Int32 = -1\nprint(y)\n"), vec!["18446744073709551615", "-1"]);
}

// #711: a library exporting two overloads of a generic and a generic that calls them links and runs.
#[test]
fn test_overloaded_generic_siblings_across_modules() {
    let lib = r##"import { length } from "std/array"
export val f = <T>(x: T, y: T): T => x
export val f = <T>(xs: T[]): Int32 => xs.length()
export val g = <T>(x: T): T => f(x, x)
export val h = <T>(x: T): Int32 => f([x, x])
"##;
    let src = r##"import { print } from "std/io"
import { g, h, f } from "./{LIB}"
print(g(3))
print(g("s"))
print(h(2.5))
print(f([1, 2, 3]))
print(f(1, 2))
"##;
    let expected = vec!["3", "s", "2", "3", "1"];
    assert_eq!(run_asan_case_lib(src, Some(lib), false, false).expect("build"), expected);
    if let Some(out) = run_asan_case_lib(src, Some(lib), true, true) {
        assert_eq!(out, expected);
    }
}

// #736 items 2 and 6: a sum literal nested in an array literal inside another sum literal, and escaping var-cell
// closures and module-level values, run clean under ASan with leak detection.
#[test]
fn test_nested_sum_literals_and_escaping_var_cells() {
    let src = r##"import { print } from "std/io"
import { length } from "std/array"
import { toString } from "std/string"
type Circle = { "kind": "circle", "r": Int32 }
type Square = { "kind": "square", "s": Int32 }
type Shape = Circle | Square
type Group = { "kind": "group", "items": Shape[] } | Circle | Square
val g: Group = { "kind": "group", "items": [{ "kind": "circle", "r": 1 }, { "kind": "square", "s": 2 }] }
val area = (s: Group): Int32 => match s
  is { "kind": "group" } => s["items"].length()
  is Circle => s["r"]
  is Square => s["s"]
print(area(g))
print(toString(g))
type P = { "name": String, "n": Int32 }
val mkCounter = (): (() => Int32) =>
  var c = 0
  return () =>
    c = c + 1
    return c
val ctr = mkCounter()
print(ctr())
print(ctr())
val mkP = (s: String): (() => P) =>
  var p: P = { "name": s, "n": 0 }
  return () =>
    p = { "name": p["name"], "n": p["n"] + 1 }
    return p
val getP = mkP("a long enough name here to be heap")
print(getP()["n"])
print(getP()["n"])
var modv: P = { "name": "module level long string value", "n": 1 }
modv = { "name": "another module level long string", "n": 2 }
print(modv["name"])
"##;
    let expected = vec![
        "2",
        r#"{"kind": "group", "items": [{"kind": "circle", "r": 1}, {"kind": "square", "s": 2}]}"#,
        "1",
        "2",
        "1",
        "2",
        "another module level long string",
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// #552: a named function value is not converted at a call or binding boundary, so an `AnyVal` crossing
// its signature is rejected instead of being read back in the wrong representation.
#[test]
fn test_named_function_value_with_anyval_crossing_signature_is_rejected() {
    let ret = run_expect_err(r#"import { print } from "std/io"
val g = (x: Int32): AnyVal => "notint"
val apply = (h: (Int32) => Int32): Int32 => h(1)
print(apply(g) * 2)
"#);
    assert!(ret.contains("Argument 1 has type (Int32) => AnyVal, expected (Int32) => Int32"), "{ret}");
    let param = run_expect_err(r#"import { print } from "std/io"
val g = (x: Int32): Int32 => x * 2
val apply = (h: (AnyVal) => Int32, v: AnyVal): Int32 => h(v)
print(apply(g, "s"))
"#);
    assert!(param.contains("expected (AnyVal) => Int32"), "{param}");
    let bound = run_expect_err(r#"import { print } from "std/io"
val g = (x: Int32): AnyVal => "notint"
val h: (Int32) => Int32 = g
print(h(1))
"#);
    assert!(bound.contains("(Int32) => AnyVal"), "{bound}");
    let ok = run(r#"import { print } from "std/io"
val f = (x: Int32): Int32 => x + 1
val apply = (h: (Int32) => Int32): Int32 => h(1)
val dyn = (x: AnyVal): AnyVal => x
val applyDyn = (h: (AnyVal) => AnyVal): AnyVal => h(7)
val widen: (Int32) => AnyVal = f
print(apply(f))
print(applyDyn(dyn))
print(widen(3))
print(apply(x => x + 1))
"#);
    assert_eq!(ok, vec!["2", "7", "4", "2"]);
}

// #552: an `AnyVal` crossing into a union-typed slot is checked against the union's member kinds.
#[test]
fn test_anyval_into_union_slot_is_checked_for_member_kind() {
    let prelude = r#"import { print } from "std/io"
val str = (s: String): AnyVal => s
val num = (n: Int32): AnyVal => n
val nul = (): AnyVal => null
val show = (u: Int32 | Null): String => if u == null then "null" else "${u + 1}"
type O = { "x": Int32 | Null }
"#;
    let ok = run(&format!(
        "{prelude}val o: O = {{ \"x\": num(4) }}\nval v: Int32 | Null = nul()\nprint(show(num(1)))\nprint(show(nul()))\nprint(show(o[\"x\"]))\nprint(show(v))\n"
    ));
    assert_eq!(ok, vec!["2", "null", "5", "null"]);
    for bad in [
        "print(show(str(\"s\")))",
        "val v: Int32 | Null = str(\"s\")\nprint(show(v))",
        "val o: O = { \"x\": str(\"s\") }\nprint(show(o[\"x\"]))",
    ] {
        let err = run_expecting_fault(&format!("{prelude}{bad}\n"));
        assert!(err.contains("an AnyVal value used as Int32 | Null is String"), "{bad}: {err}");
    }
}

// #552 review: a dynamic-parameter function is not accepted for a concrete return, a function taking fewer
// parameters than the target passes is still return-checked, and a std callee's dynamic handler is allowed.
#[test]
fn test_function_value_return_direction_anyval_crossing_is_rejected() {
    let dyn_ret = run_expect_err(r#"import { print } from "std/io"
val g = (x: AnyVal): AnyVal => "s"
val apply = (h: (Int32) => Int32): Int32 => h(1)
print(apply(g) * 2)
"#);
    assert!(dyn_ret.contains("expected (Int32) => Int32"), "{dyn_ret}");
    let fewer = run_expect_err(r#"import { print } from "std/io"
val g = (x: Int32): AnyVal => "s"
val apply = (h: (Int32, Int32) => Int32): Int32 => h(1, 2)
print(apply(g) * 2)
"#);
    assert!(fewer.contains("expected (Int32, Int32) => Int32"), "{fewer}");
}

// #552 review: `x["f"] ?? d` on a sum identifier narrowed to a variant keeps working.
#[test]
fn test_coalesce_on_narrowed_sum_variant_field_still_accepted() {
    let out = run(r#"import { print } from "std/io"
type A = { "k": "a", "x": Int32 }
type B = { "k": "b", "y": Int32 }
val f = (u: A | B): Int32 => if u is A then u["x"] ?? 0 else 1
print(f({ "k": "a", "x": 5 }))
"#);
    assert_eq!(out, vec!["5"]);
}

// #552: a lambda is checked against the return type its context fixes, instead of leaving a deferred `AnyVal`
// return that the caller reads as the concrete type; a lambda over a dynamic value is rejected there.
#[test]
fn test_lambda_dynamic_body_is_checked_against_the_expected_return() {
    let err = run_expect_err(r#"import { print } from "std/io"
val toAny = (s: String): AnyVal => s
val apply = (h: (Int32) => Int32): Int32 => h(1)
print(apply(x => toAny("notint")) * 2)
"#);
    assert!(err.contains("(Int32) => AnyVal, expected (Int32) => Int32"), "{err}");
    let router = run_expect_err(r#"import { print } from "std/io"
val router = (r: AnyVal): AnyVal => r
val apply = (h: (Int32) => Int32): Int32 => h(1)
print(apply(router))
"#);
    assert!(router.contains("expected (Int32) => Int32"), "{router}");
    let ok = run(r#"import { print } from "std/io"
val toAny = (s: String): AnyVal => s
val apply = (h: (Int32) => Int32): Int32 => h(1)
val dyn = (h: (AnyVal) => AnyVal): AnyVal => h(2)
print(apply(x => x + 1))
print(dyn(x => x))
print(apply(x => match toAny("5")
  is Int32 => 5
  else => 0))
"#);
    assert_eq!(ok, vec!["2", "2", "0"]);
}

const ANYVAL_CROSSING_HEAD: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
"#;

// #552: function values in `if` / `match` branches that differ by an `AnyVal` crossing are rejected.
#[test]
fn test_function_branches_with_anyval_crossing_are_rejected_552() {
    let err = run_expect_err(&format!(
        r#"{ANYVAL_CROSSING_HEAD}val j: AnyVal = {{ "a": 1 }}
val g = (x: Int32): AnyVal => "s"
val h: (Int32) => Int32 = if j["a"] == 1 then g else (x: Int32) => x
print(toString(h(2) * 3))
"#
    ));
    assert!(err.contains("differ by an `AnyVal` crossing"), "{err}");
    let err = run_expect_err(&format!(
        r#"{ANYVAL_CROSSING_HEAD}val j: AnyVal = {{ "a": 1 }}
val g = (x: Int32): AnyVal => "s"
val f = (x: Int32): Int32 => x
val h = match j["a"]
  is Int32 => g
  else => f
print(toString(h(2)))
"#
    ));
    assert!(err.contains("differ by an `AnyVal` crossing"), "{err}");
    let ok = run(&format!(
        r#"{ANYVAL_CROSSING_HEAD}val a = (x: Int32): Int32 => x + 1
val b = (x: Int32): Int32 => x * 2
val h = if true then a else b
print(toString(h(5)))
"#
    ));
    assert_eq!(ok, vec!["6"]);
}

// #552: a string-literal field type accepts only that string, not any String, from an `AnyVal`.
#[test]
fn test_anyval_into_string_literal_field_checks_the_value_552() {
    let src = |t: &str| {
        format!(
            r#"{ANYVAL_CROSSING_HEAD}type C = {{ "kind": "circle" }}
val j: AnyVal = {{ "t": "{t}" }}
val c: C = {{ "kind": j["t"] }}
print(c["kind"])
"#
        )
    };
    let err = run_expect_err(&src("ok"));
    assert!(
        err.contains("an AnyVal value used as \"circle\" is wrong: expected \"circle\" at $, got \"ok\""),
        "{err}"
    );
    assert_eq!(run(&src("circle")), vec!["circle"]);
}

// #552: assigning an `AnyVal` into a record field or array element is a checked unbox into the slot's type.
#[test]
fn test_anyval_assigned_into_field_or_element_is_checked_552() {
    let field = |v: &str| {
        format!(
            r#"{ANYVAL_CROSSING_HEAD}type P = {{ "x": Int32 }}
val j: AnyVal = {{ "a": {v} }}
val p: P = {{ "x": 1 }}
p["x"] = j["a"]
val xs: Int32[] = [1, 2]
xs[1] = j["a"]
val m: {{ String: Int32 }} = {{ "k": 1 }}
m["k"] = j["a"]
print(toString(p["x"] + xs[1] + m["k"]))
"#
        )
    };
    for bad in ["\"s\"", "null"] {
        let err = run_expect_err(&field(bad));
        assert!(
            err.contains("an AnyVal value used as Int32"),
            "{bad}: {err}"
        );
    }
    let ok = field("7");
    assert_eq!(run(&ok), vec!["21"]);
    assert_eq!(run_rc_exact(&ok), vec!["21"]);
    if let Some(asan) = run_asan_case_full(&ok, None, true, true, false) {
        assert_eq!(asan, vec!["21"]);
    }
}

// #552: bitwise and shift operators on an `AnyVal` compute on a checked integer; `~` no longer crashes the compiler.
#[test]
fn test_bitwise_on_anyval_is_checked_552() {
    let ok = format!(
        r#"{ANYVAL_CROSSING_HEAD}val j: AnyVal = {{ "a": 12, "b": 10 }}
print(toString(j["a"] << 1))
print(toString(j["a"] >> 2))
print(toString(j["a"] & j["b"]))
print(toString(j["a"] | j["b"]))
print(toString(j["a"] ^ j["b"]))
print(toString(j["a"] & 6))
print(toString(~j["b"]))
"#
    );
    assert_eq!(run(&ok), vec!["24", "3", "8", "14", "6", "4", "-11"]);
    for op in ["j[\"s\"] << 1", "~j[\"s\"]", "j[\"s\"] & 3", "3 | j[\"s\"]"] {
        let err = run_expect_err(&format!(
            "{ANYVAL_CROSSING_HEAD}val j: AnyVal = {{ \"s\": \"str\" }}\nprint(toString({op}))\n"
        ));
        assert!(
            err.contains("an AnyVal value used as Int32 is String"),
            "{op}: {err}"
        );
    }
}

// #552: a record literal's constant fields pick the member of a record union its `AnyVal` fields convert to.
#[test]
fn test_anyval_field_in_union_of_records_literal_is_checked_552() {
    let src = |v: &str| {
        format!(
            r#"{ANYVAL_CROSSING_HEAD}type A = {{ "k": "a", "x": Int32 }}
type B = {{ "k": "b", "y": String }}
val j: AnyVal = {{ "v": {v} }}
val s: A | B = {{ "k": "a", "x": j["v"] }}
match s
  is A => print(toString(s["x"] + 1))
  else => print("b")
"#
        )
    };
    let err = run_expect_err(&src("\"str\""));
    assert!(
        err.contains("an AnyVal value used as Int32 is String"),
        "{err}"
    );
    assert_eq!(run(&src("41")), vec!["42"]);
}

// #552: a closure declared to return an array checks its `AnyVal` body's kind; a record or map return is a compile error.
#[test]
fn test_closure_container_return_over_anyval_body_552() {
    let src = |ret: &str, v: &str| {
        format!(
            r#"{ANYVAL_CROSSING_HEAD}import {{ length }} from "std/array"
val j: AnyVal = {{ "a": {v} }}
val v = j["a"]
val k = (): {ret} => v
print(toString(length(k())))
"#
        )
    };
    for ret in ["Int32[]", "Boolean[]", "String[]"] {
        let err = run_expect_err(&src(ret, "\"str\""));
        assert!(
            err.contains(&format!("an AnyVal value used as {ret} is String")),
            "{ret}: {err}"
        );
    }
    assert_eq!(run(&src("Int32[]", "[5]")), vec!["1"]);
    for ret in ["{ \"x\": Int32 }", "{ String: Int32 }"] {
        let err = run_expect_err(&src(ret, "{ \"x\": 1 }"));
        assert!(err.contains("got AnyVal"), "{ret}: {err}");
    }
}

// #552: an `AnyVal` into a union of string literals is checked for membership, not just "is a String".
#[test]
fn test_anyval_into_string_literal_union_checks_membership_552() {
    let src = |t: &str, ty: &str| {
        format!(
            r#"{ANYVAL_CROSSING_HEAD}type Shape = {ty}
type S = {{ "shape": Shape }}
val j: AnyVal = {{ "t": {t} }}
val s: S = {{ "shape": j["t"] }}
print(toString(s["shape"]))
"#
        )
    };
    let two = "\"circle\" | \"square\"";
    let err = run_expect_err(&src("\"triangle\"", two));
    assert!(err.contains("got \"triangle\""), "{err}");
    let err = run_expect_err(&src("7", two));
    assert!(err.contains("an AnyVal value used as"), "{err}");
    assert_eq!(run(&src("\"square\"", two)), vec!["square"]);
    assert_eq!(run(&src("\"circle\"", two)), vec!["circle"]);
    let nullable = "\"circle\" | \"square\" | Null";
    assert_eq!(run(&src("null", nullable)), vec!["null"]);
    assert_eq!(run(&src("\"circle\"", nullable)), vec!["circle"]);
    let err = run_expect_err(&src("\"x\"", nullable));
    assert!(err.contains("got \"x\""), "{err}");
    if let Some(asan) = run_asan_case_full(&src("\"square\"", two), None, true, true, false) {
        assert_eq!(asan, vec!["square"]);
    }
}

// #992: function values nested in array / record literals are checked against the slot's function type.
#[test]
fn test_nested_function_anyval_crossing_is_rejected_992() {
    let cases = [
        "val hs: ((Int32) => Int32)[] | Null = [g]",
        "val hs: ((Int32) => Int32)[] | Null = if c then [g] else null",
        "val hs: { \"f\": (Int32) => Int32 } | Null = { \"f\": g }",
        "val hs = apply(if c then [g] else [h])",
        "val hs: ((Int32) => Int32)[] = if c then [g] else [h]",
        "val hs: ((Int32) => Int32)[][] = [[g]]",
        "val hs = take({ \"f\": g })",
    ];
    for case in cases {
        let err = run_expect_err(&format!(
            r#"{ANYVAL_CROSSING_HEAD}val g = (x: Int32): AnyVal => x
val h = (x: Int32): Int32 => x
val c = true
type R = {{ "f": (Int32) => Int32 }}
val apply = (hs: ((Int32) => Int32)[]) => 1
val take = (r: R) => 1
{case}
"#
        ));
        assert!(
            err.contains("Expected type") || err.contains("Argument 1") || err.contains("AnyVal` crossing"),
            "{case}: {err}"
        );
    }
}

#[test]
fn test_nested_function_matching_signatures_accepted_992() {
    let ok = run(&format!(
        r#"{ANYVAL_CROSSING_HEAD}val h = (x: Int32): Int32 => x + 1
val hs: ((Int32) => Int32)[] | Null = [h]
val fs: Function[] = [(x: Int32): AnyVal => x]
val r: {{ "f": (Int32) => Int32 }} = {{ "f": h }}
val pick = if true then [h] else [h]
print(toString(r["f"](1) + pick[0](2)))
"#
    ));
    assert_eq!(ok, vec!["5"]);
}

#[test]
fn test_warns_when_parsed_data_is_tested_for_a_float() {
    let (ok, out) = check_source(r#"
import { print } from "std/io"
import { readJson } from "std/fs"
type Floats = Float64[]
type Price = { "price": Float64 | Null }
val data = readJson("x.json")
print(if data is Floats then "a" else "b")
print(if data is Price then "a" else "b")
print(if data is Float64 then "a" else "b")
val kind = (path: String): String =>
  match path.readJson()
    is { "v": Float64 } => "object"
    else => "other"
print(kind("x.json"))
"#);
    assert!(ok, "{out}");
    assert!(out.contains("4 warnings"), "{out}");
    assert!(out.contains("Floats.fromJson(value)") || out.contains("T.fromJson(value)"), "{out}");
}

#[test]
fn test_no_float_warning_without_the_trap() {
    let (ok, out) = check_source(r#"
import { print } from "std/io"
import { readJson } from "std/fs"
type Floats = Float64[]
type Ints = Int32[]
type Numbers = (Int64 | Float64)[]
val data = readJson("x.json")
print(if data is Ints then "a" else "b")
print(if data is Numbers then "a" else "b")
val decoded = Floats.fromJson(data)
print(if decoded is Error then "a" else "b")
val built: AnyVal = [1.5]
print(if built is Floats then "a" else "b")
var changing: AnyVal = readJson("x.json")
changing = [2.5]
print(if changing is Floats then "a" else "b")
"#);
    assert!(ok, "{out}");
    assert!(!out.contains("Warning"), "{out}");
}

// An `AnyVal` is not taken as a type holding a list that would be read without being converted (#1064).
#[test]
fn test_anyval_is_refused_where_a_list_in_the_type_would_not_be_converted() {
    let prelude = "import { print } from \"std/io\"\ntype P = { \"n\": Int32 }\ntype Q = { \"xs\": Int64[] }\ntype Rows = Int32[][]\nval a: AnyVal = [[1, 2]]\n";
    for target in [
        "Int32[][]",
        "Float64[][]",
        "P[][]",
        "Int64[] | Null",
        "UInt8[] | Null",
        "Boolean | Int64[]",
        "Int32[][] | Null",
        "Q | Null",
        "Q[]",
        "[Int64[], String]",
        "{ String: Int32 }[]",
    ] {
        for use_of_it in [
            format!("val f = (g: {target}): Int32 => 1\nprint(\"${{f(a)}}\")\n"),
            format!("val g: {target} = a\n"),
            format!("val f = (): {target} => a\n"),
            format!("val gs: ({target})[] = [a]\n"),
        ] {
            let (ok, msg) = check_source(&format!("{prelude}{use_of_it}"));
            assert!(!ok, "{target} accepted an AnyVal: {use_of_it}");
            assert!(msg.contains("AnyVal") && msg.contains("fromJson"), "{use_of_it}: {msg}");
        }
    }
    for target in ["Int32[]", "Float64[]", "P[]", "String[]", "String[][]", "String[] | Null", "P[] | Null", "[Int32, Int32]", "AnyVal[][]"] {
        let (ok, msg) = check_source(&format!("{prelude}val f = (g: {target}): Int32 => 1\nprint(\"${{f(a)}}\")\n"));
        assert!(ok || !msg.contains("misread"), "{target} refused an AnyVal: {msg}");
    }
    let narrowed = format!("{prelude}val f = (g: Int32[][]): Int32 => g[0][1]\nval g = (x: AnyVal): Null =>\n  match x\n    is Rows => print(\"${{f(x)}}\")\n    else => print(\"no\")\ng(a)\nmatch a\n  is Rows => print(\"${{f(a)}}\")\n  else => print(\"no\")\n");
    assert_eq!(run(&narrowed), vec!["2", "2"]);
}

const PROVEN_ANYVAL_PRELUDE: &str = r#"import { print } from "std/io"
import { writeFile, readJson } from "std/fs"
type N = Int32[]
type L = Int64[]
type Rows = Int64[][]
type U = Int64[] | String
type NU = Int32[] | String
type Pair = [Int64[], String]
type NPair = [Int32[], String]
type H = { "v": Int64[] }
type NH = { "v": Int32[] }
type Arr = { "k": "arr", "xs": Int64[] }
type Obj = { "k": "obj", "o": { "a": Int32 } }
type S = Arr | Obj
val rows = (g: Int64[][]): Int64 => g[0][1]
val opt = (g: Int64[] | Null): Int64 => if g != null then g[1] else -1
val uni = (g: Int64[] | String): Int64 => match g
  is L => g[1]
  else => -1
val pair = (g: [Int64[], String]): Int64 => g[0][1]
val rec = (g: H | Null): Int64 => if g != null then g["v"][1] else -1
val sum = (s: S): Int64 => match s
  is Arr => s["xs"][1]
  else => -1
writeFile("PATH", "[[[1, 2, 3]], [1, 2, 3], [[1, 2, 3], \"x\"], {\"v\": [1, 2, 3]}, {\"k\": \"arr\", \"xs\": [1, 2, 3]}]")
val doc: AnyVal = readJson("PATH")
val a: AnyVal = doc[0]
val l: AnyVal = doc[1]
val t: AnyVal = doc[2]
val h: AnyVal = doc[3]
val j: AnyVal = doc[4]
"#;

fn proven_anyval_prelude(file: &str) -> String {
    let json = scratch(file);
    PROVEN_ANYVAL_PRELUDE.replace("PATH", &json.display().to_string())
}

#[test]
fn test_anyval_tested_with_is_can_be_passed_as_the_tested_type() {
    let body = r#"if a is Rows then print(rows(a))
if !(a is Rows) then print(-9) else print(rows(a))
if a is Rows && rows(a) > 0 then print("and")
if !(a is Rows) || rows(a) == 0 then print(-9) else print("or")
if l is L && a is Rows && opt(l) == rows(a) then print("chain")
val get = (x: AnyVal): Rows => if x is Rows then x else []
print(get(a))
val early = (x: AnyVal): Int64 =>
  if !(x is Rows) then return -1
  return rows(x)
val early_tail = (x: AnyVal): Rows =>
  if !(x is Rows) then return []
  return x
val inline_if = (x: AnyVal): Int64 => rows(if x is Rows then x else [])
val bound = (x: AnyVal): Int64 =>
  val g: Rows = if x is Rows then x else []
  return rows(g)
print("${early(a)} ${early_tail(a)} ${inline_if(a)} ${bound(a)}")
if l is L then print("${opt(l)} ${uni(l)} ${l.opt()}")
if l is U then print(uni(l))
if t is Pair then print(pair(t))
if h is H then print(rec(h))
if j is S then
  val s: S = j
  print("${sum(j)} ${sum(s)}")
if h is H then
  val wrapped: { "w": H } = { "w": h }
  val listed: H[] = [h]
  print("${wrapped} ${listed}")
var v: AnyVal = a
if v is Rows then
  val look = (): Int64 => rows(v)
  print("${rows(v)} ${look()}")
"#;
    let out = run_rc_strict(&format!("{}{body}", proven_anyval_prelude("proven_anyval.json")));
    assert_eq!(out, [
        "2", "2", "and", "or", "chain", "[[1, 2, 3]]", "2 [[1, 2, 3]] 2 2", "2 2 2", "2", "2", "2", "2 2",
        r#"{"w": {"v": [1, 2, 3]}} [{"v": [1, 2, 3]}]"#, "2 2",
    ]);
}

#[test]
fn test_an_is_test_proves_only_its_own_type_until_reassigned() {
    let prelude = proven_anyval_prelude("proven_anyval_refused.json");
    for body in [
        "if l is N then print(opt(l))\n",
        "if l is N then print(uni(l))\n",
        "if l is NU then print(uni(l))\n",
        "if t is NPair then print(pair(t))\n",
        "if h is NH then print(rec(h))\n",
        "if a is Rows || l is L then print(rows(a))\n",
        "val f = (x: AnyVal): Int64 =>\n  if x is Rows then print(1)\n  return rows(x)\n",
        "if h is H then print(rows(h[\"v\"]))\n",
        "var v: AnyVal = a\nif v is Rows then\n  v = a\n  print(rows(v))\n",
        "var v: AnyVal = a\nif v is Rows then\n  if 1 > 0 then v = a\n  print(rows(v))\n",
        "var v: AnyVal = a\nval f = (): Null =>\n  v = a\n  null\nif v is Rows then\n  f()\n  print(rows(v))\n",
        "var v: AnyVal = a\nif v is Rows then\n  val look = (): Int64 => rows(v)\n  v = a\n  print(look())\n",
    ] {
        let (ok, msg) = check_source(&format!("{prelude}{body}"));
        assert!(!ok && msg.contains("if v is T"), "accepted or wrong error: {body}: {msg}");
    }
}

#[test]
fn test_anyval_passed_to_a_generic_list_parameter_is_not_misread() {
    let prelude = format!(
        "import {{ push, set }} from \"std/array\"\n{}",
        proven_anyval_prelude("proven_anyval_generic.json")
    );
    let accepted = r#"type R = { "n": Int64[] }
val w: L = [7, 8]
val r: R = { "n": [7, 8] }
val recs: AnyVal = [r]
val first = <T>(xs: T[], d: T): T => xs[0]
val x = first(a, w)
print("${x} ${x[1]}")
print(first(recs, r)["n"][1])
val typed: R[] = [r]
val view: AnyVal = typed
push(view, { "n": [3i64] })
view.push({ "n": [5i64] })
set(view, 0, { "n": [4i64] })
print("${typed} ${typed[1]["n"][0] + typed[0]["n"][0]}")
push(a, w)
print(a)
"#;
    assert_eq!(run_rc_strict(&format!("{prelude}{accepted}")), [
        "[1, 2, 3] 2", "8", r#"[{"n": [4]}, {"n": [3]}, {"n": [5]}] 7"#, "[[1, 2, 3], [7, 8]]",
    ]);
    for body in [
        "val w: L = [7]\nval f = <T>(d: T, xs: T[]): T => xs[0]\nprint(f(w, a)[1])\n",
        "val w: L = [7]\nval f = <T>(d: T[], xs: T[]): T => xs[0]\nprint(f([w], a)[1])\n",
        "val f = <T>(g: (T) => Int64, xs: T[]): Int64 => g(xs[0])\nprint(f((v: L) => v[1], a))\n",
    ] {
        let (ok, msg) = check_source(&format!("{prelude}{body}"));
        assert!(!ok && msg.contains("misread"), "accepted or wrong error: {body}: {msg}");
    }
}

const ANYVAL_CALLBACK_PRELUDE: &str = r#"import { print } from "std/io"
import { map, for, filter, reduce, find, some, every, iterOf } from "std/iter"
import { push, sortBy, groupBy, scan } from "std/array"
import { mapValues } from "std/object"
import { readStream, lines } from "std/stream"
import { shared, withLock } from "std/async"
type P = { "a": Int64 }
val show = (p: P): Null => print(p["a"])
val rank = (p: P): Int32 => 1
val keep = (p: P): Boolean => true
val w: AnyVal = { "a": "s" }
val ws: AnyVal[] = [w]
val byKey: { String: AnyVal } = { "k": w }
val each = <T>(xs: T[], f: (T) => Null): Null => xs.for(x => f(x))
val later = lines(readStream("x")).map(l => w)
"#;

#[test]
fn test_callback_parameter_inferred_from_anyval_is_checked_like_an_annotated_one() {
    for body in [
        "ws.for(x => show(x))",
        "ws.for((x, i) => show(x))",
        "ws.map(x => show(x))",
        "ws.filter(x => keep(x))",
        "ws.find(x => keep(x))",
        "ws.some(x => keep(x))",
        "ws.every(x => keep(x))",
        "ws.sortBy(x => rank(x))",
        "ws.groupBy(x => \"${rank(x)}\")",
        "ws.reduce(0, (acc, x) => rank(x))",
        "[1].reduce(w, (acc, x) => rank(acc))",
        "ws.scan(0, (acc, x) => rank(x))",
        "byKey.mapValues(x => rank(x))",
        "each(ws, x => show(x))",
        "iterOf(ws).for(x => show(x))",
        "later.for(x => show(x))",
        "later.map(x => x).for(x => show(x))",
        "shared(w).withLock(x => show(x))",
        "ws.for(x => [x].for(y => show(y)))",
        "ws.map(x => x).for(x => show(x))",
        "ws.map(x => x[\"a\"]).for(x =>\n  val n: Int64 = x[\"b\"]\n  val p: P = x\n  print(p)\n)",
        "ws.for(x =>\n  val p: P = x\n  print(p)\n)",
        "ws.for(x =>\n  var p: P = { \"a\": 1 }\n  p = x\n  print(p)\n)",
        "val first = (): P => ws.map(x => x)[0]\nshow(first())",
        "val ps: P[] = []\nws.for(x => ps.push(x))",
    ] {
        let (ok, msg) = check_source(&format!("{ANYVAL_CALLBACK_PRELUDE}{body}\n"));
        assert!(!ok && msg.contains("AnyVal"), "accepted or wrong error: {body}: {msg}");
    }
}

#[test]
fn test_callback_parameter_inferred_from_anyval_keeps_dynamic_use() {
    let body = r#"ws.for(x => print(x["a"]))
ws.map(x => x["a"]).for(n => print(n))
ws.filter(x => x is P).for(x => print(x))
ws.for(x =>
  match x
    is P => show(x)
    else => print("other")
)
type Rows = Int64[]
val total = (xs: Rows): Int64 => xs[0]
ws.for(x => if x is Rows then print(total(x)))
ws.for(x =>
  val p: P | Error = P.fromJson(x)
  if p is Error then print("bad") else show(p)
)
print(ws.reduce(0, (acc, x) => acc + 1))
print(ws.find(x => x["a"] == "s"))
later.for(x => print(x["a"]))
"#;
    let (ok, msg) = check_source(&format!("{ANYVAL_CALLBACK_PRELUDE}{body}"));
    assert!(ok, "{msg}");
}

const PROVEN_RECORD_PRELUDE: &str = r#"import { print } from "std/io"
import { for, map } from "std/iter"
import { push } from "std/array"
import { readJson, writeFile } from "std/fs"
type P = { "a": Int64 }
type M = { String: Int64 }
type U = P | Null
type Box = { "p": P, "tags": String[] }
val show = (p: P): Null => print(p["a"])
val showm = (m: M): Null => print(m["a"])
val showu = (u: U): Null => print("${u}")
val showb = (b: Box): Null => print(b["p"]["a"])
writeFile("PATH", "{\"p\":{\"a\":1},\"m\":{\"a\":3},\"b\":{\"p\":{\"a\":7},\"tags\":[]}}")
val doc: AnyVal = readJson("PATH")
val p: AnyVal = doc["p"]
val m: AnyVal = doc["m"]
val b: AnyVal = doc["b"]
"#;

fn proven_record_prelude(file: &str) -> String {
    let json = scratch(file);
    PROVEN_RECORD_PRELUDE.replace("PATH", &json.display().to_string())
}

#[test]
fn test_anyval_tested_with_is_can_be_passed_as_a_record_or_map() {
    let body = r#"if p is P then show(p)
if !(p is P) then print("no") else show(p)
if m is M then showm(m)
if p is U then showu(p)
if b is Box then showb(b)
if p is P && m is M then
  show(p)
  showm(m)
val early = (x: AnyVal): Null =>
  if !(x is P) then return null
  val typed: P = x
  val wrapped: { "w": P } = { "w": x }
  var held: P = { "a": 0 }
  held = x
  val acc: P[] = []
  acc.push(x)
  x.show()
  print("${typed} ${wrapped} ${held} ${acc}")
early(p)
val ret = (x: AnyVal): P => if x is P then x else { "a": 0 }
print(ret(p))
val items: AnyVal[] = [p, m]
items.for(x => if x is M then showm(x))
print(items.map(x => if x is P then x else { "a": 9 }).map(q => q["a"]))
var cur: AnyVal = p
if cur is P then
  val look = (): Null => show(cur)
  look()
  show(cur)
"#;
    let out = run_rc_strict(&format!("{}{body}", proven_record_prelude("proven_record.json")));
    assert_eq!(out, [
        "1", "1", "3", r#"{"a": 1}"#, "7", "1", "3", "1", r#"{"a": 1} {"w": {"a": 1}} {"a": 1} [{"a": 1}]"#,
        r#"{"a": 1}"#, "1", "3", "[1, 3]", "1", "1",
    ]);
}

#[test]
fn test_an_is_test_on_a_record_has_the_same_lifetime_as_on_a_list() {
    let prelude = proven_record_prelude("proven_record_refused.json");
    for body in [
        "show(p)\n",
        "if m is M then show(m)\n",
        "if !(p is P) then show(p)\n",
        "if p is P then print(1) else show(p)\n",
        "if p is P || m is M then show(p)\n",
        "val f = (x: AnyVal): Null =>\n  if x is P then print(1)\n  show(x)\n",
        "var v: AnyVal = p\nif v is P then\n  v = m\n  show(v)\n",
        "var v: AnyVal = p\nif v is P then\n  val look = (): Null => show(v)\n  v = m\n  look()\n",
    ] {
        let (ok, msg) = check_source(&format!("{prelude}{body}"));
        assert!(!ok && msg.contains("AnyVal"), "accepted or wrong error: {body}: {msg}");
    }
}

// The value an `if ... is` test proves is read exactly as a `match ... is` arm reads it: shared,
// copied for a map, or faulting on a write to a copy of parsed data.
#[test]
fn test_value_proven_by_if_is_behaves_as_a_match_arm() {
    let pre = r#"import { print } from "std/io"
import { push } from "std/array"
import { readJson, writeFile } from "std/fs"
type P = { "a": Int64 }
type M = { String: Int64 }
type Ps = P[]
val fp = (p: P): Null => p["a"] = 55
val fm = (m: M): Null => m["new"] = 9
val fps = (ps: Ps): Null =>
  ps[0]["a"] = 100
  push(ps, { "a": 2 })
writeFile("PATH", "{\"v\":{\"a\":3}}")
"#;
    let json = scratch("proven_same_as_match.json");
    let pre = pre.replace("PATH", &json.display().to_string());
    let parsed = format!("val doc: AnyVal = readJson(\"{}\")\nval x: AnyVal = doc[\"v\"]\n", json.display());
    for (ty, f, source, want) in [
        ("P", "fp", "val typed: P = { \"a\": 3 }\nval x: AnyVal = typed\n", Ok(r#"{"a": 55}"#)),
        ("M", "fm", "val typed: M = { \"a\": 3 }\nval x: AnyVal = typed\n", Ok(r#"{"a": 3, "new": 9}"#)),
        ("Ps", "fps", "val typed: Ps = [{ \"a\": 4 }]\nval x: AnyVal = typed\n", Ok(r#"[{"a": 100}, {"a": 2}]"#)),
        ("M", "fm", parsed.as_str(), Err("cannot write to this copy")),
    ] {
        for test in [
            format!("if x is {ty} then {f}(x)\n"),
            format!("match x\n  is {ty} => {f}(x)\n  else => print(\"no\")\n"),
        ] {
            let src = format!("{pre}{source}{test}print(x)\n");
            match want {
                Ok(line) => assert_eq!(run(&src), [line], "{src}"),
                Err(fault) => assert!(run_expect_err(&src).contains(fault), "{src}"),
            }
        }
    }
}

const STREAM_CALLBACK_PRELUDE: &str = r#"import { print } from "std/io"
import { writeFile } from "std/fs"
import { readStream, lines, chunks, collect } from "std/stream"
import { map, filter, reduce, for, while, find, some, every, findMap, flatMap, take, drop, takeWhile, dropWhile, sliding, pairwise, zipWith, intersperse, dedup, concat, iterOf } from "std/iter"
writeFile("PATH", "a\nbb\nbb\nccc\n")
val st = () => lines(readStream("PATH"))
val it = iterOf(["a"])
val n = (x: Int32): Int32 => x
val b = (x: Int32): Boolean => true
type P = { "a": Int64 }
val show = (p: P): Null => print(p["a"])
"#;

fn stream_callback_prelude(file: &str) -> String {
    let data = scratch(file);
    STREAM_CALLBACK_PRELUDE.replace("PATH", &data.display().to_string())
}

#[test]
fn test_callbacks_over_a_stream_are_checked_against_its_element_type() {
    let prelude = stream_callback_prelude("stream_callback_refused.txt");
    for body in [
        "st().for(x => print(n(x)))",
        "st().while(x => b(x))",
        "st().map(x => n(x))",
        "st().filter(x => b(x))",
        "st().reduce(0, (a, x) => n(x))",
        "st().find(x => b(x))",
        "st().some(x => b(x))",
        "st().every(x => b(x))",
        "st().findMap(x => n(x))",
        "st().flatMap(x => [n(x)])",
        "st().takeWhile(x => b(x))",
        "st().dropWhile(x => b(x))",
        "st().zipWith([1], (x, y) => n(x))",
        "st().take(1).for(x => print(n(x)))",
        "st().drop(1).for(x => print(n(x)))",
        "st().dedup().for(x => print(n(x)))",
        "st().map(x => x).for(x => print(n(x)))",
        "st().filter(x => true).map(x => x).filter(x => b(x))",
        "st().sliding(2).for(w => print(n(w[0])))",
        "st().flatMap(x => [x]).for(x => print(n(x)))",
        "chunks(readStream(\"x\"), 3).for(x => print(n(x)))",
        "st().concat(st()).for(x => show(x))",
        "st().pairwise().for(x => show(x))",
        "st().intersperse(\"-\").for(x => show(x))",
        "it.for(x => print(n(x)))",
        "it.map(x => x).for(x => print(n(x)))",
        "val f = (s: Stream<String>): Null => s.for(x => print(n(x)))",
    ] {
        let (ok, msg) = check_source(&format!("{prelude}{body}\n"));
        assert!(!ok && msg.contains("expected"), "accepted or wrong error: {body}: {msg}");
    }
}

#[test]
fn test_callbacks_over_a_stream_run_with_typed_parameters() {
    let body = r#"val recs = () => st().map(l => { "s": l, "n": l.length() })
st().for((x, i) => print("${i} ${x}"))
print(st().filter(x => x != "a").map(x => x.length()).collect())
print(st().reduce(0, (a, x) => a + x.length()))
print(st().find(x => x == "bb"))
print(st().flatMap(x => [x, x]).collect())
print(st().takeWhile(x => x != "ccc").dedup().collect())
st().pairwise().for(p => print(p))
print(st().zipWith([1, 2], (a, b) => "${a}${b}").collect())
print(recs().filter(r => r["n"] > 1).map(r => r["s"]).collect())
print(recs().find(r => r["n"] == 3))
chunks(readStream("PATH"), 8).for(c => print("${c.length()} ${c}"))
"#;
    let prelude = format!("{}import {{ length }} from \"std/array\"\n",
        stream_callback_prelude("stream_callback_run.txt"));
    let data = scratch("stream_callback_run.txt");
    let out = run(&format!("{prelude}{}", body.replace("PATH", &data.display().to_string())));
    assert_eq!(out, [
        "0 a", "1 bb", "2 bb", "3 ccc", "[2, 2, 3]", "8", "bb",
        r#"["a", "a", "bb", "bb", "bb", "bb", "ccc", "ccc"]"#, r#"["a", "bb"]"#,
        r#"["a", "bb"]"#, r#"["bb", "bb"]"#, r#"["bb", "ccc"]"#, r#"["a1", "bb2"]"#,
        r#"["bb", "bb", "ccc"]"#, r#"{"s": "ccc", "n": 3}"#,
        "8 [97, 10, 98, 98, 10, 98, 98, 10]", "4 [99, 99, 99, 10]",
    ]);
}

// Each nesting level with a proven argument checked its failing inner call twice over. Compared
// with the same nesting without a proof, which the checker's own cost per level affects equally.
#[test]
fn test_failing_nested_calls_with_proven_arguments_do_not_multiply_the_check() {
    let mut call = r#""bad""#.to_string();
    for _ in 0..17 {
        call = format!("g(x, {call})");
    }
    let time = |param: &str, guard: &str| {
        let source = format!(
            r#"type L = Int64[]
val g = (a: L, b: Int64): Int64 => b
val f = (x: {param}): Int64 =>
{guard}  return {call}
"#
        );
        let started = std::time::Instant::now();
        let (ok, out) = check_source(&source);
        assert!(!ok, "{out}");
        started.elapsed()
    };
    let plain = time("L", "");
    let proven = time("AnyVal", "  if !(x is L) then return 0\n");
    assert!(proven < plain * 4 + std::time::Duration::from_secs(2), "plain {plain:?}, proven {proven:?}");
}

// Every call of the chain is split into a list and a stream form; a call that typed its source once
// per form, or a later pass that walked a block's statements twice, would double the work per call.
#[test]
fn test_long_chain_over_a_value_that_may_be_a_stream_checks_in_linear_time() {
    let chain = ".map(x => x + 1)".repeat(40);
    let source = format!(
        r#"import {{ map }} from "std/iter"
val f = (xs: Int32[] | Stream<Int32>) => xs{chain}
"#
    );
    let started = std::time::Instant::now();
    let (ok, out) = check_source(&source);
    assert!(ok, "{out}");
    let took = started.elapsed();
    assert!(took < std::time::Duration::from_secs(10), "{took:?}");
}

#[test]
fn test_a_callback_over_a_value_that_may_be_a_stream_is_reported_once() {
    let program = |body: &str| {
        format!(
            r#"import {{ map }} from "std/iter"
val f = (xs: Int32[] | Stream<Int32>) => xs.map(x =>
{body})
"#
        )
    };
    let (ok, out) = check_source(&program("  val g = () =>\n    val y = x + 1\n    y\n  return x\n"));
    assert!(ok, "{out}");
    // one report prints its message twice: in the header and under the span
    assert_eq!(out.matches("falls off its end and returns").count(), 2, "{out}");
    let (ok, out) = check_source(&program("  return x + nope\n"));
    assert!(!ok, "{out}");
    assert_eq!(out.matches("Undefined variable").count(), 2, "{out}");
}

/// A program converting the `AnyVal` `data` by `body`, after `type R = { "n": Int32 }`.
fn anyval_conversion(data: &str, body: &str) -> String {
    format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ push }} from "std/array"
type R = {{ "n": Int32 }}
val y: AnyVal = {data}
{body}
"#
    )
}

#[test]
fn test_an_anyval_converted_to_a_list_or_tuple_is_checked_all_the_way_down() {
    let cases = [
        (r#"["a", 1]"#, "String[]", "expected String at $[1]"),
        (r#"[["a"], [1]]"#, "String[][]", "expected String at $[1][0]"),
        (r#"[true, 1]"#, "Boolean[]", "expected Boolean at $[1]"),
        (r#"[1, 300]"#, "UInt8[]", "integer at $[1] is out of range"),
        (r#"[1, 3000000000]"#, "Int32[]", "integer at $[1] is out of range"),
        (r#"[1.5]"#, "(Int32 | Null)[]", "at $[0]"),
        (r#"[true]"#, "(Int32 | String)[]", "at $[0]"),
        (r#"[{ "m": 1 }]"#, "R[]", "missing required field \"n\" at $[0]"),
        (r#"[{ "n": "x" }]"#, "R[]", "expected an integer at $[0].n"),
        (r#"[{ "n": 1.5 }]"#, "R[]", "at $[0].n"),
        (r#"[{ "n": "x" }]"#, "R[] | Null", "at $"),
        (r#"1"#, "R[] | Null", "at $"),
        (r#"[{ "r": { "n": "x" } }]"#, r#"{ "r": R }[]"#, "expected an integer at $[0].r.n"),
        (r#"[{ "v": 2 }]"#, r#"{ "v": 1 }[]"#, "expected 1 at $[0].v"),
        (r#"[2]"#, "(1 | 3)[]", "at $[0]"),
        (r#"[1]"#, "[Int32, String]", "expected an array of length 2 at $"),
        (r#"["x", 1]"#, "[Int32, String]", "expected an integer at $[0]"),
    ];
    // The conversion itself faults: nothing is read afterwards.
    let routes = [
        "val r: T = y",
        "val f = (r: T) => print(\"called\")\nf(y)",
        "val f = (): T => y\nval r = f()",
    ];
    for (data, ty, problem) in cases {
        for route in routes {
            let src = anyval_conversion(data, &format!("{}\nprint(\"converted\")", route.replace('T', ty)));
            let err = run_expecting_fault(&src);
            assert!(err.contains(problem), "{ty} <- {data} via {route}: {err}");
        }
    }
}

#[test]
fn test_an_anyval_is_checked_wherever_it_becomes_a_typed_list() {
    let routes = [
        "var r: String[] = []\nr = y",
        "val r: String[][] = [y]",
        "var r: { \"xs\": String[] } = { \"xs\": [] }\nr[\"xs\"] = y",
        "var r: { String: String[] } = {}\nr[\"a\"] = y",
        "val f = (c: Boolean): String[] => if c then y else []\nval r = f(true)",
        "val f = <T>(x: T, v: T[]) => v\nval r = f(\"s\", y)",
        "val f = <T>(x: T, v: AnyVal): T[] => v\nval r = f(\"s\", y)",
        "val f = (v: String[]) => v\nval r = y.f()",
    ];
    for route in routes {
        let src = anyval_conversion(r#"["a", 1]"#, &format!("{route}\nprint(\"converted\")"));
        let err = run_expecting_fault(&src);
        assert!(
            err.contains("an AnyVal value used as String[] is wrong: expected String at $[1] (check it with `match v is String[]` first)"),
            "{route}: {err}"
        );
    }
    let src = anyval_conversion(
        r#"["a", 1]"#,
        "import { async, await } from \"std/async\"\nval f = (v: String[]) => \"ran\"\nprint(toString(await(async(() => f(y)))))",
    );
    let out = run(&src).join("\n");
    assert!(out.contains("\"type\": \"error\"") && out.contains("expected String at $[1]"), "{out}");
}

#[test]
fn test_a_checked_anyval_conversion_keeps_its_sharing() {
    let src = anyval_conversion(
        r#"["a"]"#,
        r#"val h: String[] = y
push(h, "b")
push(y, "c")
print(toString(h))
print(toString(y))
val z: AnyVal = [{ "n": 1 }, { "n": 2, "extra": true }]
var rs: R[] = z
rs[0]["n"] = 7
print(toString(rs[0]["n"]))
print(toString(z[0]["n"]))
val w: AnyVal = [{ "n": 1 }, { "m": 2 }]
val opt: { "n": Int32 | Null }[] = w
print(toString(opt))
val f: AnyVal = [1, 2]
val fs: Float64[] = f
print(toString(fs))"#,
    );
    assert_eq!(
        run(&src),
        [r#"["a", "b", "c"]"#, r#"["a", "b", "c"]"#, "7", "1", r#"[{"n": 1}, {"n": null}]"#, "[1.0, 2.0]"]
    );
}

#[test]
fn test_an_anyval_cannot_become_a_list_of_functions() {
    let err = run_expect_err(&anyval_conversion("[1]", "val r: ((Int32) => Int32)[] = y"));
    assert!(err.contains("a function inside it cannot be checked"), "{err}");
}

#[test]
fn test_a_typed_list_held_as_an_anyval_is_checked_against_another_type() {
    let prelude = "type Src = { \"n\": Float64, \"s\": String }\nval src: Src[] = [{ \"n\": 1.5, \"s\": \"a\" }]\nval z: AnyVal = src";
    let same = anyval_conversion(
        "0",
        &format!("{prelude}\nval r: {{ \"s\": String }}[] = z\nprint(toString(r[0][\"s\"]))\nval f = (x: {{ \"s\": String }}[]) => print(x[0][\"s\"])\nf(z)\nval g = (): {{ \"s\": String }}[] => z\nprint(g()[0][\"s\"])"),
    );
    assert_eq!(run(&same), ["a", "a", "a"]);
    for (ty, problem) in [("R[]", "at $[0].n"), ("{ \"n\": Float64, \"s\": Int32 }[]", "at $[0].s")] {
        let err = run_expecting_fault(&anyval_conversion("0", &format!("{prelude}\nval r: {ty} = z\nprint(\"converted\")")));
        assert!(err.contains(problem), "{ty}: {err}");
    }
}

#[test]
fn test_refused_anyval_names_the_from_json_call_of_the_declared_type() {
    let prelude = r#"import { readJson } from "std/fs"
type Config = { "port": Int32 }
type Holder = { "c": Config }
val v: AnyVal = 1
"#;
    for (use_of_it, call) in [
        ("val c: Config = readJson(\"c\")\n", "`Config.fromJson(v)`"),
        ("val f = (c: Config) => c\nf(readJson(\"c\"))\n", "`Config.fromJson(v)`"),
        ("val f = (): Config => readJson(\"c\")\n", "`Config.fromJson(v)`"),
        ("val h: Holder = { \"c\": readJson(\"c\") }\n", "`Config.fromJson(v)`"),
        ("val h: Holder = { \"c\": v }\n", "`Config.fromJson(v)`"),
        ("val l: Config[] = readJson(\"c\")\n", "`Config[].fromJson(v)`"),
        ("val n: Config | Null = readJson(\"c\")\n", "`T.fromJson(v)`"),
        ("val i: Int32 = readJson(\"c\")\n", "`Int32.fromJson(v)`"),
    ] {
        let msg = run_expect_err(&format!("{prelude}{use_of_it}"));
        assert!(msg.contains(call), "{use_of_it}: {msg}");
    }
    let msg = run_expect_err(&format!("{prelude}type F = {{ \"f\": (Int32) => Int32 }}\nval f: F = v\n"));
    assert!(!msg.contains("fromJson"), "{msg}");
}

/// An `is` test reads tags and data, so it is refused where passing it would claim a function
/// signature that nothing has checked.
fn unprovable_test(decls_and_body: &str, what: &str) {
    let err = run_expect_err(&format!(
        "import {{ print }} from \"std/io\"\ntype Fn = (Int32) => Int32\n{decls_and_body}\n"
    ));
    assert!(err.contains("cannot be tested") && err.contains(what), "{err}");
}

const BAD_RECORD: &str = "type F = { \"a\": Int32, \"f\": Fn }\nval v: AnyVal = { \"a\": 1, \"f\": \"text\" }\n";

#[test]
fn test_is_function_signature_refused_on_anyval() {
    unprovable_test("val v: AnyVal = 1\nprint(if v is Fn then \"y\" else \"n\")", "signature of a function");
}

#[test]
fn test_is_record_holding_a_function_refused_on_anyval() {
    unprovable_test(&format!("{BAD_RECORD}print(if v is F then \"y\" else \"n\")"), "signature of a function");
}

#[test]
fn test_match_is_record_holding_a_function_refused_on_anyval() {
    unprovable_test(
        &format!("{BAD_RECORD}print(match v\n  is F => \"y\"\n  else => \"n\")"),
        "signature of a function",
    );
}

#[test]
fn test_has_narrows_nothing_so_it_is_not_refused() {
    let out = run(&format!(
        "import {{ print }} from \"std/io\"\ntype Fn = (Int32) => Int32\n{BAD_RECORD}print(if v has F then \"y\" else \"n\")"
    ));
    assert_eq!(out.len(), 1);
}

#[test]
fn test_object_pattern_with_a_function_field_refused_on_anyval() {
    unprovable_test(&format!("{BAD_RECORD}print(if v is {{ \"f\": Fn }} then \"y\" else \"n\")"), "signature of a function");
}

#[test]
fn test_object_pattern_with_an_undeclared_function_field_refused() {
    unprovable_test(
        "val g = (u: { \"n\": Int32 }): String => if u is { \"f\": Fn } then \"y\" else \"n\"",
        "signature of a function",
    );
}

#[test]
fn test_is_function_list_and_map_refused_on_anyval() {
    for target in ["Fn[]", "{ String: Fn }", "{ \"f\": Fn | Null }"] {
        unprovable_test(
            &format!("type T = {target}\nval v: AnyVal = 1\nprint(if v is T then \"y\" else \"n\")"),
            "signature of a function",
        );
    }
}

#[test]
fn test_is_handle_element_types_refused_on_anyval() {
    for target in ["Iterator<Int32>", "Stream<Int32>", "Promise<Int32>", "Shared<Int32>"] {
        unprovable_test(
            &format!("type T = {{ \"h\": {target} }}\nval v: AnyVal = 1\nprint(if v is T then \"y\" else \"n\")"),
            "holds",
        );
    }
}

#[test]
fn test_is_refused_between_union_members_that_differ_only_in_a_signature() {
    unprovable_test(
        "val g = (u: Fn | ((String) => String)): String => if u is Fn then \"y\" else \"n\"",
        "signature of a function",
    );
    unprovable_test(
        "type A = { \"f\": Fn }\ntype B = { \"f\": (String) => String }\nval g = (u: A | B): String => if u is A then \"y\" else \"n\"",
        "signature of a function",
    );
}

#[test]
fn test_is_function_signature_refused_on_a_generic_value() {
    unprovable_test("val g = <T>(x: T): String => if x is Fn then \"y\" else \"n\"", "type `T`");
}

#[test]
fn test_is_still_chooses_between_union_members_holding_functions() {
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"

type Fn = (Int32) => Int32
type A = { "type": "a", "f": Fn }
type B = { "type": "b", "f": (String) => String }
type H = { "run": Fn, "name": String }
type W = { "f": Fn, "n": Int32 }
type X = { "f": String, "n": Int32 }

val tagged = (u: A | B): String =>
  if u is A then return toString(u["f"](2))
  return "other"

val orError = (h: H | Error): String =>
  return match h
    is H => toString(h["run"](4))
    else => "error"

val orNull = (h: H | Null): String =>
  if h is H then return toString(h["run"](5))
  return "null"

val byFieldKind = (u: W | X): String =>
  if u is W then return toString(u["f"](u["n"]))
  return "text"

val scalar = (u: Int32 | Fn): String =>
  if u is Fn then return toString(u(2))
  return "int"

val inc = (x: Int32): Int32 => x + 1
val b: B = { "type": "b", "f": (s: String): String => s }
val x: X = { "f": "s", "n": 1 }
val v: AnyVal = { "f": "text" }
print(tagged({ "type": "a", "f": inc }))
print(tagged(b))
print(orError({ "run": inc, "name": "h" }))
print(orError({ "type": "error", "message": "m" }))
print(orNull({ "run": inc, "name": "h" }))
print(orNull(null))
print(byFieldKind({ "f": inc, "n": 6 }))
print(byFieldKind(x))
print(scalar(inc))
print(scalar(4))
print(if v is Function then "function" else "not a function")
"#);
    assert_eq!(out, ["3", "other", "5", "error", "6", "null", "7", "text", "3", "int", "not a function"]);
}

#[test]
fn test_from_json_rejects_text_for_a_function_field() {
    let out = run(r#"
import { print } from "std/io"
import { fromJson } from "std/json"

type W = { "f": (Int32) => Int32 }

print(match W.fromJson({ "f": "text" })
  is Error => "rejected"
  else => "accepted")
"#);
    assert_eq!(out, ["rejected"]);
}

#[test]
fn test_an_integer_literal_type_holds_from_json_is_and_match_to_its_value() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { readJson, writeFile } from "std/fs"
type Top = -3
type Either = 1 | -2
type V = { "ver": 1 }
type Neg = { "ver": -2 }
type Vs = V[]
type Es = Either[]
val show = (s: String) =>
  writeFile("@FILE@", s)
  val y: AnyVal = readJson("@FILE@")
  val is_ = [y is Top, y is Either, y is V, y is Neg, y is Vs, y is Es]
  val matched = match y
    is V => "V"
    is Es => "Es"
    else => "no"
  val from = [!(Top.fromJson(y) is Error), !(Either.fromJson(y) is Error), !(V.fromJson(y) is Error), !(Neg.fromJson(y) is Error), !(Vs.fromJson(y) is Error), !(Es.fromJson(y) is Error)]
  print("${toString(is_)} ${matched} ${toString(from)}")
show("-3")
show("2")
show("-2")
show("{\"ver\": 1}")
show("{\"ver\": 2}")
show("{\"ver\": -2}")
show("{\"ver\": 1.0}")
show("[{\"ver\": 1}]")
show("[{\"ver\": 1}, {\"ver\": 2}]")
show("[1, -2]")
show("[1, 2]")
show("[1.0]")
show("-3.0")
"#;
    let row = |is_: [u8; 6], matched: &str, from: [u8; 6]| {
        let list = |bits: [u8; 6]| format!("[{}]", bits.map(|b| (b == 1).to_string()).join(", "));
        format!("{} {matched} {}", list(is_), list(from))
    };
    assert_eq!(
        run(&src.replace("@FILE@", scratch("lin_literal_values.json").to_str().unwrap())),
        [
            row([1, 0, 0, 0, 0, 0], "no", [1, 0, 0, 0, 0, 0]),
            row([0, 0, 0, 0, 0, 0], "no", [0, 0, 0, 0, 0, 0]),
            row([0, 1, 0, 0, 0, 0], "no", [0, 1, 0, 0, 0, 0]),
            row([0, 0, 1, 0, 0, 0], "V", [0, 0, 1, 0, 0, 0]),
            row([0, 0, 0, 0, 0, 0], "no", [0, 0, 0, 0, 0, 0]),
            row([0, 0, 0, 1, 0, 0], "no", [0, 0, 0, 1, 0, 0]),
            // Inside a value, a float is not an integer literal.
            row([0, 0, 0, 0, 0, 0], "no", [0, 0, 0, 0, 0, 0]),
            row([0, 0, 0, 0, 1, 0], "no", [0, 0, 0, 0, 1, 0]),
            row([0, 0, 0, 0, 0, 0], "no", [0, 0, 0, 0, 0, 0]),
            row([0, 0, 0, 0, 0, 1], "Es", [0, 0, 0, 0, 0, 1]),
            row([0, 0, 0, 0, 0, 0], "no", [0, 0, 0, 0, 0, 0]),
            row([0, 0, 0, 0, 0, 0], "no", [0, 0, 0, 0, 0, 0]),
            // On its own, it is compared by value.
            row([1, 0, 0, 0, 0, 0], "no", [1, 0, 0, 0, 0, 0]),
        ]
    );
}

#[test]
fn test_anyval_is_refused_for_a_union_holding_a_record_at_every_binding_site() {
    let prelude = r#"type C = { "a": Int32 }
type D = { "b": String }
type M = { String: Int32 }
val v: AnyVal = { "a": "text" }
"#;
    for use_of_it in [
        "val c: C | Null = v\n",
        "val c: C | Error = v\n",
        "val c: C | D = v\n",
        "val c: { String: C } | Null = v\n",
        "val f = (c: C | Null) => c\nf(v)\n",
        "val f = (): C | Null => v\n",
        "val f = (c: C | Null = v) => c\n",
        "var c: C | Null = null\nc = v\n",
        "type H = { \"c\": C | Null }\nval h: H = { \"c\": v }\n",
        "val l: (C | Null)[] = [v]\n",
        "val m: { String: C | Null } = { \"k\": v }\n",
        "val t: [C | Null, Int32] = [v, 1]\n",
        "type Box<T> = { \"item\": T | Null }\nval b: Box<C> = { \"item\": v }\n",
        "val f = <T>(x: T | Null, y: T) => y\nval c: C = { \"a\": 1 }\nval r: C | Null = f(c, v)\n",
    ] {
        let msg = run_expect_err(&format!("{prelude}{use_of_it}"));
        assert!(msg.contains("AnyVal") && msg.contains("fromJson"), "{use_of_it}: {msg}");
    }
    // Checked when run: a discriminated sum as it is converted, a map of numbers as it is read.
    let checked = "type A = { \"k\": \"a\" }\ntype B = { \"k\": \"b\" }\nval s: A | B = v\nval n: A | B | Null = v\nval m: M | Null = v\n";
    let (ok, out) = check_source(&format!("{prelude}{checked}"));
    assert!(ok, "{out}");
    let msg = run_expect_err(&format!("{prelude}val c: C | Null = v\n"));
    assert!(msg.contains("type T = C | Null") && msg.contains("`match v is C"), "{msg}");
}

#[test]
fn test_a_narrowed_or_decoded_value_is_accepted_for_a_union_holding_a_record() {
    let src = r#"import { print } from "std/io"
type C = { "a": Int32 }
type MaybeC = C | Null
val d: C = { "a": 0 }
val show = (c: C | Null) => if c != null then print(c["a"] + 1) else print("null")
val pick = (v: AnyVal): C | Null => if v is C then v else null
val early = (v: AnyVal): C | Null =>
  if !(v is C) then return null
  return v
val run = (v: AnyVal) =>
  if v is C then
    val c: C | Null = v
    val e: C | Error = v
    show(c)
    show(v)
  val l: (C | Null)[] = [if v is C then v else null]
  show(l[0])
  show(pick(v))
  show(early(v))
  show(match v
    is C => v
    else => null)
run({ "a": 4 })
run(null)
val n: AnyVal = null
val m = MaybeC.fromJson(n)
if m is Error then print("error") else show(m)
val s: String | Null = n
print(s)
"#;
    let mut want = vec!["5"; 6];
    want.extend(["null"; 4]);
    want.extend(["null", "null"]);
    assert_eq!(run(src), want);
}

/// The refusal of `val c: <ty> = v`, `v` being an `AnyVal`.
fn anyval_refusal(ty: &str) -> String {
    let msg = run_expect_err(&format!(
        r#"type C = {{ "a": Int32 }}
type A = {{ "k": "a", "n": Int32 }}
type E = {{ "t": String, "value": Int32 }}
type G = {{ "t": String, "error": String }}
type N = {{ String: C }}
type F = {{ "a": Int32, "f": (Int32) => Int32 }}
val v: AnyVal = 1
val c: {ty} = v
"#
    ));
    assert!(msg.contains("AnyVal"), "{ty}: {msg}");
    msg
}

#[test]
fn test_anyval_is_refused_for_a_record_or_null() {
    let msg = anyval_refusal("C | Null");
    assert!(msg.contains("type T = C | Null") && msg.contains("`T.fromJson(v)`"), "{msg}");
}

#[test]
fn test_anyval_is_refused_for_a_single_tagged_record_or_null() {
    let msg = anyval_refusal("A | Null");
    assert!(msg.contains("type T = A | Null") && msg.contains("`T.fromJson(v)`"), "{msg}");
}

#[test]
fn test_anyval_is_refused_for_a_record_or_error() {
    let msg = anyval_refusal("C | Error");
    assert!(msg.contains("`C.fromJson(v)`"), "{msg}");
}

#[test]
fn test_anyval_is_refused_for_records_without_a_literal_tag() {
    let msg = anyval_refusal("E | G");
    assert!(msg.contains("type T = E | G") && msg.contains("`T.fromJson(v)`"), "{msg}");
}

#[test]
fn test_anyval_is_refused_for_a_map_of_records_or_null() {
    let msg = anyval_refusal("N | Null");
    assert!(msg.contains("type T = N | Null") && msg.contains("`T.fromJson(v)`"), "{msg}");
}

#[test]
fn test_anyval_refusal_of_a_record_holding_a_function_offers_no_decode() {
    for ty in ["F", "F | Null"] {
        let msg = anyval_refusal(ty);
        assert!(!msg.contains("fromJson"), "{ty}: {msg}");
    }
}

#[test]
fn test_an_anyval_beside_a_literal_is_checked_like_one_on_its_own() {
    let prelude = "val yes = (b: Boolean): Boolean => b\nval e: R[] = []\nval none: R[] | Null = null\ntype H = { \"f\": R[] }";
    let bodies = [
        "val r: R[] = if yes(true) then y else []",
        "val r: R[] = if yes(false) then [] else y",
        "val r: R[] = if yes(true) then y else [{ \"n\": 1 }]",
        "val r: R[] = if yes(true) then (if yes(true) then y else e) else []",
        "val r: R[] = match 1\n  is 1 => y\n  else => []",
        "val r: R[] = y ?? []",
        "val r: R[] = none ?? y",
        "val f = (): R[] => if yes(true) then y else []\nf()",
        "val f = (): R[] =>\n  val q = 1\n  return if yes(true) then y else []\nf()",
        "val f = (x: R[]) => print(toString(x))\nf(if yes(true) then y else [])",
        "val f = (x: R[] = if yes(true) then y else []) => print(toString(x))\nf()",
        "var v: R[] = e\nv = if yes(true) then y else []",
        "val h: H = { \"f\": if yes(true) then y else [] }",
        "val h: H | Null = if yes(true) then { \"f\": y } else null",
        "val l: R[][] = [if yes(true) then y else []]",
        "val m: { String: R[] } = { \"k\": if yes(true) then y else [] }",
    ];
    for body in bodies {
        let src = anyval_conversion("[{ \"n\": \"x\" }]", &format!("{prelude}\n{body}\nprint(\"converted\")"));
        let err = run_expecting_fault(&src);
        assert!(err.contains("expected an integer at $[0].n"), "{body}: {err}");
    }
    let good = anyval_conversion(
        "[{ \"n\": 7 }]",
        &format!("{prelude}\nval a: R[] = if yes(true) then y else []\nval b: R[] = if yes(false) then y else []\nprint(toString([a, b]))"),
    );
    assert_eq!(run(&good), ["[[{\"n\": 7}], []]"]);
}

#[test]
fn test_anyval_is_refused_for_a_record_on_a_branch_as_on_its_own() {
    let prelude = "val yes = (b: Boolean): Boolean => b\nval e: R = { \"n\": 1 }\nval none: R | Null = null\ntype H = { \"f\": R }";
    for (ty, body) in [
        ("R", "val r: R = if yes(true) then y else e"),
        ("R", "val r: R = if yes(false) then e else y"),
        ("R", "val r: R = if yes(true) then y else { \"n\": 1 }"),
        ("R", "val r: R = match 1\n  is 1 => y\n  else => e"),
        ("R", "val r: R = if yes(true) then\n  val q = 1\n  y\nelse e"),
        ("R", "val r: R = none ?? y"),
        ("R", "val f = (): R => if yes(true) then y else e"),
        ("R", "val f = (x: R) => print(toString(x))\nf(if yes(true) then y else e)"),
        ("R", "var v: R = e\nv = if yes(true) then y else e"),
        ("R", "val h: H | Null = if yes(true) then { \"f\": y } else null"),
        ("R", "val l: R[] = [if yes(true) then y else e]"),
        ("R | Null", "val r: R | Null = if yes(true) then y else null"),
        ("R | Error", "val r: R | Error = if yes(true) then y else e"),
    ] {
        let msg = run_expect_err(&anyval_conversion("{ \"n\": \"x\" }", &format!("{prelude}\n{body}")));
        let refused = msg.contains("got AnyVal") || msg.contains("has type AnyVal, expected");
        assert!(refused, "{ty}: {body}: {msg}");
    }
}

const UNION_RESULT_PRELUDE: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { count, take, reduce, range } from "std/iter"

type T = { "k": "leaf", "v": Int32 } | { "k": "node", "n": Int32 }
val seed: T = { "k": "leaf", "v": 7 }
val xs: T[] = [seed, seed]
val one: Int32 = 1
val keep = <U>(u: U, f: (U) => U): U => f(u)
val orText = <U>(u: U, bad: Boolean): U | String => u
val orInt = <U>(u: U, bad: Boolean): U | Int32 => u
val orSkip = <U>(u: U, bad: Boolean): U | { "type": "skip" } => u
val orNothing = <U>(u: U, bad: Boolean): U | Null | Error => u
val mapped = <U>(u: U, f: (U) => U): U | String => f(u)
val made = <U>(f: () => U): U | Error => f()
"#;

/// Each `(expected type, call)` in the positions that hand a call its expected type: an annotated
/// `val`, a declared return type, a `return`, and an argument.
fn assert_in_every_expected_position(cases: &[(&str, &str)], printed: &str) {
    for (ty, call) in cases {
        for body in [
            format!("val r: {ty} = {call}\nprint(toString(r))"),
            format!("val f = (): {ty} => {call}\nprint(toString(f()))"),
            format!("val f = (): {ty} =>\n  val q = 1\n  return {call}\nprint(toString(f()))"),
            format!("val use = (r: {ty}) => print(toString(r))\nuse({call})"),
        ] {
            let src = format!("{UNION_RESULT_PRELUDE}\n{body}");
            assert_eq!(run(&src), [printed], "{body}");
        }
    }
}

const SEED_PRINTED: &str = "{\"k\": \"leaf\", \"v\": 7}";

#[test]
fn test_an_annotated_callback_fixes_the_type_parameter_over_the_expected_union() {
    assert_in_every_expected_position(
        &[
            ("T | Error", "count(0).take(3).reduce(seed, (acc: T, s): T => acc)"),
            ("T | Null | Error", "count(0).take(3).reduce(seed, (acc: T, s): T => acc)"),
            ("T | Error", "xs.reduce(seed, (acc: T, s): T => acc)"),
            ("T | Null", "xs.reduce(seed, (acc: T, s): T => acc)"),
            ("T | Int32", "xs.reduce(seed, (acc: T, s): T => acc)"),
            ("T | { \"type\": \"skip\" }", "xs.reduce(seed, (acc: T, s): T => acc)"),
            ("T | Error", "range(0, 3).reduce(seed, (acc: T, s): T => acc)"),
            ("T | Null", "keep(seed, (a: T): T => a)"),
            ("T | Error", "seed.keep((a: T): T => a)"),
            ("T | String", "keep(keep(seed, (a: T): T => a), (a: T): T => a)"),
        ],
        SEED_PRINTED,
    );
}

#[test]
fn test_an_argument_fixes_the_type_parameter_where_the_callback_cannot_take_the_expected_union() {
    assert_in_every_expected_position(
        &[("T | Null", "xs.reduce(seed, (a, s): T => a)")],
        SEED_PRINTED,
    );
    assert_in_every_expected_position(&[("Int32 | Null", "xs.reduce(one, (a, s) => a + 1)")], "3");
    let nested = "zs.reduce(one, (a, s) =>\n  val q: Int32 | Null = zs.reduce(one, (b, t) => b + 1)\n  return a + 1\n)";
    let src = format!("{UNION_RESULT_PRELUDE}\nval zs: Int32[] = [1]\nval r: Int32 | Null = {nested}\nprint(toString(r))");
    assert_eq!(run(&src), ["2"]);
}

#[test]
fn test_members_a_union_result_already_covers_are_not_given_to_its_type_parameter() {
    assert_in_every_expected_position(
        &[
            ("T | String", "orText(seed, false)"),
            ("T | Int32", "orInt(seed, false)"),
            ("T | { \"type\": \"skip\" }", "orSkip(seed, false)"),
            ("T | Null | Error", "orNothing(seed, false)"),
            ("T | String", "mapped(seed, (a: T): T => a)"),
            ("T | String | Null", "mapped(seed, (a: T): T => a)"),
            ("T | Error", "made(() => { \"k\": \"leaf\", \"v\": 7 })"),
        ],
        SEED_PRINTED,
    );
    assert_in_every_expected_position(&[("{ String: Int64 } | Error", "made(() => {})")], "{}");
    assert_in_every_expected_position(&[("Int64[] | Error", "made(() => [])")], "[]");
    // The argument's type overlaps the fixed member.
    assert_in_every_expected_position(
        &[("String", "orText(\"a\", false)"), ("String | Null", "mapped(\"a\", (s: String): String => s)")],
        "a",
    );
}

#[test]
fn test_a_result_the_expected_union_does_not_cover_is_still_refused() {
    let src = format!("{UNION_RESULT_PRELUDE}\nval f = (): T | Null => count(0).take(3).reduce(seed, (acc: T, s): T => acc)");
    let msg = run_expect_err(&src);
    assert!(msg.contains("Expected type") && msg.contains("Null"), "{msg}");
}

/// A reducer whose accumulator cannot be the whole expected union, under each literal seed.
#[test]
fn test_a_literal_seed_fixes_the_type_parameter_over_the_expected_union() {
    let cases = [
        ("Int32[]", "[1, 2]", "Int32 | String", "xs.reduce(0, (acc, x) => acc + x)", "3"),
        ("Int32[]", "[1, 2]", "Int64 | String", "xs.reduce(-1, (acc, x) => acc + x)", "2"),
        ("Int64[]", "[3000000000, 1]", "Int64 | String", "xs.reduce(0, (acc, x) => acc + x)", "3000000001"),
        ("Float64[]", "[1.5, 2.0]", "Float64 | Null", "xs.reduce(0.0, (acc, x) => acc + x)", "3.5"),
        ("Float64[]", "[1.5, 2.0]", "Float64 | String", "xs.reduce(0, (acc, x) => acc + x)", "3.5"),
        ("Int32[]", "[1, 2]", "Int64 | Float64", "xs.reduce(0, (acc, x) => acc + x)", "3"),
        ("Int32[]", "[1, 2]", "Int32[] | String", "xs.reduce([], (acc, x) => [...acc, x])", "[1, 2]"),
        ("Int64[]", "[1, 2]", "Int64[] | Null", "xs.reduce([], (acc, x) => [...acc, x])", "[1, 2]"),
        ("Int32[]", "[1, 2]", "Int64[] | String", "xs.reduce([0], (acc, x) => [...acc, x])", "[0, 1, 2]"),
        ("String[]", "[\"a\"]", "{ String: Int32 } | String", "xs.reduce({}, (acc, x) => { ...acc, [x]: 1 })", "{\"a\": 1}"),
        ("String[]", "[\"a\", \"b\"]", "String | Null", "xs.reduce(\"\", (acc, x) => acc.trim().padEnd(2, x))", "aa"),
        ("Int32[]", "[1, 2]", "Boolean | String", "xs.reduce(true, (acc, x) => !acc)", "true"),
    ];
    for (input, value, ty, call, printed) in cases {
        for body in [
            format!("val f = (xs: {input}): {ty} => {call}\nprint(toString(f({value})))"),
            format!("val xs: {input} = {value}\nval r: {ty} = {call}\nprint(toString(r))"),
        ] {
            let src = format!(
                "import {{ print }} from \"std/io\"\nimport {{ toString, trim, padEnd }} from \"std/string\"\nimport {{ reduce }} from \"std/iter\"\n{body}"
            );
            assert_eq!(run(&src), [printed], "{body}");
        }
    }
}

const WIDENING_PRELUDE: &str = r#"
import { print } from "std/io"
import { reduce } from "std/iter"
type R = { "n": Int64, "f": Float64, "u": UInt32 }
val big: Int64[] = [3000000000, 3000000000]
val fs: Float32[] = [1.5, 2.0]
val us: UInt32[] = [3000000000, 3]
val rs: R[] = [{ "n": 3000000000, "f": 0.5, "u": 4000000000 }, { "n": 3000000000, "f": 0.25, "u": 1 }]
val rows: Int64[][] = [[3000000000, 1], [3000000000]]
val fold = <A>(seed: A, f: (A, Int64) => A): A => f(f(seed, 3000000000), 3000000000)
val scan = <A, T>(seed: A, xs: T[], f: (A, T) => A): A[] => xs.reduce([seed], (acc, x) => [...acc, f(acc[0], x)])
val apply = <A>(f: (A) => A, seed: A): A => f(seed)
"#;

/// A literal seed is only `Int32` by default: it takes the type the callback returns.
#[test]
fn test_a_literal_seed_takes_the_wider_type_its_callback_returns() {
    let cases = [
        ("big.reduce(0, (acc, x) => acc + x)", "6000000000"),
        ("reduce(big, 0, (acc, x) => x + acc)", "6000000000"),
        ("big.reduce(1, (acc, x) => acc * x)", "9000000000000000000"),
        ("big.reduce(-1, (acc, x) => acc + x)", "5999999999"),
        ("big.reduce(0, (acc, x: Int64): Int64 => acc + x)", "6000000000"),
        ("big.reduce(0, (acc, x) => if x > acc then x else acc)", "3000000000"),
        ("big.reduce(0, (acc, x) => acc + 2000000000 + 2000000000 + x)", "14000000000"),
        ("fs.reduce(0, (acc, x) => acc + x)", "3.5"),
        ("us.reduce(0, (acc, x) => acc + x)", "3000000003"),
        ("rs.reduce(0, (acc, r) => acc + r[\"n\"])", "6000000000"),
        ("rs.reduce(0, (acc, r) => acc + r[\"f\"])", "0.75"),
        ("rs.reduce(0, (acc, r) => acc + r[\"u\"])", "4000000001"),
        ("rows.reduce(0, (acc, r) => acc + r.reduce(0, (b, y) => b + y))", "6000000001"),
        ("fold(0, (a, x) => a + x)", "6000000000"),
        ("scan(0, big, (a, x) => a + x)", "[0, 3000000000, 3000000000]"),
        ("apply((a) => a + big[0], 0)", "3000000000"),
        ("big.reduce({ \"s\": 0 }, (acc, x) => { \"s\": acc[\"s\"] + x })", "{\"s\": 6000000000}"),
    ];
    for (call, printed) in cases {
        let src = format!("{WIDENING_PRELUDE}\nval r = {call}\nprint(\"${{r}}\")");
        assert_eq!(run(&src), [printed], "{call}");
    }
}

/// Each level types its callback again only once, so a deep nest of folds that all widen checks.
#[test]
fn test_nested_widening_folds_are_typed_in_linear_time() {
    let mut fold = "1".to_string();
    for level in (0..24).rev() {
        fold = format!("big.reduce(0, (a{level}, x{level}) => x{level} + {fold})");
    }
    let src = format!("{WIDENING_PRELUDE}\nval r = {fold}\nprint(\"checked\")");
    assert!(lin_check_ok_source(&src));
}

#[test]
fn test_a_seed_of_a_fixed_type_keeps_it() {
    let cases = [
        (
            "val zero: Int32 = 0\nval r = big.reduce(zero, (acc, x) => acc + x)",
            "the running value starts as Int32 but the callback returns Int64",
            "val start: Int64 = 0",
        ),
        (
            "val r = big.reduce(0, (acc: Int32, x) => acc + x)",
            "the running value is annotated Int32 but the callback returns Int64",
            "annotate it `Int64`",
        ),
        (
            "val r: Int32 = big.reduce(0, (acc, x) => acc + x)",
            "the running value must be Int32, as the result of this call, but the callback returns Int64",
            "declare it `Int64`",
        ),
        (
            "val zero: Int32 = 0\nval r = big.reduce(zero, (acc, x) => if x > 0 then \"s\" else x)",
            "the running value starts as Int32 but the callback returns String | Int64",
            "val start: String | Int64 = ",
        ),
        (
            "val rows: Int64[][] = [big]\nval r = rows.reduce(0, (acc, row) => row.reduce(acc, (b, y) => b + y))",
            "the running value starts as Int32 but the callback returns Int64",
            "give `acc` the wider type",
        ),
        (
            "val r = big.reduce([0], (acc, x) => [acc[0] + x])",
            "the running value starts as Int32[] but the callback returns Int64[]",
            "val start: Int64[] = [0]",
        ),
        (
            "val r = big.reduce(0, (acc, x) => \"s\")",
            "the running value starts as Int32 but the callback returns String",
            "val start: Int32 | String = 0",
        ),
        (
            "val z = { \"n\": 0 }\nval r = big.reduce(z, (acc, x) => { \"n\": acc[\"n\"] + x })",
            "the running value starts as { \"n\": Int32 } but the callback returns { \"n\": Int64 }",
            "val start: { \"n\": Int64 } = ",
        ),
        (
            "val walk = <T, U>(xs: T[], start: U, step: (U, T) => U): U => xs.reduce(start, step)\nval zero: Int32 = 0\nval r = big.walk(zero, (acc, x) => acc + x)",
            "the running value starts as Int32 but the callback returns Int64",
            "val start: Int64 = 0",
        ),
    ];
    for (body, message, help) in cases {
        let msg = run_expect_err(&format!("{WIDENING_PRELUDE}\n{body}"));
        assert!(msg.contains(message), "{body}: {msg}");
        assert!(msg.contains(help), "{body}: {msg}");
    }
}

/// What the running value's type error suggests must itself be accepted.
#[test]
fn test_the_types_suggested_for_a_running_value_check() {
    for body in [
        "val start: Int64 = 0\nval r = big.reduce(start, (acc, x) => acc + x)",
        "val r = big.reduce(0, (acc: Int64, x) => acc + x)",
        "val r: Int64 = big.reduce(0, (acc, x) => acc + x)",
        "val start: Int32 | String = 0\nval r = big.reduce(start, (acc, x) => \"s\")",
        "val start: Int64[] = [0]\nval r = big.reduce(start, (acc, x) => [acc[0] + x])",
        "val start: { \"n\": Int64 } = { \"n\": 0 }\nval r = big.reduce(start, (acc, x) => { \"n\": acc[\"n\"] + x })",
    ] {
        let src = format!("{WIDENING_PRELUDE}\n{body}");
        assert!(lin_check_ok_source(&src), "{body}");
    }
}

#[test]
fn test_another_mistake_in_a_fold_is_reported_as_itself() {
    let src = format!("{WIDENING_PRELUDE}\nval zero: Int32 = 0\nval r = big.reduce(zero, (acc, x) => acc.nope + x + gone)");
    let msg = run_expect_err(&src);
    assert!(!msg.contains("running value"), "{msg}");
}

/// Neither typing of the callback fits, so the report is the mistake in it, not the seed.
#[test]
fn test_a_callback_mistake_under_an_expected_union_is_reported_in_the_callback() {
    let cases = [
        ("{ String: Int32 } | String", "xs.reduce({}, (acc, x) => { ...acc, [x]: \"bad\" })", "Expected type Int32, got String"),
        ("{ String: Int32 } | String", "xs.reduce({}, (acc, x) => 5)", "Expected type { String: Int32 }, got Int32"),
        ("Int32 | String", "xs.reduce(0, (acc, x) => true)", "Expected type Int32, got Boolean"),
        ("Int32 | String", "xs.reduce(0, (acc, x) => acc + x.length() + nope)", "Undefined variable 'nope'"),
    ];
    for (ty, call, message) in cases {
        let src = format!(
            "import {{ reduce }} from \"std/iter\"\nimport {{ length }} from \"std/string\"\nval f = (xs: String[]): {ty} => {call}"
        );
        let msg = run_expect_err(&src);
        assert!(msg.contains(message), "{call}: {msg}");
        assert!(!msg.contains("empty map/object") && !msg.contains("Argument 2"), "{call}: {msg}");
    }
}

const WRITTEN_TYPE_PATTERNS_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
type Ints = Int32[]
val kind = (v: AnyVal): String =>
  match v
    is Int32[][] => "nested"
    is Int32[] => "ints"
    is String[] when v is String[] && true => "strings"
    is (Int32 | String)[] => "mixed"
    is { String: Int32 }[] => "maps"
    is { String: Int32[] } => "map of lists"
    else => "other"
val values: AnyVal[] = [[1, 2], [[1]], ["a"], [1, "a"], [{ "x": 1 }], { "a": [1] }, true]
print(toString([kind(values[0]), kind(values[1]), kind(values[2]), kind(values[3])]))
print(toString([kind(values[4]), kind(values[5]), kind(values[6])]))
val inner = (v: AnyVal): String =>
  match v
    is [Int32[], String] => "pair"
    is { "c": Int32[], "d": { String: Int32 } } => "record"
    else => "other"
val pair: AnyVal = [[1], "s"]
val record: AnyVal = { "c": [1], "d": { "x": 1 } }
print(toString([inner(pair), inner(record), inner(true)]))
val same = (v: AnyVal): Boolean => (v is Int32[]) == (v is Ints)
print(toString([same(values[0]), same(values[2]), values[0] is Int32[] || values[6] is { String: String }]))
val nextLine = (v: AnyVal): Int32[] =>
  val t = v is Ints
  return if t then [] else
    val u = v is Ints
    []
print(toString(nextLine(true)))
"#;

/// `is` takes `T[]` and `{ String: T }` written out, meaning what the named type means.
#[test]
fn test_is_takes_a_list_or_map_type_written_out() {
    assert_eq!(
        run_rc_strict(WRITTEN_TYPE_PATTERNS_SRC),
        [
            "[\"ints\", \"nested\", \"strings\", \"mixed\"]",
            "[\"maps\", \"map of lists\", \"other\"]",
            "[\"pair\", \"record\", \"other\"]",
            "[true, true, true]",
            "[]",
        ]
    );
}

/// The `match v is T` a message recommends compiles when pasted.
#[test]
fn test_recommended_is_forms_compile() {
    for ty in ["Int32[]", "(Int32 | Null)[]", "{ \"a\": Int32 }[]", "[Int32, String]", "(\"a\" | \"b\")[]"] {
        let failing = format!("val use = (x: {ty}) => x\nval v: AnyVal = \"s\"\nuse(v)\n");
        let stderr = run_expecting_fault(&failing);
        assert_advice_compiles(&stderr, "");
    }
    // The checker's own advice, for an `AnyVal` given where a list of records is wanted.
    let decls = "type P = { \"n\": Int32 }\n";
    let stderr = run_expect_err(&format!("{decls}val use = (x: P[]) => x\nval v: AnyVal = 1\nuse(v)\n"));
    assert_advice_compiles(&stderr, decls);
}

fn assert_advice_compiles(stderr: &str, decls: &str) {
    let advice = stderr.split('`').find(|part| part.starts_with("match v is "));
    let advice = advice.unwrap_or_else(|| panic!("no advice: {stderr}")).trim_end_matches(" => ...");
    // The advice is the head of a `match`; give it the arm the `...` of a message stands for.
    let (subject, test) = advice.split_once(" is ").unwrap_or_else(|| panic!("unexpected advice: {advice}"));
    let pasted = format!(
        "{decls}import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\nval f = (v: AnyVal): Boolean =>\n  {subject}\n    is {test} => true\n    else => false\nprint(toString(f(1)))\n"
    );
    assert_eq!(run(&pasted), ["false"], "`{advice}` does not compile");
}

#[test]
fn test_an_anyval_taken_as_a_literal_type_must_equal_a_literal() {
    let header = |ty: &str, value: &str| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ push }} from "std/array"
type R = {{ "a": {ty} }}
val give = (v: {ty}): {ty} => v
val back = (raw: AnyVal): {ty} => raw
val start: {ty} = {value}
"#
        )
    };
    let function = |name: &str, ty: &str, body: &str| format!("val {name} = (raw: AnyVal, s: {ty}): Null =>\n  {body}\n");
    let bodies = [
        "val n: TY = raw\n  print(n)",
        "var n = s\n  n = raw\n  print(n)",
        "val xs = [s]\n  xs[0] = raw\n  print(xs[0])",
        "val xs = [s]\n  xs.push(raw)\n  print(xs[1])",
        "val r: R = { \"a\": s }\n  r[\"a\"] = raw\n  print(r[\"a\"])",
        "val r: R = { \"a\": raw }\n  print(r[\"a\"])",
        "val m: { String: TY } = { \"k\": s }\n  m[\"k\"] = raw\n  print(m[\"k\"])",
        "val xs: (TY)[] = [s, raw]\n  print(xs[1])",
        "val t: [TY, Int32] = [raw, 1]\n  print(t[0])",
        "print(give(raw))",
        "print(back(raw))",
        "val n: TY = if true then raw else s\n  print(n)",
    ];
    let types = [
        (r#""on" | "off""#, r#""on""#, r#""off""#, r#""x""#, r#"got "x""#),
        (r#""on""#, r#""on""#, r#""on""#, r#""x""#, r#"got "x""#),
        ("0 | 1", "0", "1", "5", "got 5"),
        ("0 | 1", "0", "1", "1.0", "integer"),
        (r#""on" | Int32"#, r#""on""#, "7", r#""x""#, r#"got "x""#),
        (r#""on" | Null"#, r#""on""#, "null", r#""x""#, r#"got "x""#),
    ];
    for (ty, start, good, bad, message) in types {
        // Every accepted value in one program; each fault needs its own.
        let mut accepted = header(ty, start);
        for (i, body) in bodies.iter().enumerate() {
            let body = body.replace("TY", ty);
            accepted.push_str(&function(&format!("run{i}"), ty, &body));
            accepted.push_str(&format!("run{i}({good}, start)\n"));

            let faulting = format!("{}{}run({bad}, start)\n", header(ty, start), function("run", ty, &body));
            let err = run_expecting_fault(&faulting);
            assert!(err.contains("an AnyVal value used as"), "{ty}: {body}: {err}");
            if !err.contains(message) && message != "integer" {
                panic!("{ty}: {body}: {err}");
            }
        }
        assert_eq!(run(&accepted), vec![good.trim_matches('"'); bodies.len()], "{accepted}");
    }
}

#[test]
fn test_a_match_with_an_arm_for_each_literal_member_is_exhaustive() {
    let out = run(r#"
import { print } from "std/io"
type S = "on" | "off"
type M = "a" | "b" | Int32 | Null
type N = S | "c"
val pick = (s: S): Int32 => match s
  is "on" => 1
  is "off" => 2
val mixed = (m: M): Int32 => match m
  is "a" => 1
  is "b" => 2
  is Int32 => 3
  is Null => 4
val wide = (m: M): Int32 => match m
  is String => 1
  is Int32 => 2
  is Null => 3
val aliased = (n: N): Int32 => match n
  is S => 1
  is "c" => 2
val element = (xs: S[]): Int32 => match xs[0]
  is "on" => 1
  is "off" => 2
val single = (s: "on"): Int32 => match s
  is "on" => 1
val ints = (i: 0 | 1 | String): Int32 => match i
  is Int32 => 1
  is String => 2
val generic = <T>(v: T | "on"): Int32 => match v
  is "on" => 1
  is T => 2
print("${pick("on")} ${pick("off")} ${mixed("b")} ${mixed(7)} ${mixed(null)} ${wide("a")}")
print("${aliased("off")} ${aliased("c")} ${element(["off"])} ${single("on")} ${ints(1)} ${generic(5)}")
"#);
    assert_eq!(out, vec!["1 2 2 3 4 1", "1 2 2 1 1 2"]);
}

#[test]
fn test_a_match_missing_literal_members_names_only_those() {
    for (arms, missing) in [
        ("  is \"a\" => 1\n  is Int32 => 3", "\"b\""),
        ("  is \"a\" => 1\n  is \"b\" when true => 2\n  is Int32 => 3", "\"b\""),
        ("  is Int32 => 3", "\"a\" | \"b\""),
        ("  is \"a\" => 1\n  is \"b\" => 2", "Int32"),
    ] {
        let err = run_expect_err(&format!(
            "val f = (s: \"a\" | \"b\" | Int32): Int32 => match s\n{arms}\n"
        ));
        assert!(err.contains(&format!("not covered: {missing}. Add")), "{arms}: {err}");
    }
}

#[test]
fn test_a_literal_argument_fits_a_union_that_holds_its_literal() {
    let out = run(r#"
import { print } from "std/io"
type U = "on" | Int32
val f = (s: U): Null => print(s)
val opt = (s: "on" | Null = "on"): Null => print(s)
val num = (s: 5 | String): Null => print(s)
val neg = (s: -1 | String): Null => print(s)
val gen = <T>(x: T, s: U): Null => print(s)
val call = (h: (U) => Null): Null => h("on")
f("on")
"on".f()
val h = f
h("on")
call(s => print(s))
opt("on")
opt()
num(5)
neg(-1)
gen(1, "on")
val o = (s: String): Int32 => 1
val o = (s: "on" | Int32): Int32 => 2
print("${o("on")} ${o("x")} ${o(3)}")
"#);
    assert_eq!(out, vec!["on", "on", "on", "on", "on", "on", "5", "-1", "on", "1 1 2"]);
}

#[test]
fn test_a_literal_argument_outside_the_union_is_refused() {
    for (param, arg) in [("\"on\" | Int32", "\"x\""), ("5 | Null", "6"), ("\"on\" | Null", "true")] {
        let err = run_expect_err(&format!("val f = (s: {param}): Null => null\nf({arg})\n"));
        assert!(err.contains("Argument 1 has type"), "{param} {arg}: {err}");
    }
}

#[test]
fn test_a_literal_argument_finds_the_overload_that_holds_it() {
    let out = run(r#"
import { print } from "std/io"
val f = (s: "on" | "off"): String => "switch ${s}"
val f = (b: Boolean): String => "bool ${b}"
val bit = (s: 0 | 1 | -1): String => "bit ${s}"
val bit = (b: Boolean): String => "bool"
val mixed = (s: "on" | Int32, n: 5 | Null): String => "a ${n}"
val mixed = (b: Boolean, n: Int32): String => "b"
val narrow = (s: "on" | "off"): String => "both"
val narrow = (s: "on"): String => "one"
val text = (s: "on" | "off"): String => "literal"
val text = (s: String): String => "string"
val wide = (s: 0 | 1): String => "literal"
val wide = (s: Int64): String => "wide"
val cb = (s: "on" | Null, h: (Int32) => Int32): String => "a ${h(1)}"
val cb = (b: Boolean, h: (Int32) => Int32): String => "b"
val byte = (n: UInt8): String => "byte ${n}"
val byte = (b: Boolean): String => "b"
print("${byte(200)}")
print("${f("on")} ${"off".f()} ${f(true)} ${bit(1)} ${0.bit()} ${bit(-1)}")
print("${mixed("on", 5)} ${narrow("on")} ${narrow("off")} ${text("on")} ${wide(1)} ${cb("on", x => x + 1)}")
"#);
    assert_eq!(
        out,
        vec!["byte 200", "switch on switch off bool true bit 1 bit 0 bit -1", "a 5 one both string wide a 2"]
    );
}

#[test]
fn test_a_literal_argument_for_two_literal_overloads_is_ambiguous_or_refused() {
    let overloads = "val f = (s: \"on\" | \"off\"): Int32 => 1\nval f = (s: \"on\" | Int32): Int32 => 2\n";
    let err = run_expect_err(&format!("{overloads}f(\"on\")\n"));
    assert!(err.contains("ambiguous call"), "{err}");
    let err = run_expect_err(&format!("{overloads}f(\"x\")\n"));
    assert!(err.contains("no matching overload for `f(String)`"), "{err}");
}

#[test]
fn test_a_literal_argument_finds_an_imported_overload() {
    let proj = TempProject::new("literal_overload_import", &[(
        "lib.lin",
        "export val f = (s: \"on\" | \"off\"): String => \"switch ${s}\"\n\
         export val f = (b: Boolean): String => \"bool ${b}\"\n",
    )]);
    let out = run(&format!(
        "import {{ print }} from \"std/io\"\nimport {{ f }} from \"{}\"\nprint(\"${{f(\"on\")}} ${{\"off\".f()}} ${{f(false)}}\")\n",
        proj.path("lib")
    ));
    assert_eq!(out, vec!["switch on switch off bool false"]);
}

#[test]
fn test_arithmetic_on_a_parameter_a_use_types_is_checked_with_that_type() {
    for (source, expected) in [
        ("val f = (a, b) => a - b\nprint(\"${f(5, 3)}\")", "2"),
        ("val f = (a) => -a\nprint(\"${f(5)}\")", "-5"),
        ("val f = (a, b) => a & b\nprint(\"${f(5000000000, 3000000000)}\")", "570446336"),
        ("val f = (a) => a << 40\nprint(\"${f(5000000000)}\")", "5497558138880000000000"),
        ("val main = (): Null =>\n  val f = (a) => a - 1\n  print(\"${f(5)}\")\nmain()", "4"),
        ("val f = (a, b) => a - b\nval n: Int32 = f(5, 3)\nprint(\"${n}\")", "2"),
        ("val f = (b, e) => if e == 0 then 1 else b * f(b, e - 1)\nval n: Int32 = f(2, 5)\nprint(\"${n}\")", "32"),
    ] {
        let out = run(&format!("import {{ print }} from \"std/io\"\n{source}\n"));
        if !source.contains("<<") {
            assert_eq!(out, vec![expected], "{source}");
        }
    }
    let err = run_expect_err("import { print } from \"std/io\"\nval f = (a, b) => a + b\nprint(f(\"x\", \"y\"))\n");
    assert!(err.contains("String concatenation with + is not supported"), "{err}");
}

/// Each function is typed only once the one that calls it has its types, a pass each.
#[test]
fn test_a_chain_of_parameters_longer_than_the_passes_asks_for_an_annotation() {
    let chain = |links: usize| {
        let mut source = String::from("import { print } from \"std/io\"\nval f1 = (a) => a - 1\n");
        for i in 2..=links {
            source.push_str(&format!("val f{i} = (a) => f{}(a - 1)\n", i - 1));
        }
        source.push_str(&format!("val n: Int32 = f{links}(9)\nprint(\"${{n}}\")\n"));
        source
    };
    assert_eq!(run(&chain(2)), vec!["7"]);
    assert_eq!(run(&chain(6)), vec!["3"]);
    for links in [12, 20] {
        let err = run_expect_err(&chain(links));
        assert!(err.contains("cannot infer the type of parameter `a`") || err.contains("AnyVal"), "{err}");
    }
}

/// Bodies checked again with the types the uses gave are the bodies with those types written.
#[test]
fn test_parameters_typed_by_uses_compile_as_if_written() {
    let program = r#"import { print } from "std/io"
import { map } from "std/iter"
val early = () => diff(9, 4)
val diff = (a@I, b@I) => a - b
val k = 3
val scale = (x@I) => x * k
val dbl = (y@I) => y * 2
val twice = (v@I) => dbl(v) + dbl(v)
val adder = (m@I) => (x: Int32) => x + m
val sub = (a@I, b@I) => a - b
val fac = (n@I) => if n <= 1 then 1 else n * fac(n - 1)
val half = (f@F) => f / 2.0
val forced: Int32 = fac(5)
print("${early()} ${forced} ${scale(4)} ${twice(3)} ${adder(2)(3)}")
print("${[1, 2].map(sub)} ${[1, 2].map(dbl)} ${half(3.0)}")
"#;
    let compile = |name: &str, source: &str| {
        let proj = TempProject::new(name, &[("main.lin", source)]);
        let bin = proj.path("bin");
        // By a relative name: fault locations put the path into the IR.
        let built = lin_cmd()
            .env("LIN_EMIT_IR", "1")
            .current_dir(proj.path(""))
            .args(["build", "main.lin", "-o", &bin])
            .output()
            .unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        let out = String::from_utf8(Command::new(&bin).output().unwrap().stdout).unwrap();
        let ir = std::fs::read_to_string(format!("{bin}.ll")).unwrap();
        let code: Vec<String> = ir
            .lines()
            .filter(|l| !l.starts_with('!') && !l.starts_with("; ModuleID") && !l.starts_with("source_filename"))
            .filter(|l| !l.contains("llvm.dbg") && !l.contains("#dbg"))
            .map(|l| l.split("!dbg").next().unwrap().trim_end_matches([' ', ',']).to_string())
            .collect();
        (out, code)
    };
    let (out, code) = compile("params_inferred", &program.replace("@I", "").replace("@F", ""));
    let (written_out, written_code) =
        compile("params_written", &program.replace("@I", ": Int32").replace("@F", ": Float64"));
    assert_eq!(out, "5 120 12 12 5\n[1, 1] [2, 4] 1.5\n");
    assert_eq!(out, written_out);
    assert!(code == written_code, "the IR differs");
}

#[test]
fn test_passing_a_function_by_name_types_its_parameters() {
    let out = run(
        r#"import { print } from "std/io"
import { map } from "std/iter"
val outer = (xs: Int32[]): Int32[] =>
  val dbl = (y) => y * 2
  return xs.map(dbl)
val inc = (x) => x + 1
print("${outer([1, 2])} ${[1, 2].map(inc)} ${inc(4)}")
"#,
    );
    assert_eq!(out, vec!["[2, 4] [2, 3] 5"]);
    let err = run_expect_err(
        "import { print } from \"std/io\"\nimport { map } from \"std/iter\"\n\
         val show = (x) => \"${x}\"\nprint(\"${[1].map(show)}\")\nprint(show(\"a\"))\n",
    );
    assert!(err.contains("`x` has no annotation, so it took its type, Int32"), "{err}");
}

#[test]
fn test_a_function_of_too_many_parameters_names_the_arities_accepted() {
    let err = run_expect_err(
        "import { map } from \"std/iter\"\nval f = (a: Int32, b: Int32, c: Int32) => a\nval x = [1].map(f)\n",
    );
    assert!(err.contains("a function with 0 to 2 parameters but found 3"), "{err}");
    let err = run_expect_err(
        "val g = (h: (Int32) => Int32) => h(1)\nval g = (h: (Int32, Int32) => Int32, s: String) => h(1, 2)\n\
         val f = (a: Int32, b: Int32, c: Int32) => a\nval x = g(f)\n",
    );
    assert!(err.contains("argument 1 takes 3 parameters; every overload accepts at most 2"), "{err}");
}

#[test]
fn test_a_later_use_of_an_unannotated_parameter_must_agree_with_the_first() {
    for (body, uses) in [
        ("a", "print(\"${f(5)}\")\nprint(f(\"x\"))"),
        ("[a]", "print(\"${f(1.5)}\")\nprint(\"${f(true)}\")"),
        ("a[\"x\"]", "print(\"${f({ \"x\": 1 })}\")\nprint(\"${f([1])}\")"),
    ] {
        let err = run_expect_err(&format!("import {{ print }} from \"std/io\"\nval f = (a) => {body}\n{uses}\n"));
        assert!(err.contains("`a` has no annotation"), "{body}\n{err}");
    }
}

#[test]
fn test_an_unannotated_parameter_is_typed_by_a_use_or_stays_dynamic() {
    let proj = TempProject::new("unannotated_param_import", &[(
        "lib.lin",
        "export val same = (a) => a\nexport val join = (a, b) => \"${a}${b}\"\n",
    )]);
    let out = run(&format!(
        r#"import {{ print }} from "std/io"
import {{ map }} from "std/iter"
import {{ same, join }} from "{}"
val early = () => sub(5, 3)
val sub = (a, b) => a - b
val even = (n) => if n == 0 then true else odd(n - 1)
val odd = (n) => if n == 0 then false else even(n - 1)
val dec = (a) => a - 1
val keep = (a) => a
val any: AnyVal = "s"
print("${{early()}} ${{even(4)}}")
print("${{[1, 2].map(dec)}} ${{keep(any)}}")
print("${{same("x")}} ${{same(5)}} ${{join(1, "y")}}")
"#,
        proj.path("lib")
    ));
    assert_eq!(out, vec!["2 true", "[0, 1] s", "x 5 1y"]);
}

#[test]
fn test_the_uninferred_parameter_error_points_at_that_parameter() {
    let source = "import { print } from \"std/io\"\n\
                  val before = (a, b) => \"${a}${b}\"\n\
                  val l1 = (a) => a - 1\n\
                  val l2 = (a) => l1(a - 1)\n\
                  val l3 = (a) => l2(a - 1)\n\
                  val l4 = (a) => l3(a - 1)\n\
                  val l5 = (a) => l4(a - 1)\n\
                  val l6 = (a) => l5(a - 1)\n\
                  val l7 = (a) => l6(a - 1)\n\
                  val l8 = (a) => l7(a - 1)\n\
                  val l9 = (a) => l8(a - 1)\n\
                  val l10 = (a) => l9(a - 1)\n\
                  val l11 = (a) => l10(a - 1)\n\
                  val l12 = (a) => l11(a - 1)\n\
                  val n: Int32 = l12(99)\n\
                  print(before(\"x\", \"y\"))\n";
    for _ in 0..4 {
        let err = run_expect_err(source);
        assert!(err.contains(":7:11"), "{err}");
    }
}

#[test]
fn test_an_empty_array_does_not_type_an_unannotated_parameter() {
    for uses in ["show([])\nshow([1])", "show([1])\nshow([])"] {
        let out = run(&format!("import {{ print }} from \"std/io\"\nval show = (x) => print(\"${{x}}\")\n{uses}\n"));
        assert!(out.contains(&"[]".to_string()) && out.contains(&"[1]".to_string()), "{out:?}");
    }
    let out = run(
        "import { print } from \"std/io\"\nimport { for } from \"std/iter\"\n\
         val each = (xs) => xs.for(x => print(\"item ${x}\"))\neach([])\neach([\"a\"])\neach([])\n",
    );
    assert_eq!(out, vec!["item a"]);
}

#[test]
fn test_a_disagreeing_use_says_where_the_parameter_got_its_type() {
    let prelude = "import { print } from \"std/io\"\nimport { map } from \"std/iter\"\n";
    let err = run_expect_err(&format!("{prelude}val show = (x) => print(\"${{x}}\")\nshow(1)\nshow(2.5)\n"));
    for part in ["`x` has no annotation", "took its type, Int32, from its first use", "first used here", "<T>(x: T)", ":5:6"] {
        assert!(err.contains(part), "missing {part}\n{err}");
    }
    let err = run_expect_err(&format!("{prelude}val show = (x) => \"${{x}}\"\nshow(1)\nprint(\"${{[\"a\"].map(show)}}\")\n"));
    assert!(err.contains("`show`'s parameter `x` took the type Int32"), "{err}");
    let out = run(&format!(
        "{prelude}val show = <T>(x: T) => print(\"${{x}}\")\nval same = <T>(x: T) => x\nshow(1)\nshow(2.5)\nprint(same(\"s\"))\nprint(\"${{same(3)}}\")\n"
    ));
    assert_eq!(out, vec!["1", "2.5", "s", "3"]);
}

#[test]
fn test_coalescing_a_dynamic_parameter_is_allowed() {
    let out = run(
        r#"
import { print } from "std/io"
type P = { "n": Int32, "s": String | Null }
val name = (p) => p["s"] ?? "none"
val p1: P = { "n": 1, "s": null }
val p2: P = { "n": 2, "s": "two" }
val or = (x) => x ?? 0
print("${name(p1)} ${name(p2)}")
print("${or(null)} ${or(3)}")
"#,
    );
    assert_eq!(out, vec!["none two", "0 3"]);
}

/// A callback's `[k, v]` is a pair where the generic function it is fed to wants pairs (#1224).
#[test]
fn test_generic_pair_parameter_types_a_callback_result() {
    let output = run(r#"import { print } from "std/io"
import { map, filter, flatMap } from "std/iter"
import { fromEntries, keys } from "std/object"
type R = { "s": String, "n": Int32 }
val rs: R[] = [{ "s": "a", "n": 1 }, { "s": "b", "n": 2 }]

val two = (s: String): String => "${s}2"

val a = rs.map(x => [x["s"], x]).fromEntries()
print(a["b"])
val b = fromEntries(rs.map(x => [x["s"], x["n"]]))
print(b)
val c = rs.map(x => [x["s"], x["n"]]).filter(p => p[1] > 1).fromEntries()
print(c)
val d = rs.flatMap(x => [[x["s"], 1], [two(x["s"]), x["n"]]]).fromEntries()
print(d)
val e = rs.map(x =>
  val k = two(x["s"])
  if x["n"] > 1 then
    return [k, 0]
  return [k, x["n"]]
).fromEntries()
print(e)
val f = rs.map(x => if x["n"] > 1 then ["hi", x["n"]] else ["lo", x["n"]]).fromEntries()
print(f)
val g = rs.map((x, i) => [i, x["s"]]).fromEntries()
print(g)
val wrapped = <K, V>(p: { "pair": [K, V] }[]): [K, V][] => p.map(q => q["pair"])
print(wrapped(rs.map(x => { "pair": [x["s"], x["n"]] })))
val nest = <K, V>(p: [K, V[]][]): Int32 => 1
print(nest(rs.map(x => [x["s"], [x["n"]]])))
val pairs = <K, V>(p: [K, V][]): [K, V][] => p
print(pairs(pairs(pairs(rs.map(x => [x["s"], x["n"]])))))
"#);
    assert_eq!(
        output,
        [
            r#"{"s": "b", "n": 2}"#,
            r#"{"a": 1, "b": 2}"#,
            r#"{"b": 2}"#,
            r#"{"a": 1, "a2": 1, "b": 1, "b2": 2}"#,
            r#"{"a2": 1, "b2": 0}"#,
            r#"{"lo": 1, "hi": 2}"#,
            r#"{"0": "a", "1": "b"}"#,
            r#"[["a", 1], ["b", 2]]"#,
            "1",
            r#"[["a", 1], ["b", 2]]"#,
        ]
    );
}

/// The hint is found once per call, so nesting does not double the checking at every level.
#[test]
fn test_generic_pair_parameters_nested_thirty_deep() {
    let (ok, errors) = check_source(r#"import { print } from "std/io"
import { map } from "std/iter"
import { fromEntries, keys } from "std/object"
val xs = ["a", "b"]
val pairs = <K, V>(p: [K, V][]): [K, V][] => p
val take = <K, V>(p: [K, V][]): Int32 => 1
print(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(xs.map(x => [x, 1]))))))))))))))))))))))))))))))).fromEntries())
print(take(xs.map(x29 => [x29, take(xs.map(x28 => [x28, take(xs.map(x27 => [x27, take(xs.map(x26 => [x26, take(xs.map(x25 => [x25, take(xs.map(x24 => [x24, take(xs.map(x23 => [x23, take(xs.map(x22 => [x22, take(xs.map(x21 => [x21, take(xs.map(x20 => [x20, take(xs.map(x19 => [x19, take(xs.map(x18 => [x18, take(xs.map(x17 => [x17, take(xs.map(x16 => [x16, take(xs.map(x15 => [x15, take(xs.map(x14 => [x14, take(xs.map(x13 => [x13, take(xs.map(x12 => [x12, take(xs.map(x11 => [x11, take(xs.map(x10 => [x10, take(xs.map(x9 => [x9, take(xs.map(x8 => [x8, take(xs.map(x7 => [x7, take(xs.map(x6 => [x6, take(xs.map(x5 => [x5, take(xs.map(x4 => [x4, take(xs.map(x3 => [x3, take(xs.map(x2 => [x2, take(xs.map(x1 => [x1, take(xs.map(x0 => [x0, 1]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))]))])))
print(xs.map(x29 => [x29, xs.map(x28 => [x28, xs.map(x27 => [x27, xs.map(x26 => [x26, xs.map(x25 => [x25, xs.map(x24 => [x24, xs.map(x23 => [x23, xs.map(x22 => [x22, xs.map(x21 => [x21, xs.map(x20 => [x20, xs.map(x19 => [x19, xs.map(x18 => [x18, xs.map(x17 => [x17, xs.map(x16 => [x16, xs.map(x15 => [x15, xs.map(x14 => [x14, xs.map(x13 => [x13, xs.map(x12 => [x12, xs.map(x11 => [x11, xs.map(x10 => [x10, xs.map(x9 => [x9, xs.map(x8 => [x8, xs.map(x7 => [x7, xs.map(x6 => [x6, xs.map(x5 => [x5, xs.map(x4 => [x4, xs.map(x3 => [x3, xs.map(x2 => [x2, xs.map(x1 => [x1, xs.map(x0 => [x0, 1]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys()]).fromEntries().keys())
"#);
    assert!(ok, "{errors}");
}

/// A list that cannot be a pair is still reported as one.
#[test]
fn test_generic_pair_parameter_rejects_a_longer_list() {
    let (ok, errors) = check_source(r#"import { print } from "std/io"
import { map } from "std/iter"
import { fromEntries, keys } from "std/object"
val xs = ["a", "b"]
val pairs = <K, V>(p: [K, V][]): [K, V][] => p
val take = <K, V>(p: [K, V][]): Int32 => 1
print(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(pairs(xs.map(x => [x, 1, 2]))))))))))))))))))))))))))))))))
"#);
    assert!(!ok && errors.contains("expected [K, V][]"), "{errors}");
}

/// A written callback, an `if` and a `match` are given the same hint as a call argument.
#[test]
fn test_generic_pair_parameter_types_callbacks_and_branches() {
    let output = run(r#"import { print } from "std/io"
import { map } from "std/iter"
import { length } from "std/array"
import { fromEntries } from "std/object"
type R = { "s": String, "n": Int32 }
val rs: R[] = [{ "s": "a", "n": 1 }, { "s": "b", "n": 2 }]
val take = <K, V>(p: [K, V][]): Int32 => 1
val ap = <A, B>(x: A, f: (A) => [A, B]): B => f(x)[1]
print(ap(2, x => [x, "r${x}"]))
print(ap(2, x => [x, x > 1]))
val flag = rs.length() > 0
print(take(if flag then rs.map(x => [x["s"], x]) else []))
val a = (if flag then rs.map(x => [x["s"], x["n"]]) else rs.map(x => ["z", x["n"]])).fromEntries()
print(a)
val b = fromEntries(match rs.length()
  is 0 => []
  else => rs.map(x => [x["s"], x["n"]])
)
print(b)
"#);
    assert_eq!(output, ["r2", "true", "1", r#"{"a": 1, "b": 2}"#, r#"{"a": 1, "b": 2}"#]);
}

#[test]
fn test_generic_pair_callbacks_and_branches_nested_thirty_deep() {
    let (ok, errors) = check_source(r#"import { print } from "std/io"
import { map } from "std/iter"
import { length } from "std/array"
import { fromEntries } from "std/object"
type R = { "s": String, "n": Int32 }
val rs: R[] = [{ "s": "a", "n": 1 }, { "s": "b", "n": 2 }]
val take = <K, V>(p: [K, V][]): Int32 => 1
val ap = <A, B>(x: A, f: (A) => [A, B]): B => f(x)[1]
print(ap(1, x29 => [x29, ap(1, x28 => [x28, ap(1, x27 => [x27, ap(1, x26 => [x26, ap(1, x25 => [x25, ap(1, x24 => [x24, ap(1, x23 => [x23, ap(1, x22 => [x22, ap(1, x21 => [x21, ap(1, x20 => [x20, ap(1, x19 => [x19, ap(1, x18 => [x18, ap(1, x17 => [x17, ap(1, x16 => [x16, ap(1, x15 => [x15, ap(1, x14 => [x14, ap(1, x13 => [x13, ap(1, x12 => [x12, ap(1, x11 => [x11, ap(1, x10 => [x10, ap(1, x9 => [x9, ap(1, x8 => [x8, ap(1, x7 => [x7, ap(1, x6 => [x6, ap(1, x5 => [x5, ap(1, x4 => [x4, ap(1, x3 => [x3, ap(1, x2 => [x2, ap(1, x1 => [x1, ap(1, x0 => [x0, 2])])])])])])])])])])])])])])])])])])])])])])])])])])])])])]))
print(take(if true then rs.map(x29 => [x29, take(if true then rs.map(x28 => [x28, take(if true then rs.map(x27 => [x27, take(if true then rs.map(x26 => [x26, take(if true then rs.map(x25 => [x25, take(if true then rs.map(x24 => [x24, take(if true then rs.map(x23 => [x23, take(if true then rs.map(x22 => [x22, take(if true then rs.map(x21 => [x21, take(if true then rs.map(x20 => [x20, take(if true then rs.map(x19 => [x19, take(if true then rs.map(x18 => [x18, take(if true then rs.map(x17 => [x17, take(if true then rs.map(x16 => [x16, take(if true then rs.map(x15 => [x15, take(if true then rs.map(x14 => [x14, take(if true then rs.map(x13 => [x13, take(if true then rs.map(x12 => [x12, take(if true then rs.map(x11 => [x11, take(if true then rs.map(x10 => [x10, take(if true then rs.map(x9 => [x9, take(if true then rs.map(x8 => [x8, take(if true then rs.map(x7 => [x7, take(if true then rs.map(x6 => [x6, take(if true then rs.map(x5 => [x5, take(if true then rs.map(x4 => [x4, take(if true then rs.map(x3 => [x3, take(if true then rs.map(x2 => [x2, take(if true then rs.map(x1 => [x1, take(if true then rs.map(x0 => [x0, 2]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else [])]) else []))
"#);
    assert!(ok, "{errors}");
}

/// A `val` keeps its list type, and the error says what to declare it as.
#[test]
fn test_list_val_given_as_pairs_says_what_to_declare() {
    let (ok, errors) = check_source(r#"import { print } from "std/io"
import { map } from "std/iter"
import { length } from "std/array"
import { fromEntries } from "std/object"
type R = { "s": String, "n": Int32 }
val rs: R[] = [{ "s": "a", "n": 1 }, { "s": "b", "n": 2 }]
val take = <K, V>(p: [K, V][]): Int32 => 1
val ap = <A, B>(x: A, f: (A) => [A, B]): B => f(x)[1]
val ps = rs.map(x => [x["s"], x])
print(ps.fromEntries())
"#);
    assert!(!ok && errors.contains("write `val ps: [String, R][] = ...`"), "{errors}");
}

/// A lambda applied where it is written is typed by its arguments, so arithmetic in it is checked.
#[test]
fn test_an_applied_lambda_types_its_parameters_for_arithmetic() {
    let out = run("import { print } from \"std/io\"\nprint(\"${((a, b) => a - b)(5, 3)}\")\n");
    assert_eq!(out, vec!["2"]);
}

/// `count` record types, each naming the next two, with a value of the first.
fn types_naming_the_next_two(count: usize) -> String {
    let mut source = String::from("import { print } from \"std/io\"\n");
    for i in 0..count {
        source += &format!(
            "type T{i} = {{ \"v\": Int32, \"a\": T{} | Null, \"b\": T{}[] }}\n",
            (i + 1) % count,
            (i + 2) % count
        );
    }
    source + "val x: T0 = { \"v\": 7, \"a\": null, \"b\": [] }\nprint(\"${x[\"v\"]}\")\n"
}

/// #1252: types that unfold past the size limit are refused; ones below it work.
#[test]
fn test_mutually_recursive_types_past_the_size_limit_are_an_error() {
    assert_eq!(run(&types_naming_the_next_two(6)), vec!["7"]);
    let (ok, errors) = check_source(&types_naming_the_next_two(10));
    assert!(!ok && errors.contains("this type is too large to check"), "{errors}");
    assert_eq!(errors.matches("Error:").count(), 1, "{errors}");
    assert!(errors.contains("make fewer of these types name each other"), "{errors}");
}

/// Each source fails to check, saying `hint`.
fn assert_hinted(cases: &[(&str, &str)]) {
    for (source, hint) in cases {
        let (ok, errors) = check_source(source);
        assert!(!ok && errors.contains(hint), "{source}\nwanted: {hint}\n{errors}");
    }
}

/// Each source fails to check, without `hint` anywhere.
fn assert_not_hinted(sources: &[&str], hint: &str) {
    for source in sources {
        let (ok, errors) = check_source(source);
        assert!(!ok && !errors.contains(hint), "{source}\nunwanted: {hint}\n{errors}");
    }
}

#[test]
fn test_hint_an_undefined_name_the_stdlib_exports() {
    assert_hinted(&[
        ("val x = print(1)\n", "`print` is exported by std/io: add `import { print } from \"std/io\"`"),
        ("val xs = [1].map(x => x)\n", "`map` is exported by std/iter: add `import { map } from \"std/iter\"`"),
        ("val f = map\n", "`map` is exported by std/iter"),
        ("val n = [1].length()\n", "`length` is exported by std/array"),
        (
            "import { push } from \"std/array\"\nvar xs = [1]\nval n = xs.length()\n",
            "add `length` to the import from \"std/array\"",
        ),
    ]);
}

#[test]
fn test_no_import_hint_where_an_import_would_not_help() {
    assert_not_hinted(
        &["val x = nonesuch(1)\n", "val v: String = toUpper([1])\n"],
        "exported by",
    );
    // Of two modules with the name, the one whose function takes the argument.
    assert_hinted(&[
        ("val v: Boolean = contains([1], 1)\n", "`contains` is exported by std/array"),
        ("val v: Boolean = contains(\"ab\", \"a\")\n", "`contains` is exported by std/string"),
    ]);
    // A close slip for a name in scope comes before any import.
    assert_hinted(&[("val prnt = 1\nval x = prin\n", "did you mean 'prnt'?")]);
}

#[test]
fn test_hint_an_assignment_where_a_condition_is_expected() {
    assert_hinted(&[
        ("val x = 1\nval y = if x = 1 then 2 else 3\n", "use `==` to compare"),
        ("var x = 1\nval y = if x = 1 then 2 else 3\n", "use `==` to compare"),
        ("val x = 1\nif x = 1 then 2\n", "use `==` to compare"),
    ]);
    assert_not_hinted(
        &["val x = 1\nx = 2\n", "val x = 1\nval y = if x then 2 else 3\n"],
        "use `==`",
    );
}

#[test]
fn test_hint_a_type_name_from_another_language_or_misspelt() {
    assert_hinted(&[
        ("val x: string = \"a\"\n", "did you mean 'String'?"),
        ("val x: str = \"a\"\n", "did you mean 'String'?"),
        ("val x: int = 1\n", "did you mean 'Int32'?"),
        ("val x: number = 1\n", "use 'Int32' or 'Float64'"),
        ("val x: double = 1.0\n", "did you mean 'Float64'?"),
        ("val x: bool = true\n", "did you mean 'Boolean'?"),
        ("val x: any = 1\n", "did you mean 'AnyVal'?"),
        ("type Person = { \"a\": Int32 }\nval x: Persn = { \"a\": 1 }\n", "did you mean 'Person'?"),
        ("type Person = { \"a\": Int32 }\nval x: person = { \"a\": 1 }\n", "did you mean 'Person'?"),
    ]);
    assert_not_hinted(&["val x: Widget = 1\n", "val x: UInt = 1\n", "val x: Int = Tree\nval y: Qq = 1\n"], "use '");
    assert_not_hinted(&["val x: Widget = 1\n", "val x: UInt = 1\n", "val x: Int33 = 1\n"], "did you mean");
}

#[test]
fn test_hint_a_field_read_with_a_dot() {
    assert_hinted(&[
        ("val p = { \"name\": \"a\" }\nval n = p.name\n", "fields are read with p[\"name\"]"),
        (
            "type A = { \"n\": Int32 }\ntype B = { \"n\": String }\nval f = (v: A | B) => v.n\n",
            "fields are read with v[\"n\"]",
        ),
    ]);
    assert_not_hinted(
        &[
            "val p = { \"name\": \"a\" }\nval n = p.nope\n",
            "val p = { \"name\": \"a\" }\nval n = p.name()\n",
            "val f = (v: { \"n\": Int32 } | Int32) => v.n\n",
        ],
        "fields are read with",
    );
}

#[test]
fn test_hint_how_to_handle_a_null() {
    assert_hinted(&[
        ("val f = (s: String | Null): String => s\n", "check it with `!= null` first, or give a default with `?? \"\"`"),
        ("val f = (s: Int32 | Null) =>\n  val n: Int32 = s\n  return n\n", "give a default with `?? 0`"),
        ("type P = { \"a\": Int32 }\nval f = (p: P | Null): P => p\n", "check it with `!= null` first"),
        ("val f = (n: Int32 | Null) => n + 1\n", "the left operand can be `Null`"),
    ]);
    assert_not_hinted(
        &[
            "type P = { \"a\": Int32 }\nval f = (p: P | Null): P => p\n",
            "val f = (s: String | Int32 | Null): String => s\n",
        ],
        "give a default with",
    );
    assert_not_hinted(&["val f = (s: String | Int32 | Null): String => s\n"], "!= null");
}

#[test]
fn test_hint_arguments_in_the_wrong_order() {
    assert_hinted(&[
        (
            "val greet = (name: String, times: Int32) => name\nval g = greet(3, \"b\")\n",
            "the arguments look swapped: `greet` takes `name` as argument 1 and `times` as argument 2",
        ),
        (
            "import { map } from \"std/iter\"\nval f = (xs: Int32[]) => map((x: Int32) => x, xs)\n",
            "the arguments look swapped: `map` takes `arr` as argument 1 and `f` as argument 2",
        ),
        (
            "val greet = (times: Int32, name: String) => name\nval g = \"b\".greet(3)\n",
            "the arguments look swapped",
        ),
    ]);
    // The list, iterator or stream that `map` takes is named in words.
    assert_hinted(&[(
        "import { map } from \"std/iter\"\nval f = map(1, 2)\n",
        "expected a list, iterator or stream",
    )]);
}

#[test]
fn test_no_swap_hint_unless_one_swap_type_checks() {
    assert_not_hinted(
        &[
            "val add = (a: Int32, b: String) => a\nval f = add(true, \"x\")\n",
            // Either of the first two arguments could be the one moved.
            "val f = (a: Int32, b: String, c: String) => a\nval g = f(\"x\", 1, true)\n",
            "val f = (a: String, b: Int32, c: Int32) => b\nval g = f(1, \"x\", \"y\")\n",
        ],
        "swap",
    );
}

#[test]
fn test_hint_a_misspelt_field_in_a_literal() {
    assert_hinted(&[(
        "type P = { \"name\": String }\nval p: P = { \"nmae\": \"a\" }\n",
        "unknown field `nmae`, did you mean `name`?",
    )]);
    assert_not_hinted(
        &[
            "type P = { \"name\": String }\nval p: P = { \"date\": \"a\" }\n",
            "type P = { \"name\": String }\nval p: P = { \"nmae\": 1 }\n",
            "type P = { \"name\": String }\nval p: P = {}\n",
        ],
        "unknown field",
    );
}

#[test]
fn test_hint_which_operand_can_be_a_string() {
    assert_hinted(&[
        (
            "val xs = [1, \"two\", 3]\nval t = xs[0] + xs[2]\n",
            "each operand can be a `String`: the elements of `xs` are `Int32 | String`",
        ),
        ("val f = (a: Int32 | String) => a + 1\n", "the left operand can be a `String`"),
        ("val f = (a: Boolean | String) => 1 + a\n", "the right operand can be a `String`"),
    ]);
    assert_not_hinted(&["val f = (a: Int32 | Boolean) => a + 1\n", "val x = 1 + true\n"], "can be a");
    assert_not_hinted(&["val f = (a: Int32 | String) => a * 2\n"], "can be a `String`");
}

/// Indexing, destructuring and spreading a `T` are dynamic (spec §5.6): a type argument with no
/// static form of the read used to end in an internal compiler error or a crash.
#[test]
fn test_reading_a_generic_value_that_has_no_such_read() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val key = <T>(x: T): String => toString(x["a"])
val fields = <T>(x: T): String =>
  val { a, ...rest } = x
  return "${toString(a)} ${toString(rest)}"
val element = <T>(x: T): String => toString(x[0])
val nested = <T>(x: T): String => toString(x[0][0])
val spread = <T>(x: T): String => toString({ ...x, "z": 1 })
val captured = <T>(x: T): String =>
  val read = () => x["a"]
  return toString(read())
val tested = <T>(x: T): String => if x is Int32[] then toString(x[0]) else "other"
val outer = <W>(w: W): String => key(w)
val m: { String: Int32 } = { "a": 2 }
val u: Int32 | { "a": Int32 } = 7
print("${key(5)} ${key(1.5)} ${key(true)} ${key(null)} ${key(u)} ${outer(5)} ${captured(5)}")
print("${key({ "a": 1 })} ${key(m)} ${outer({ "a": 3 })} ${captured({ "a": 4 })}")
print(fields(5))
print(fields({ "a": 1, "b": 2 }))
print("${element(m)} ${element([8])} ${nested([1, 2])} ${nested([[9]])}")
print("${spread([1, 2])} ${spread([{ "a": 1 }])} ${spread({ "a": 1 })}")
print("${tested(m)} ${tested([6])}")
"#);
    assert_eq!(
        out,
        vec![
            "null null null null null null null",
            "1 2 3 4",
            "null {}",
            "1 {\"b\": 2}",
            "null 8 null 9",
            "{\"z\": 1} {\"z\": 1} {\"a\": 1, \"z\": 1}",
            "other 6",
        ]
    );
}

/// The same for a type argument fixed in an importing module, and for the function passed by name.
#[test]
fn test_reading_an_imported_generic_value_that_has_no_such_read() {
    let dir = scratch("generic_dynamic_import");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("lib.lin"), "import { toString } from \"std/string\"\nexport val key = <T>(x: T): String => toString(x[\"a\"])\n").unwrap();
    fs::write(
        dir.join("main.lin"),
        "import { print } from \"std/io\"\nimport { map } from \"std/iter\"\nimport { key } from \"./lib\"\nprint(key(5))\nprint([1, 2].map(key)[1])\n",
    )
    .unwrap();
    let out = lin_cmd().args(["build", "main.lin", "-o", "bin"]).current_dir(&dir).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = Command::new(dir.join("bin")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "null\nnull\n");
    let _ = fs::remove_dir_all(&dir);
}

const NOISY: &str = r#"import { print } from "std/io"
val noisy = <T>(x: T, label: String): T =>
  print("called ${label}")
  return x
"#;

#[test]
fn test_an_impossible_type_test_in_an_if_still_evaluates_its_operand() {
    let out = run(&format!(
        r#"{NOISY}val kindOf = <T>(x: T): String =>
  if noisy(x, "string") is String then
    return "string"
  if noisy(x, "object") is {{ "a": Int32 }} then
    return "object"
  return "other"
print(kindOf(1))
"#
    ));
    assert_eq!(out, ["called string", "called object", "other"]);
}

#[test]
fn test_an_impossible_type_test_left_of_and_still_evaluates_its_operand() {
    let out = run(&format!(
        r#"{NOISY}val both = <T>(x: T): Boolean => noisy(x, "left") is String && noisy(x, "right") is String
val after = <T>(x: T): String =>
  if noisy(x, "first") is Int32 && noisy(x, "second") is String then
    return "yes"
  return "no"
print(both(1))
print(after(2))
"#
    ));
    assert_eq!(out, ["called left", "false", "called first", "called second", "no"]);
}

#[test]
fn test_an_impossible_type_test_bound_to_a_val_still_evaluates_its_operand() {
    let out = run(&format!(
        r#"{NOISY}val asValue = <T>(x: T): Boolean =>
  val t = noisy(x, "value") is Boolean
  return !t
print(asValue(1))
"#
    ));
    assert_eq!(out, ["called value", "true"]);
}

/// A write into a `T` is checked against what `T` was instantiated with, and reaches the value
/// where that is a union.
#[test]
fn test_a_write_into_a_generic_value_is_checked_like_one_into_an_anyval() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type R = { "a": Int32 }
val first = <T>(x: T): Null =>
  var y = x
  y[0] = 2
  return null
val field = <T>(x: T): Null =>
  var y = x
  y["a"] = 2
  return null
val ints: Int32[] = [1]
first(ints)
val wide: Int64[] = [1]
first(wide)
val opt: R | Null = { "a": 4 }
field(opt)
val list: Int32[] | Null = [7]
first(list)
print("${toString(ints)} ${toString(wide)} ${toString(opt)} ${toString(list)}")
"#);
    assert_eq!(out, ["[2] [2] {\"a\": 2} [2]"]);
}

#[test]
fn test_a_wrong_typed_write_into_a_generic_value_faults() {
    for (value, write) in [
        ("val v: String[] = [\"a\"]", "y[0] = 2"),
        ("val v: { \"a\": String } = { \"a\": \"s\" }", "y[\"a\"] = 2"),
        ("val v: { String: String } = { \"z\": \"v\" }", "y[\"a\"] = 2"),
    ] {
        let stderr = run_expect_err(&format!(
            "val poke = <T>(x: T): Null =>\n  var y = x\n  {write}\n  return null\n{value}\npoke(v)\n"
        ));
        assert!(stderr.contains("Runtime error"), "{write}: {stderr}");
    }
}

#[test]
fn test_a_write_into_a_generic_tagged_union_reaches_the_value() {
    let prelude = r#"import { print } from "std/io"
import { toString } from "std/string"
type A = { "t": "a", "n": Int32 }
type B = { "t": "b", "n": Int32 }
type S = A | B
type H = { "f": S }
"#;
    let out = run(&format!(
        r#"{prelude}val set = <T>(x: T): Null =>
  var y = x
  y["n"] = 5
  return null
val nested = <T>(x: T): Null =>
  var y = x
  y["f"]["n"] = 6
  return null
val s: S = {{ "t": "a", "n": 1 }}
set(s)
val opt: S | Null = {{ "t": "b", "n": 2 }}
set(opt)
val h: H = {{ "f": {{ "t": "a", "n": 3 }} }}
nested(h)
print("${{toString(s)}} ${{toString(opt)}} ${{toString(h)}}")
"#
    ));
    assert_eq!(out, ["{\"t\": \"a\", \"n\": 5} {\"t\": \"b\", \"n\": 5} {\"f\": {\"t\": \"a\", \"n\": 6}}"]);
    for (value, write) in [
        ("val v: S = { \"t\": \"a\", \"n\": 1 }", "y[\"n\"] = \"x\""),
        ("val v: S | Null = { \"t\": \"a\", \"n\": 1 }", "y[\"n\"] = \"x\""),
        ("val v: H = { \"f\": { \"t\": \"a\", \"n\": 1 } }", "y[\"f\"][\"n\"] = \"x\""),
    ] {
        let stderr = run_expect_err(&format!(
            "{prelude}val poke = <T>(x: T): Null =>\n  var y = x\n  {write}\n  return null\n{value}\npoke(v)\n"
        ));
        assert!(stderr.contains("Runtime error"), "{value}: {stderr}");
    }
}

#[test]
fn test_a_sum_field_takes_a_value_of_its_sum_written_dynamically() {
    let prelude = r#"import { print } from "std/io"
import { toString } from "std/string"
type A = { "k": "a", "n": Int32 }
type B = { "k": "b", "s": String }
type C = { "k": "c", "n": Int32 }
type S = A | B
type Wider = B | C
type R = { "f": S }
"#;
    let out = run(&format!(
        r#"{prelude}val put = <T>(x: T): Null =>
  var y = x
  y["f"] = {{ "k": "b", "s": "lit" }}
  return null
val viaAny = (x: AnyVal, v: AnyVal): Null =>
  x["f"] = v
  return null
val byKey = (x: AnyVal, k: String, v: S): Null =>
  x[k] = v
  return null
val r: R = {{ "f": {{ "k": "a", "n": 1 }} }}
put(r)
print(toString(r))
viaAny(r, {{ "k": "a", "n": 2 }})
print(toString(r))
val s: S = {{ "k": "b", "s": "node" }}
viaAny(r, s)
print(toString(r))
val t: S = {{ "k": "a", "n": 3 }}
byKey(r, "f", t)
print(toString(r))
val w: Wider = {{ "k": "b", "s": "wider" }}
viaAny(r, w)
print(toString(r))
"#
    ));
    assert_eq!(
        out,
        [
            "{\"f\": {\"k\": \"b\", \"s\": \"lit\"}}",
            "{\"f\": {\"k\": \"a\", \"n\": 2}}",
            "{\"f\": {\"k\": \"b\", \"s\": \"node\"}}",
            "{\"f\": {\"k\": \"a\", \"n\": 3}}",
            "{\"f\": {\"k\": \"b\", \"s\": \"wider\"}}",
        ]
    );
    for value in ["null", "1", "{ \"k\": \"c\", \"n\": 1 }", "{ \"k\": \"a\", \"n\": \"x\" }"] {
        let stderr = run_expect_err(&format!(
            "{prelude}val viaAny = (x: AnyVal, v: AnyVal): Null =>\n  x[\"f\"] = v\n  return null\nval r: R = {{ \"f\": {{ \"k\": \"a\", \"n\": 1 }} }}\nviaAny(r, {value})\nprint(toString(r))\n"
        ));
        assert!(stderr.contains("Runtime error") || stderr.contains("Type error"), "{value}: {stderr}");
    }
}

#[test]
fn test_a_typed_sum_written_into_a_dynamic_container_is_boxed() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type A = { "k": "a", "n": Int32 }
type B = { "k": "b", "s": String }
type S = A | B
type R = { "l": S[], "n": S[][], "m": { String: S }, "t": [S, Int32] }
val viaAny = (x: AnyVal, w: S): Null =>
  x["l"][0] = w
  x["n"][0][0] = w
  x["m"]["x"] = w
  x["t"][0] = w
  return null
val viaT = <T>(x: T, w: S | Null): Null =>
  var y = x
  y["l"][0] = w
  y["n"][0][0] = w
  y["m"]["x"] = w
  y["t"][0] = w
  return null
val mk = (): R => { "l": [{ "k": "a", "n": 1 }], "n": [[{ "k": "a", "n": 2 }]], "m": { "x": { "k": "a", "n": 3 } }, "t": [{ "k": "a", "n": 4 }, 5] }
val w: S = { "k": "b", "s": "w" }
val a = mk()
viaAny(a, w)
print(toString(a))
val b = mk()
viaT(b, w)
print(toString(b))
"#);
    let written = "{\"l\": [{\"k\": \"b\", \"s\": \"w\"}], \"n\": [[{\"k\": \"b\", \"s\": \"w\"}]], \"m\": {\"x\": {\"k\": \"b\", \"s\": \"w\"}}, \"t\": [{\"k\": \"b\", \"s\": \"w\"}, 5]}";
    assert_eq!(out, [written, written]);
}

/// An `AnyVal` cannot hold a function, so calling one is an error however it is reached.
#[test]
fn test_calling_an_anyval_is_an_error() {
    for source in [
        "val f = (x: AnyVal) => x(1)\n",
        "val f = (x: AnyVal) => x()\n",
        "val f = (x: AnyVal) => x(1,)\n",
        "val f = (x: AnyVal) => x[\"f\"](1)\n",
        "val f = (xs: AnyVal[]) => xs[0](1)\n",
        "val f = (r: { \"f\": AnyVal }) => r[\"f\"](1)\n",
        "val f = (n: Int32, g: AnyVal) => n.g(1)\n",
        "val g: AnyVal = 1\nval x = g(1)\n",
        "val f = (x: AnyVal | Null) => x(1)\n",
        "val f = (m: { String: AnyVal }) => m[\"f\"](1)\n",
    ] {
        let (ok, errors) = check_source(source);
        assert!(!ok, "{source}");
        assert!(
            errors.contains("Cannot call non-function type AnyVal") && errors.contains("an `AnyVal` cannot hold a function"),
            "{source}\n{errors}"
        );
    }
}

/// A function read from a `T` is still called; anything else read from one is a run-time fault.
#[test]
fn test_calling_a_value_read_from_a_generic() {
    let program = |argument: &str| {
        format!(
            "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\nval call = <T>(x: T) => x[\"f\"](1)\nval bound = <T>(x: T) =>\n  val g = x[\"f\"]\n  return g(2)\nprint(toString(call({argument})))\nprint(toString(bound({argument})))\n"
        )
    };
    assert_eq!(run(&program("{ \"f\": (n: Int32) => n + 1 }")), vec!["2", "3"]);
    for argument in ["5", "{ \"g\": 1 }", "{ \"f\": 7 }", "{ \"f\": \"s\" }"] {
        let stderr = run_expect_err(&program(argument));
        assert!(stderr.contains("used as Function"), "{argument}: {stderr}");
    }
}

/// An object rest and a partial application that hold functions are typed as holding them, so they
/// can still be called now that an `AnyVal` cannot be.
#[test]
fn test_functions_left_in_an_object_rest_or_a_partial_application_are_still_callable() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type R = { "a": Int32, "f": (Int32) => Int32 }
val inc = (n: Int32): Int32 => n + 1
val byVal = (r: R): Int32 =>
  val { a, ...rest } = r
  return rest["f"](a)
val byParam = ({ a, ...rest }: R): Int32 => rest["f"](a)
val byMatch = (r: R): Int32 =>
  match r
    is { a, ...rest } => rest["f"](a)
    else => 0
val byMap = (m: { String: (Int32) => Int32 }): Int32 =>
  val { a, ...rest } = m
  val g = rest["b"]
  return if g != null then g(1) else 0
print(toString(byVal({ "a": 1, "f": inc })))
print(toString(byParam({ "a": 2, "f": inc })))
print(toString(byMatch({ "a": 3, "f": inc })))
print(toString(byMap({ "a": inc, "b": inc })))
val g = (a: AnyVal, b: AnyVal): AnyVal => "${toString(a)} ${toString(b)}"
val p = g(1,)
print(toString(p(2)))
val f: Function = g
val q = f(3,)
print(toString(q(4)))
val three = (a: AnyVal, b: AnyVal, c: AnyVal): AnyVal => c
val r = three(1,)
val s = r(2,)
print(toString(s(3)))
"#);
    assert_eq!(out, ["2", "3", "4", "2", "1 2", "3 4", "3"]);
}

/// Only an `AnyVal` that was declared as one is refused: what a generic function reads from its `T`
/// is inferred as one and may be a function.
#[test]
fn test_a_function_read_through_a_generic_function_is_callable_by_the_caller() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
val inc = (n: Int32) => n + 1
val pick = <T>(o: T) => o["f"]
val g = pick({ "f": () => 3 })
print(g())
print(pick({ "f": () => 4 })())
val first = <T>(xs: T) => xs[0]
print(first([inc])(1))
val key = <T>(m: T) => m["a"]
val d: { String: (Int32) => Int32 } = { "a": inc }
print(key(d)(2))
val rest = <T>(o: T) =>
  val { a, ...others } = o
  return others
print(rest({ "a": 1, "f": inc })["f"](3))
val add = (a: Int32, b: Int32) => a + b
val same = <T>(f: T) => f
print(same(add(1,))(4))
val outer = <U>(o: U) => pick(o)
val n = outer({ "f": () => 7 })
print(n())
print(toString([pick({ "f": inc })].map(q => q(9))))
"#);
    assert_eq!(out, ["3", "4", "2", "3", "4", "5", "7", "[10]"]);
    let stderr = run_expect_err("val pick = <T>(o: T) => o[\"f\"]\nval g = pick({ \"f\": 3 })\ng()\n");
    assert!(stderr.contains("used as Function"), "{stderr}");
}

#[test]
fn test_calling_a_name_whose_definition_failed_adds_no_error() {
    let (ok, errors) = check_source(
        "val add = (a: Int32, b: Int32): Int32 => a + b\nval add5 = add(5)\nval x = add5(6)\n",
    );
    assert!(!ok);
    assert!(errors.contains("Too few arguments") && !errors.contains("Cannot call"), "{errors}");
}

/// An `is V` arm covers the member `V` of a union, although a recursive type is spelled at another
/// depth in the arm than in the scrutinee (#1275).
#[test]
fn test_an_arm_covers_a_recursive_member_in_any_union() {
    let out = run(r#"import { print } from "std/io"
type L = { "t": "lit", "v": Int32 }
type Add = { "t": "add", "l": E, "r": E }
type E = L | Add
val tagged = (x: E | Int32): Int32 =>
  return match x
    is L => x["v"]
    is Add => 100
    is Int32 => x
type P = { "a": Int32, "next": F | Null }
type Q = { "b": Int32, "next": F | Null }
type F = P | Q
val untagged = (x: F | Int32): Int32 =>
  return match x
    is P => x["a"]
    is Q => x["b"] + 10
    is Int32 => x
val alone = (x: F): Int32 =>
  return match x
    is Q => 2
    is P => 1
val add: E = { "t": "add", "l": { "t": "lit", "v": 1 }, "r": { "t": "lit", "v": 2 } }
val lit: E = { "t": "lit", "v": 7 }
val p: F = { "a": 3, "next": { "b": 4, "next": null } }
val q: F = { "b": 4, "next": p }
print("${tagged(add)} ${tagged(lit)} ${tagged(5)}")
print("${untagged(p)} ${untagged(q)} ${untagged(5)}")
print("${alone(p)} ${alone(q)}")
"#);
    assert_eq!(out, ["100 7 5", "3 14 5", "1 2"]);
}

#[test]
fn test_arms_cover_mutually_recursive_members_in_either_order() {
    let out = run(r#"import { print } from "std/io"
type A = { "n": Int32, "b": B | Null }
type B = { "s": String, "a": A | Null }
val first = (x: A | B): String =>
  return match x
    is A => "A"
    is B => "B"
val second = (x: B | A | Int32): String =>
  return match x
    is B => "B"
    is A => "A"
    is Int32 => "int"
val a: A = { "n": 1, "b": { "s": "x", "a": null } }
val b: B = { "s": "y", "a": a }
print("${first(a)} ${first(b)} ${second(a)} ${second(b)} ${second(1)}")
"#);
    assert_eq!(out, ["A B A B int"]);
}

/// The members here differ from the arms only inside a recursive field.
#[test]
fn test_a_member_missing_an_arm_is_refused_however_deep_it_differs() {
    for (decls, member, arm) in [
        (
            "type A = { \"next\": A | Null, \"v\": Int32 }\ntype B = { \"next\": B | Null, \"v\": String }",
            "A | B",
            "A",
        ),
        (
            "type A = { \"in\": { \"d\": A | Null, \"k\": \"a\" } }\ntype B = { \"in\": { \"d\": B | Null, \"k\": \"a\" | \"b\" } }",
            "A | B",
            "A",
        ),
        (
            "type A = { \"next\": A | Null }\ntype B = { \"next\": B | Null, \"extra\": Int32 }",
            "A | B",
            "B",
        ),
    ] {
        let stderr = run_expect_err(&format!(
            "{decls}\nval f = (x: {member} | Int32): Int32 =>\n  return match x\n    is {arm} => 1\n    is Int32 => x\n"
        ));
        assert!(stderr.contains("non-exhaustive"), "{decls}: {stderr}");
    }
}

/// The shapes a recursive field can take, each naming the type itself in more than one union member.
const RECURSIVE_FIELDS: [&str; 3] = ["X | X[]", "X | Null | X[]", "X | { String: X }"];

#[test]
fn test_two_recursive_types_of_one_shape_compare_in_bounded_time() {
    for field in RECURSIVE_FIELDS {
        let (d, w) = (field.replace('X', "D"), field.replace('X', "W"));
        let (ok, out) = check_source(&format!(
            "type D = {{ \"n\": Int32, \"in\": {d} }}\ntype W = {{ \"n\": Int32, \"in\": {w} }}\nval f = (d: D): W => d\n"
        ));
        assert!(ok, "{field}: {out}");
    }
}

#[test]
fn test_a_difference_inside_two_recursive_types_is_still_refused() {
    for field in RECURSIVE_FIELDS {
        let (d, w) = (field.replace('X', "D"), field.replace('X', "W"));
        for n in ["Int32 | String", "Int8"] {
            let (ok, out) = check_source(&format!(
                "type D = {{ \"n\": Int32, \"in\": {d} }}\ntype W = {{ \"n\": {n}, \"in\": {w} }}\nval f = (d: D): W => d\n"
            ));
            assert!(!ok && out.contains("Expected type W, got D"), "{field} {n}: {out}");
        }
    }
}

/// Whether `D` fits `X` is first asked while `D` fits `W` is assumed; `D` does not fit `W`, so the
/// answer reached then must not be used again.
#[test]
fn test_a_success_resting_on_a_failed_comparison_is_not_remembered() {
    let source = |bad: &str| {
        format!(
            "type D = {{ \"a\": D | Null, \"bad\": Int32 }}\ntype W = {{ \"a\": X | Null, \"bad\": {bad} }}\ntype X = {{ \"a\": W | Null, \"bad\": Int32 }}\nval f = (d: D): W | X => d\n"
        )
    };
    let (ok, out) = check_source(&source("Int32"));
    assert!(ok, "{out}");
    let (ok, out) = check_source(&source("String"));
    assert!(!ok && out.contains("got D"), "{out}");
}

const TWO_RECURSIVE_UNIONS: &str = r#"import { print } from "std/io"
type P = { "a": Int32, "next": E | Null }
type E = P | { "b": String }
type P2 = { "a": Int32, "next": E2 | Null }
type E2 = P2 | { "c": Int32 }
"#;

/// #1304: an `is` test of one recursive union against a member of another ends, with an ordinary
/// error for what the test does not prove.
#[test]
fn test_is_against_a_member_of_another_recursive_union_ends() {
    let (ok, errors) = check_source(&format!(
        "{TWO_RECURSIVE_UNIONS}val f = (x: E): Int32 =>\n  if x is P2 then return x[\"a\"]\n  return 0\nprint(f({{ \"b\": \"t\" }}))\n"
    ));
    assert!(!ok && errors.contains("Expected type Int32, got Int32 | Null"), "{errors}");
    let (ok, errors) = check_source(&format!(
        "{TWO_RECURSIVE_UNIONS}val f = (x: E): Int32 =>\n  return match x\n    is P2 => 1\n    is P => 2\nprint(f({{ \"b\": \"t\" }}))\n"
    ));
    assert!(!ok && errors.contains("non-exhaustive match"), "{errors}");
}

/// Two types that differ only where one of them meets its own name again are not one type: `x`
/// stays the union it was declared as.
#[test]
fn test_types_differing_inside_a_recursive_field_are_not_taken_for_one() {
    let (ok, errors) = check_source(
        r#"type R = { "k": String, "kids": R[] }
type O = { "k": String, "kids": { "k": String, "kids": { "k": "leaf", "kids": Null[] }[] }[] }
val leaf = (o: O): String => o["k"]
val f = (x: R | { "c": Int32 }): String =>
  if x is O then return leaf(x)
  return ""
"#,
    );
    assert!(!ok && errors.contains("Argument 1 has type R | {"), "{errors}");
}

const NARROWED_ANYVAL: &str = r#"import { print } from "std/io"
type P = { "k": "p", "n": Int32, "in": { "s": String } }
val x: AnyVal = { "k": "p", "n": 1, "in": { "s": "a" } }
val other: AnyVal = x
"#;

/// #1302: a write through any `AnyVal` name that may not fit what a test proved of an `AnyVal`
/// ends the narrowing, and the error for a later use names the write.
#[test]
fn test_a_write_that_does_not_fit_ends_an_anyval_narrowing() {
    for write in ["other[\"n\"] = \"zz\"", "x[\"n\"] = null", "x[\"k\"] = \"zz\"", "other[\"in\"][\"s\"] = 5"] {
        for body in [
            format!("if x is P then\n  {write}\n  val y: P = x\n  print(y)\n"),
            format!("match x\n  is P =>\n    {write}\n    val y: P = x\n    print(y)\n  else => print(0)\n"),
        ] {
            // Inside the arm `x` is a `P`, so a write through `x` is checked against `P` itself.
            if body.starts_with("match") && write.starts_with("x[") {
                continue;
            }
            let (ok, errors) = check_source(&format!("{NARROWED_ANYVAL}{body}"));
            assert!(!ok && errors.contains("Expected type P, got AnyVal"), "{body}\n{errors}");
        }
    }
    let (ok, errors) = check_source(&format!("{NARROWED_ANYVAL}if x is P then\n  other[\"n\"] = \"zz\"\n  val y: P = x\n  print(y)\n"));
    assert!(!ok && errors.contains("the earlier check no longer holds"), "{errors}");
}

#[test]
fn test_a_write_that_fits_keeps_an_anyval_narrowing() {
    let out = run(&format!(
        r#"{NARROWED_ANYVAL}if x is P then
  other["n"] = 2
  other["extra"] = "zz"
  val y: P = x
  print(y["n"])
if x is P then
  val y: P = x
  other["n"] = "zz"
  print(y["n"])
"#
    ));
    assert_eq!(out, ["2", "2"]);
}

#[test]
fn test_two_names_for_one_recursive_record_are_one_type() {
    let out = run(
        r#"import { print } from "std/io"
type L = { "v": Int32, "next": L | Null }
type K = { "v": Int32, "next": K | Null }
val f = (x: L | String): Int32 =>
  if x is K then return x["v"]
  return 0
val l: L = { "v": 4, "next": { "v": 5, "next": null } }
print("${f(l)} ${f("s")}")
val g = (x: L | String): Null =>
  if x is L then x["v"] = 9
  return null
g(l)
print(l)
"#,
    );
    assert_eq!(out, ["4 0", r#"{"v": 9, "next": {"v": 5, "next": null}}"#]);
}

/// #1321: a list literal passed through a generic function takes the element type the result is
/// expected at.
#[test]
fn test_a_list_literal_through_a_generic_call_takes_the_expected_element_type() {
    let source = r##"import { print } from "std/io"
import { push } from "std/array"
type B = { "n": Int32 }
val idg = <T>(x: T): T => x
val xs: (String | Null)[] = idg(["x"])
xs.push(null)
print(xs)
val v: B = { "n": 1 }
val r: { "items": (B | Null)[] } = { "items": idg([v]) }
r["items"].push(null)
print(r)
val ys: (String | Null)[] = ["y"].idg()
ys.push(null)
print(ys)
"##;
    assert_eq!(run(source), vec![r#"["x", null]"#, r#"{"items": [{"n": 1}, null]}"#, r#"["y", null]"#]);
}

/// A list that already has a name keeps its element type through a generic call.
#[test]
fn test_a_named_list_through_a_generic_call_is_not_widened() {
    let error = run_expect_err(
        r##"val idg = <T>(x: T): T => x
val a = ["x"]
val xs: (String | Null)[] = idg(a)
"##,
    );
    assert!(error.contains("Expected type (String | Null)[], got String[]"), "{error}");
}

const THREE_VARIANTS: &str = r#"import { print } from "std/io"
type Leaf = { "k": "leaf", "v": Int32 }
type Node = { "k": "node", "n": Int32 }
type Fork = { "k": "fork", "f": Int32 }
type V = Leaf | Node | Fork
"#;

// #1265: what earlier tests leave of a tagged union holds for the next test, and each of two tests
// joined by `||`, or two negated ones joined by `&&`, counts.
#[test]
fn test_chained_tests_of_three_variants_narrow_a_local() {
    let out = run(&format!(
        r#"{THREE_VARIANTS}val early = (x: V): Int32 =>
  if x is Leaf then return 1
  if x is Node then return 2
  val y: Fork = x
  return y["f"]
val either = (x: V): Int32 =>
  if x is Leaf || x is Node then return 1
  val y: Fork = x
  return y["f"]
val neither = (x: V): Int32 =>
  if !(x is Leaf) && !(x is Node) then
    val y: Fork = x
    return y["f"]
  val z: Leaf | Node = x
  print(z)
  return 0
val arms = (x: V): Int32 =>
  if x is Leaf then return 1
  return match x
    is Node => 2
    else =>
      val y: Fork = x
      y["f"]
val f: V = {{ "k": "fork", "f": 7 }}
val n: V = {{ "k": "node", "n": 5 }}
print("${{early(f)}} ${{either(f)}} ${{neither(f)}} ${{arms(f)}}")
print("${{early(n)}} ${{either(n)}} ${{arms(n)}}")
print(neither(n))
"#
    ));
    assert_eq!(out, vec!["7 7 7 7", "2 1 2", r#"{"k": "node", "n": 5}"#, "0"]);
}

#[test]
fn test_a_test_that_leaves_two_variants_does_not_narrow_to_one() {
    for body in [
        "  if x is Leaf then return 1\n  val y: Fork = x\n  return 0",
        "  if x is Leaf && x is Node then return 1\n  val y: Fork = x\n  return 0",
        "  if x is Leaf || x[\"k\"] == \"zzz\" then\n    val y: Leaf = x\n    return 1\n  return 0",
        "  if x is Leaf then print(1)\n  val y: Node | Fork = x\n  return 0",
    ] {
        let err = run_expect_err(&format!("{THREE_VARIANTS}val f = (x: V): Int32 =>\n{body}\nprint(0)\n"));
        assert!(err.contains("Expected type"), "{body}: {err}");
    }
}

#[test]
fn test_a_read_tested_earlier_says_to_bind_it_first() {
    let advice = "does not narrow a later read of it";
    for read in ["r[\"x\"]", "xs[0]", "m[\"k\"]"] {
        for test in [format!("  if {read} is Leaf then return 0"), format!("  match {read}\n    is Leaf => return 0\n    else => null")] {
            let err = run_expect_err(&format!(
                "{THREE_VARIANTS}val f = (r: {{ \"x\": V }}, xs: V[], m: {{ String: V }}): Int32 =>\n{test}\n  val w: Node = {read}\n  return w[\"n\"]\nprint(0)\n"
            ));
            assert!(err.contains(advice), "{test}: {err}");
        }
    }
    let untested = run_expect_err(&format!(
        "{THREE_VARIANTS}val f = (r: {{ \"x\": V }}): Int32 =>\n  val w: Node = r[\"x\"]\n  return w[\"n\"]\nprint(0)\n"
    ));
    assert!(!untested.contains(advice), "{untested}");
}

/// A type test is structural, so two `||` tests that share a member do not rule the others out: a value
/// of another record type passes both (#1265).
#[test]
fn test_overlapping_record_tests_keep_every_member_they_could_pass_for() {
    let src = r#"import { print } from "std/io"
type A = { "a": Int32 }
type B = { "a": Int32, "b": Int32 }
type C = { "c": String }
val f = (x: A | B | C): String =>
  if (x is A || x is C) && (x is B || x is C) then return "c=${x["c"]}"
  return "other"
print(f({ "a": 1, "b": 2 }))
print(f({ "c": "text" }))
print(f({ "a": 1 }))
"#;
    assert_eq!(run(src), vec!["c=null", "c=text", "other"]);
    run_asan_case(src, true, true);
}

/// Tests that failed rule their types out, though the records share no key (#1265).
#[test]
fn test_two_failed_record_tests_leave_the_third_record() {
    let src = r#"import { print } from "std/io"
type A = { "a": Int32 }
type B = { "b": Int32 }
type C = { "c": Int32 }
val f = (x: A | B | C): Int32 =>
  if x is A || x is B then return 0
  val y: C = x
  return y["c"]
val g = (x: A | B | C): Int32 =>
  if !(x is A) && !(x is B) then
    val y: C = x
    return y["c"]
  return 0
val v: C = { "c": 3 }
print(f(v))
print(g(v))
"#;
    assert_eq!(run(src), vec!["3", "3"]);
}

const BINARY_OPERATORS: [&str; 20] = [
    "+", "-", "*", "/", "%", "==", "!=", "<", "<=", ">", ">=", "<<", ">>", "&", "^", "|", "&&", "||", "??", "=",
];

/// Source with `{op}` ending a line, in every place an expression can stand, with the operand
/// indented below it, and at the same column.
fn trailing_operator_sources(op: &str) -> Vec<String> {
    [
        "val f = (a: Int32) =>\n  val b = a\n  return b {op}\n    a\n",
        "val f = (a: Int32) =>\n  val x = a {op}\n    a\n  return x\n",
        "val a = 1\nval x = a {op}\na\n",
        "val a = 1\nprint(1)\nvar x = 0\nx = a {op}\n  a\n",
        "val f = (a: Int32) =>\n  if a {op}\n    a then\n    return 1\n  return 2\n",
        "val f = (a: Int32) => match a\n  is Int32 => a {op}\n    a\n  else => 0\n",
        "val f = (a: Int32) =>\n  return a {op}\n",
    ]
    .iter()
    .map(|s| s.replace("{op}", op))
    .collect()
}

#[test]
fn test_trailing_binary_operator_is_a_parse_error() {
    for op in BINARY_OPERATORS.iter().filter(|op| **op != "=") {
        for src in trailing_operator_sources(op) {
            let d = parse_diagnostics(&src);
            let expected = format!("`{op}` ends the line, so it has no right-hand side");
            assert_eq!(d.first(), Some(&expected), "{src:?}: {d:?}");
        }
    }
}

#[test]
fn test_trailing_binary_operator_error_points_at_the_operator() {
    let out = run_expect_err("val a = 1\nval b = a +\n  a\n");
    assert!(out.contains(":2:11"), "{out}");
    assert!(out.contains("on the same line"), "{out}");
    let out = run_expect_err("val a = true\nval b = a &&\n  a\n");
    assert!(out.contains("begin the next line with `&&`"), "{out}");
}

#[test]
fn test_line_breaks_after_an_operator_are_free_inside_delimiters() {
    for op in BINARY_OPERATORS.iter().filter(|op| **op != "=") {
        for src in [
            "val x = (a {op}\n  b)\n",
            "val x = f(a {op}\nb)\n",
            "val x = [a {op}\n    b]\n",
            "val x = { \"k\": a {op}\n  b }\n",
            "val x = a[a {op}\n  b]\n",
        ] {
            let src = src.replace("{op}", op);
            let d = parse_diagnostics(&src);
            assert!(d.is_empty(), "{src:?}: {d:?}");
        }
    }
    assert!(parse_diagnostics("val x = a\n  && b\n  || c\n").is_empty());
}

#[test]
fn test_missing_operand_is_an_error_not_null() {
    for src in [
        "val x =\n",
        "val f = () =>\n  val x =\nprint(1)\n",
        "var x = 1\nx =\n",
        "val x = -\n  1\n",
        "val x = -\n1\n",
        "val f = () =>\n  return -\n",
        "val x = !\n",
        "val x = ~\n",
        "val x = a[\n",
        "val x = a[0] =\n",
        "val x = a is\n",
        "val x = f(\n",
    ] {
        assert!(!parse_diagnostics(src).is_empty(), "{src:?} parsed without an error");
    }
}

#[test]
fn test_fmt_leaves_a_trailing_operator_file_untouched() {
    let src = "val f = (a: Int32) =>\n  val b = a\n  return   b ==\n    a\n";
    let path = write_test_fixture(src);
    let out = lin_cmd().args(["fmt", path.to_str().unwrap()]).output().unwrap();
    let after = fs::read_to_string(&path).unwrap();
    let _ = fs::remove_file(&path);
    assert!(!out.status.success());
    assert_eq!(after, src);
}

#[test]
fn test_binary_operator_with_nothing_after_it_does_not_mention_lines() {
    for src in ["val b = 1 +", "print(\"${1 +}\")\n"] {
        let d = parse_diagnostics(src);
        assert_eq!(d.first().map(String::as_str), Some("something is missing after `+`"), "{src:?}: {d:?}");
    }
}

/// An iterator given where an array is declared is told apart from a wrong element type.
#[test]
fn test_iterator_for_an_array_is_not_reported_as_an_element_mismatch() {
    let (ok, msg) = check_source(
        "import { range } from \"std/iter\"\nval from = (start: Int32): Int32[] => range(start, start + 2)\n",
    );
    assert!(!ok);
    assert!(msg.contains("is not an array") && !msg.contains("expected `Int32`, found `Int32`"), "{msg}");
}

const MISS_PICK: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
type Miss = { "kind": "miss", "at": Int32 }
val pick = <U>(f: () => U | Miss): U | Miss =>
  return f()
"#;

#[test]
fn test_a_tagged_record_literal_in_a_result_keeps_its_tag_beside_a_type_parameter() {
    let body = r#"val a: Int32 | Miss = pick(() => if 1 == 1 then { "kind": "miss", "at": 1 } else 3)
val b = pick(() =>
  if 1 == 1 then
    return { "kind": "miss", "at": 2 }

  return 3
)
val c = pick(() =>
  val n = 4
  return match n
    is Int32 => { "kind": "miss", "at": n }
    else => n
)
val checked: (Int32 | Miss)[] = [a, b, c]
print(toString(checked))
val word = <U>(f: () => U | "none"): U | "none" =>
  return f()
val d: Int32 | "none" = word(() => if 1 == 1 then "none" else 5)
print(d)
"#;
    let out = run(&format!("{MISS_PICK}{body}"));
    assert_eq!(
        out,
        vec![r#"[{"kind": "miss", "at": 1}, {"kind": "miss", "at": 2}, {"kind": "miss", "at": 4}]"#, "none"]
    );
}

#[test]
fn test_a_literal_that_fits_no_concrete_member_is_the_type_parameter() {
    let body = r#"val e = pick(() => if 1 == 1 then { "kind": "other", "at": 1 } else "x")
val wanted: Boolean = e
"#;
    let err = run_expect_err(&format!("{MISS_PICK}{body}"));
    assert!(err.contains(r#"{ "kind": String, "at": Int32 } | String"#), "{err}");
}

#[test]
fn test_an_annotation_of_the_widened_type_on_the_call_is_still_accepted() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { tryMap } from "std/iter"
type Wide = { "type": String, "message": String }
val a: (Wide | Int32)[] | Error = [1, 9].tryMap(x => if x > 5 then { "type": "error", "message": "m" } else x)
val b: Int32[] | Error = [1].tryMap(x => if x > 5 then { "type": "error", "message": "m" } else x)
val c = [1, 9].tryMap(x => if x > 5 then { "type": "error", "message": "m" } else x)
val take = (v: (Wide | Int32)[] | Error): Null =>
  print(toString(v))
take(a)
take(b)
take(c)
"#);
    let failed = r#"{"type": "error", "message": "m"}"#;
    assert_eq!(out, vec![failed, "[1]", failed]);
}

#[test]
fn test_code_that_handles_an_error_literal_as_an_element_is_refused() {
    let head = r#"import { print } from "std/io"
import { toString } from "std/string"
import { tryMap } from "std/iter"
type Wide = { "type": String, "message": String }
val r = [1, 2].tryMap(x => if x > 5 then { "type": "error", "message": "m" } else x)
"#;
    for (rest, expected) in [
        ("val a: (Wide | Int32)[] | Error = r\n", "got Int32[] |"),
        ("if r is Error then print(\"e\")\nelse\n  val a: (Wide | Int32)[] = r\n  print(toString(a))\n", "got Int32[]"),
        ("if r is Error then print(\"e\")\nelse\n  print(toString(r[0][\"message\"]))\n", "cannot index into `Int32`"),
        ("var v = r\nv = [{ \"type\": \"info\", \"message\": \"added\" }]\n", "got { \"type\": String, \"message\": String }[]"),
    ] {
        let err = run_expect_err(&format!("{head}{rest}"));
        assert!(err.contains(expected), "{rest}: {err}");
    }
}

// Each level of nesting is checked once: a factor per level would take hours at this depth, both
// where the literal fits its member and where it does not.
#[test]
fn test_result_literals_nested_through_callbacks_are_checked_once_per_level() {
    for kids in ["AnyVal", "Int32", "(Node | Int32)[]"] {
        let mut literal = "a21".to_string();
        for level in (0..22).rev() {
            literal = format!("each(xs, a{level} => {{ \"kind\": \"node\", \"kids\": {literal} }})");
        }
        let src = format!(
            r#"import {{ print }} from "std/io"
type Node = {{ "kind": "node", "kids": {kids} }}
val each = <T, U>(xs: T[], f: (T) => U | Node): (U | Node)[] =>
  val out: (U | Node)[] = []
  return out
val xs = [1, 2]
val r = {literal}
print("ok")
"#
        );
        let started = std::time::Instant::now();
        let (ok, out) = check_source(&src);
        assert!(ok, "kids {kids}: {out}");
        assert!(started.elapsed().as_secs() < 30, "kids {kids} took {:?}", started.elapsed());
    }
}

#[test]
fn test_a_result_literal_with_extra_fields_is_the_member_it_is_written_for() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { tryMap } from "std/iter"
val a: Int32[] | Error = [1, 9].tryMap(x => if x > 5 then { "type": "error", "message": "big", "line": x } else x)
print(toString(a))

type Skip = { "kind": "skip" }
val pick = <U>(f: (Int32) => U | Skip): U | Skip =>
  return f(7)

val b: Int32 | Skip = pick(n => if n > 0 then { "kind": "skip", "n": n } else n)
val c: Int32 | Skip = pick(n =>
  return match n
    is 7 => { "kind": "skip", "n": n }
    else => n
)
val d: Int32 | Skip = pick(n =>
  if n > 0 then
    return { "kind": "skip", "n": n }

  return n
)
val annotated = (n: Int32): Int32 | Skip => if n > 0 then { "kind": "skip", "n": n } else n
print(toString([b, c, d, annotated(7)]))
"#);
    let skip = r#"{"kind": "skip", "n": 7}"#;
    assert_eq!(
        out,
        vec![r#"{"type": "error", "message": "big", "line": 9}"#.to_string(), format!("[{skip}, {skip}, {skip}, {skip}]")]
    );
}

#[test]
fn test_a_result_literal_is_typed_for_a_map_member_and_among_members_that_both_fit() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type Flags = { String: "on" | "off" }
val flags = <U>(f: () => U | Flags): U | Flags =>
  return f()

val a: Int32 | Flags = flags(() => if 1 == 1 then { "x": "on", "y": "off" } else 3)
print(toString(a))

type Short = { "kind": "a" }
type Long = { "kind": "a", "n": Int32 }
val both = <U>(f: () => U | Short | Long): U | Short | Long =>
  return f()

val b: Int32 | Short | Long = both(() => if 1 == 1 then { "kind": "a", "n": 1 } else 3)
val annotated: Short | Long = { "kind": "a", "n": 1 }
print(toString([b, annotated]))
"#);
    let long = r#"{"kind": "a", "n": 1}"#;
    assert_eq!(out, vec![r#"{"x": "on", "y": "off"}"#.to_string(), format!("[{long}, {long}]")]);
}

#[test]
fn test_a_record_with_extra_fields_written_for_a_member_is_not_an_element() {
    let err = run_expect_err(r#"import { tryMap } from "std/iter"
type Wide = { "type": String, "message": String, "line": Int32 }
val r = [1].tryMap(x => if x > 5 then { "type": "error", "message": "m", "line": x } else x)
val a: (Wide | Int32)[] | Error = r
"#);
    assert!(err.contains("got Int32[] |"), "{err}");
}

#[test]
fn test_a_lambda_body_takes_the_declared_return_type() {
    let shapes = [
        "val mk = (): F => (x) => x\nval r = mk()(3)",
        "val mk = (): F => ((x) => x)\nval r = mk()(3)",
        "val mk = (c: Boolean): F => if c then ((x) => x) else ((x) => \"a\")\nval r = mk(true)(3)",
        "val mk = (c: Int32): F =>\n  match c\n    is 0 => (x) => x\n    else => (x) => \"a\"\nval r = mk(0)(3)",
        "val f: F = if true then ((x) => x) else ((x) => \"a\")\nval r = f(3)",
        "val f: () => F = () => (x) => x\nval r = f()(3)",
        "val mk = (): { \"f\": F } => { \"f\": (x) => x }\nval r = mk()[\"f\"](3)",
        "val mk = (): F[] => [(x) => x]\nval r = mk()[0](3)",
        "val mk = (): F[] => if true then [(x) => x] else []\nval r = mk()[0](3)",
        "val mk = (): (Int32) => F => (a) => (x) => x\nval r = mk()(1)(3)",
        "val mk = (): F =>\n  val k = 1\n  return (x) => x\nval r = mk()(3)",
        "val mk = (c: Boolean): F =>\n  val k = 1\n  return if c then ((x) => x) else ((x) => \"a\")\nval r = mk(true)(3)",
        "val mk = (): F | Null => (x) => x\nval g = mk()\nval r = if g != null then g(3) else \"\"",
        "val tw = <T>(f: (T) => T): (T) => String => (x) => f(x)\nval r = tw((a: Int32) => a)(3)",
        "var s: F = (x) => \"a\"\ns = (x) => x\nval r = s(3)",
        "type R = { \"f\": F }\nval h: R = { \"f\": (x) => x }\nval r = h[\"f\"](3)",
    ];
    for shape in shapes {
        let program = |result: &str| {
            format!("import {{ print }} from \"std/io\"\ntype F = (Int32) => {result}\n{shape}\nprint(\"${{r}}!\")\n")
        };
        let wrong = program("String");
        let err = run_expect_err(&wrong);
        assert!(err.contains("declared return type is String"), "{wrong}\n{err}");
    }
}

#[test]
fn test_a_lambda_body_of_the_declared_type_runs() {
    let out = run(r#"import { print } from "std/io"
import { reduce } from "std/iter"
type F = (Int32) => Int32
val single = (k: Int32): F => (x) => x * k
val arms = (c: Boolean): F => if c then ((x) => x + 1) else ((x) => x - 1)
val pick = (c: Int32): F =>
  match c
    is 0 => (x) => x
    else => (x) => x * x
val fs = (): F[] => [(x) => x + 2, (x) => x + 3]
val box = (): { "f": F } => { "f": (x) => x * 10 }
val nested = (): (Int32) => F => (a) => (x) => a * 100 + x
val maybe = (c: Boolean): F | Null => if c then ((x) => x) else null
val twice = <T>(f: (T) => T): (T) => T => (x) => f(f(x))
val either = (): (Int32) => Int32 | String => (x) => if x > 0 then x else "none"
val unit = (): (Int32) => Null => (x) => print("unit ${x}")
print("${single(3)(7)} ${arms(true)(7)} ${arms(false)(7)} ${pick(1)(7)}")
print("${fs()[1](7)} ${box()["f"](7)} ${nested()(2)(7)}")
val m = maybe(true)
if m != null then print("${m(9)}")
print("${twice((n: Int32) => n * 3)(2)} ${either()(1)} ${either()(0)}")
unit()(5)
type Failure = { "type": "error", "message": String }
type Source = { "get": (Int32) => Int32[][] | Failure }
val empty: Source = { "get": (k: Int32) => [[]] }
var seen = 0
val note: ((Int32) => Null) | Null = (n: Int32): Null => seen = n
if note != null then note(6)
print("${empty["get"](1)} ${seen}")
val words = ["a", "b"].reduce({}, (acc: { String: Int32 }, w) => { ...acc, [w]: 1 })
val total = [1, 2].reduce(0, (a: Int64, n) => a + n)
print("${words} ${total}")
val wider = (): F => (x: Int64) => 7
val either_in = (): F => (x: Int32 | String) => 8
val dynamic = (): F => (x: AnyVal) => 9
print("${wider()(0)}${either_in()(0)}${dynamic()(0)}")
"#);
    assert_eq!(out, vec!["21 8 6 49", "10 70 207", "9", "18 1 none", "unit 5", "[[]] 6", "{\"a\": 1, \"b\": 1} 3", "789"]);
}

#[test]
fn test_a_lambda_body_takes_its_parameter_types_unboxed() {
    let ir = build_ir(r#"import { print } from "std/io"
val scaled = (k: Int32): (Int32) => Int32 => (x) => x * k + 1
print("${scaled(2)(3)}")
"#);
    assert!(!ir.contains("call ptr @lin_tagged_arith"), "{ir}");
}

#[test]
fn test_a_declaration_inside_a_callback_is_checked() {
    let shapes = [
        "range(0, 2).map(i =>\n  val r: R = { \"f\": (x) => x }\n  return r\n)",
        "range(0, 2).for(i =>\n  val fs: F[] = [(x) => x]\n  print(fs[0](i))\n)",
        "range(0, 2).for(i =>\n  val m: { String: F } = { \"a\": (x) => x }\n  print(\"${m[\"a\"] == null}\")\n)",
        "range(0, 2).for(i =>\n  var f: F = (x) => \"a\"\n  f = (x) => x\n  print(f(i))\n)",
        "range(0, 2).map(i => (k: Int32): F => (x) => x + k)",
    ];
    for shape in shapes {
        let program = format!(
            "import {{ print }} from \"std/io\"\nimport {{ range, map, for }} from \"std/iter\"\ntype F = (Int32) => String\ntype R = {{ \"f\": F }}\n{shape}\n"
        );
        let err = run_expect_err(&program);
        assert!(err.contains("declared return type is String"), "{program}\n{err}");
    }
}

#[test]
fn test_a_lambda_with_a_null_result_discards_its_value() {
    let shapes = [
        "val mk = (): N => (x) => x + 1\nmk()(1)",
        "val mk = (c: Boolean): N => if c then ((x) => x + 1) else ((x) => x)\nmk(true)(1)",
        "val mk = (): { \"f\": N } => { \"f\": (x) => x + 1 }\nmk()[\"f\"](1)",
        "val mk = (): N[] => [(x) => x + 1]\nmk()[0](1)",
        "val mk = (): N | Null => (x) => x + 1\nmk()",
        "val mk = (): (Int32) => N => (a) => (x) => x + a\nmk()(1)(2)",
        "val f: N = if true then ((x) => x + 1) else ((x) => x)\nf(1)",
        "val f: () => N = () => (x) => x + 1\nf()(1)",
        "var f: N = (x) => null\nf = (x) => x + 1\nf(1)",
    ];
    for shape in shapes {
        let program = format!("import {{ print }} from \"std/io\"\ntype N = (Int32) => Null\n{shape}\nprint(\"ok\")\n");
        assert_eq!(run(&program), vec!["ok"], "{program}");
    }
}

#[test]
fn test_an_empty_list_arm_of_a_lambda_body_takes_the_declared_element_type() {
    let out = run(r#"import { print } from "std/io"
val lists = (n: Int32): (Int32) => Int32[] => (x) => if x > n then [] else [x, n]
print("${lists(1)(2)} ${lists(3)(2)}")
"#);
    assert_eq!(out, vec!["[] [2, 3]"]);
}

// Questions about a union are asked all through a check, and answering one must not cost a pass over
// every union declared.
#[test]
fn test_many_recursive_record_unions_check_in_bounded_time() {
    let mut src = String::from(
        "import { print } from \"std/io\"\nimport { map } from \"std/iter\"\nimport { join } from \"std/string\"\n",
    );
    for u in 0..40 {
        src.push_str(&format!("type Leaf{u} = {{ \"type\": \"leaf{u}\", \"n\": Int32 }}\n"));
        for k in 0..5 {
            src.push_str(&format!(
                "type N{u}x{k} = {{ \"type\": \"n{u}x{k}\", \"op\": \"+\" | \"-\", \"f{k}\": Int32, \"kids\": T{u}[], \"next\": T{u} | Null }}\n"
            ));
        }
        src.push_str(&format!("type T{u} = Leaf{u} | N{u}x0 | N{u}x1 | N{u}x2 | N{u}x3 | N{u}x4\n"));
        src.push_str(&format!("val show{u} = (t: T{u}): String =>\n  match t\n    is Leaf{u} => \"${{t[\"n\"]}}\"\n"));
        for k in 0..5 {
            src.push_str(&format!(
                "    is N{u}x{k} => \"${{t[\"f{k}\"]}} ${{t[\"op\"]}} ${{t[\"kids\"].map(show{u}).join(\",\")}}\"\n"
            ));
        }
        src.push_str(&format!(
            "val v{u}: T{u} = {{ \"type\": \"n{u}x1\", \"op\": \"+\", \"f1\": {u}, \"kids\": [{{ \"type\": \"leaf{u}\", \"n\": 1 }}], \"next\": null }}\nprint(show{u}(v{u}))\n"
        ));
    }
    let path = scratch("many_recursive_unions.lin");
    std::fs::write(&path, src).unwrap();
    let start = std::time::Instant::now();
    let mut child = lin_cmd().arg("check").arg(&path).env("LIN_BUILD_CACHE", "0").spawn().unwrap();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed().as_secs() > 30 {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("lin check of 40 recursive record unions did not finish in 30 s");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert!(status.success());
}

// #1398: a parameter with no written type takes the type the function is used at, result included.
#[test]
fn test_function_without_parameter_types_is_refused_where_its_result_does_not_fit() {
    let id = "val id = (x) => x\n";
    let run_s = "val run = (g: (Int32) => String): String => g(3)\n";
    for body in [
        "val s: (Int32) => String = id\n",
        "val h: { \"f\": (Int32) => String } = { \"f\": id }\n",
        "val fs: ((Int32) => String)[] = [id]\n",
        "val s: (Int32) => { \"a\": String } = (x) => return { \"a\": x }\nval w = (x) => { \"a\": x }\nval t: (Int32) => { \"a\": String } = w\n",
        "val wrap = (x) => [x]\nval s: (Int32) => String[] = wrap\n",
        "val gid = <T>(x: T): T => x\nval s: (Int32) => String = gid\n",
        "val mk = (): (Int32) => (Int32) => String => (a) => return (x) => x\n",
        "val a = run(if true then ((x) => x) else ((x) => \"a\"))\n",
        "val a = run(id)\n",
        "val both = <T>(g: (T) => String, v: T): String => g(v)\nval a = both(id, 3)\n",
        "val both = <T>(v: T, g: (T) => String): String => g(v)\nval a = both(3, id)\n",
        "val both = <T>(g: (T) => Int32, v: T): Int32 => g(v)\nval a = both(id, \"q\")\n",
        // Accepted before a later use gives the parameter another type.
        "val s: (Int32) => Int32 = id\nval a = id(\"abc\")\n",
        "val s: (Int32 | String) => Int32 | String = id\nval a = id(3)\n",
    ] {
        let src = format!("{id}{run_s}{body}");
        let (ok, msg) = check_source(&src);
        assert!(!ok && (msg.contains("Expected type") || msg.contains("expected") || msg.contains("declared return type")), "{src}{msg}");
    }
}

#[test]
fn test_function_without_parameter_types_is_used_at_several_types() {
    assert_union_case(
        r##"import { print } from "std/io"
val id = (x) => x
val one = (x) => "a"
val other = (x) => x
val gid = <T>(x: T): T => x
val num: (Int32) => Int32 = id
val text: (String) => String = id
val any: (Int32) => AnyVal = id
val h: { "f": (Int32) => Int32, "g": (String) => String } = { "f": id, "g": id }
val ns: (Int32) => String = one
val gn: (Int32) => Int32 = gid
val gs: (String) => String = gid
val run = (g: (Int32) => Int32): Int32 => g(3)
val both = <T, U>(g: (T) => U, v: T): U => g(v)
val same = <T>(g: (T) => T, v: T): T => g(v)
val mk = (): (Int32) => (Int32) => Int32 => (a) => return (x) => x
print("${num(1)} ${text("t")} ${any(2)} ${h["f"](3)} ${h["g"]("z")} ${ns(0)} ${gn(4)} ${gs("s")}")
print("${run(other)} ${run(if true then ((x) => x) else ((x) => 2))} ${mk()(1)(5)}")
print("${both(id, 6)} ${both(id, "b")} ${same(id, 7)}")
"##,
        &["1 t 2 3 z a 4 s", "3 3 5", "6 b 7"],
    );
}

// A lambda pushed into a list of functions is reported as the argument at fault, as for a parameter.
#[test]
fn test_a_function_pushed_into_a_list_of_another_function_type_is_the_reported_argument() {
    for (call, argument) in [("hs.push(e => c = c + e)", 2), ("hs.set(0, e => c = c + e)", 3)] {
        let src = format!(
            r#"import {{ push, set }} from "std/array"
var c = 0
val hs: ((Int32) => Null)[] = []
{call}
"#
        );
        let (ok, out) = check_source(&src);
        let want = format!("Argument {argument} has type (Int32) => Int32, expected (Int32) => Null");
        assert!(!ok && out.contains(&want), "{call}\n{out}");
    }
}

#[test]
fn test_generic_type_is_usable_before_its_declaration() {
    for (src, printed) in [
        (r#"import { print } from "std/io"
type Holder = { "p": Pair<Int32> }
type Pair<T> = { "a": T, "b": T }
val h: Holder = { "p": { "a": 1, "b": 2 } }
print(h)
"#, r#"{"p": {"a": 1, "b": 2}}"#),
        (r#"import { print } from "std/io"
type H = { "p": Outer<Int32> }
type Outer<T> = { "o": Inner<T>, "n": Name }
type Inner<T> = { "i": T }
type Name = String
val h: H = { "p": { "o": { "i": 1 }, "n": "x" } }
print(h)
"#, r#"{"p": {"o": {"i": 1}, "n": "x"}}"#),
        (r#"import { print } from "std/io"
type N = { "y": G<Int32> | Null, "k": Int32 }
type G<T> = { "x": N | Null, "t": T }
val n: N = { "y": { "x": null, "t": 1 }, "k": 2 }
print(n)
"#, r#"{"y": {"x": null, "t": 1}, "k": 2}"#),
    ] {
        assert_eq!(run(src), vec![printed]);
    }
}

#[test]
fn test_generic_type_referring_to_itself_is_refused_by_name() {
    for (src, name) in [
        (r#"import { print } from "std/io"
type Node<T> = { "v": T, "next": Node<T> | Null }
val f = (n: Node<Int32>): Null => print(n)
print(1)
"#, "Node"),
        (r#"import { print } from "std/io"
type H = { "p": A<Int32> | Null }
type A<T> = { "b": B<T> | Null }
type B<T> = { "a": A<T> | Null }
print(1)
"#, "A"),
        (r#"import { print } from "std/io"
type Node<T> = { "v": T, "next": Node<T[]> | Null }
print(1)
"#, "Node"),
        (r#"import { print } from "std/io"
type Node<T> = T | { "kids": Node<T>[] }
print(1)
"#, "Node"),
    ] {
        let (ok, output) = check_source(src);
        assert!(!ok && output.contains(&format!("a generic type can't refer to itself, and '{name}' does")), "{output}");
        assert!(!output.contains("type argument"), "{output}");
    }
}

/// Every literal that fits `UInt64` or `Int64` has its value, in each radix and position.
#[test]
fn test_wide_integer_literals_keep_their_values() {
    let source = r#"import { print } from "std/io"

val a: UInt64 = 0x8000000000000000
print(a)
print(0x8000000000000000u64)
print(0xffffffffffffffffu64)
print(0o1777777777777777777777)
print(0b1111111111111111111111111111111111111111111111111111111111111111u64)
print("${18446744073709551615u64} ${0xffff_ffff_ffff_fffe}")
print(-0x8000000000000000)
print(-0b1000000000000000000000000000000000000000000000000000000000000000)
print(-9223372036854775808i64)
print("${-128i8} ${0xffu8} ${0x7fi8} ${-0u8}")
val m: { UInt64: Int32 } = { 18446744073709551615: 1, 0xfffffffffffffffe: 2 }
print(m)
val byDefault = (x: UInt64 = 0xffffffffffffffff) => x
print(byDefault())
val twice = (x: Number) => x + x
print(twice(0x8000000000000001u64))
print(match a
  is 0x8000000000000000 => "matched"
  else => "missed"
)
"#;
    let expected = vec![
        "9223372036854775808",
        "9223372036854775808",
        "18446744073709551615",
        "18446744073709551615",
        "18446744073709551615",
        "18446744073709551615 18446744073709551614",
        "-9223372036854775808",
        "-9223372036854775808",
        "-9223372036854775808",
        "-128 255 127 0",
        "{\"18446744073709551615\": 1, \"18446744073709551614\": 2}",
        "18446744073709551615",
        "2",
        "matched",
    ];
    assert_eq!(run(source), expected);
    assert_eq!(run_no_opt(source), expected);
}

/// A negated `u64` literal is the `UInt64` with those bits, folded into the literal or not.
#[test]
fn test_negated_u64_literals_wrap() {
    let source = r#"import { print } from "std/io"

print(-5u64)
print("${-5u64} ${-5000000000u64} ${-0x5u64}")
print(- 5u64)
print(-5000000000u64)
print(-4658895280553007687u64)
print(-9223372036854775808u64)
print(-0x8000000000000000u64)
val a: UInt64 = -5u64
print(a + 1u64)
val f = (x: UInt64) => x
print(f(-5u64))
print(match a
  is -5u64 => "matched"
  else => "missed"
)
"#;
    let expected = vec![
        "18446744073709551611",
        "18446744073709551611 18446744068709551616 18446744073709551611",
        "18446744073709551611",
        "18446744068709551616",
        "13787848793156543929",
        "9223372036854775808",
        "9223372036854775808",
        "18446744073709551612",
        "18446744073709551611",
        "matched",
    ];
    assert_eq!(run(source), expected);
    assert_eq!(run_no_opt(source), expected);
}

/// A literal with no value of its type is an error that names it.
#[test]
fn test_literals_out_of_range_are_compile_errors() {
    let large = "is too large: the largest integer is 18446744073709551615";
    for (source, message) in [
        ("val a = 99999999999999999999", format!("integer literal 99999999999999999999 {large}")),
        ("val a = -99999999999999999999", format!("integer literal 99999999999999999999 {large}")),
        ("val a = 0x10000000000000000", format!("integer literal 0x10000000000000000 {large}")),
        ("val a = 18446744073709551616u64", large.to_string()),
        ("val a = \"${0o2000000000000000000000}\"", large.to_string()),
        ("type A = 99999999999999999999", large.to_string()),
        ("val v = 1\nval a = match v\n  is 99999999999999999999 => 1\n  else => 2", large.to_string()),
        ("val a = 0x", "integer literal 0x has no digits".to_string()),
        ("val a = 0x100u8", "literal 0x100u8 is out of range for type UInt8 (0 to 255)".to_string()),
        ("val a = 0x80i8", "literal 0x80i8 is out of range for type Int8 (-128 to 127)".to_string()),
        ("val a = -129i8", "literal -129i8 is out of range for type Int8".to_string()),
        ("val a = -1u8", "literal -1u8 is out of range for type UInt8".to_string()),
        ("val a: UInt64 = -5", "cannot be a UInt64".to_string()),
        ("val a = -0x8000000000000001u64", "literal -0x8000000000000001u64 is out of range for type UInt64".to_string()),
        ("val a = 0xffffffffffffffffu32", "out of range for type UInt32".to_string()),
        ("val a = 18446744073709551615i64", "out of range for type Int64".to_string()),
        ("val a = -0x8000000000000001", "literal -0x8000000000000001 is out of range for type Int64".to_string()),
        ("val a: Int64 = 18446744073709551615", "literal 18446744073709551615 is out of range for type Int64".to_string()),
        (
            "val f = (x: Int64) => x\nval a = f(0xffffffffffffffff)",
            "literal 18446744073709551615 is out of range for type Int64".to_string(),
        ),
        ("val a: UInt8 = 300", "literal 300 is out of range for type UInt8 (0 to 255)".to_string()),
        ("val a = 1e999", "float literal 1e999 is too large for type Float64".to_string()),
        ("val a = -1e999", "is too large for type Float64".to_string()),
        ("val a = 1e39f32", "float literal 1e39f32 is too large for type Float32".to_string()),
        ("val a: Float32 = 1e39", "is too large for type Float32".to_string()),
        ("val f = (x: Float32) => x\nval a = f(1e39)", "is too large for type Float32".to_string()),
    ] {
        let err = run_expect_err(&format!("{source}\n"));
        assert!(err.contains(&message), "{source}: {err}");
    }
}

/// `lin fmt` writes each number as the source did.
#[test]
fn test_fmt_keeps_number_literals_as_written() {
    let source = "val a = 1_000_000\nval b = 0x0000_00FF\nval c = 0xFFFF_FFFF_FFFF_FFFFu64\n\
                  val d = 18_446_744_073_709_551_615\nval e = -0x8000000000000000\nval g = 1e10\n\
                  val h = 2.50\n\ntype T = 0xff | 1_000 | -5\n";
    let dir = TempDirGuard::new("fmt_numbers");
    let file = dir.0.join("numbers.lin");
    std::fs::write(&file, source).unwrap();
    let out = lin_cmd().arg("fmt").arg(&file).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), source);
}

#[test]
fn test_a_keyword_where_a_declaration_needs_a_name_is_named_as_one() {
    for (src, word) in [
        ("val when = 1\n", "when"),
        ("var is = 2\n", "is"),
        ("export val as = 1\n", "as"),
        ("val null = 1\n", "null"),
        ("val f = [1].map(when => 1)\n", "when"),
        ("val match = (x: Int32) => x\n", "match"),
        ("val { when } = { \"when\": 1 }\n", "when"),
    ] {
        let (ok, output) = check_source(src);
        assert!(!ok && output.contains(&format!("`{word}` is a keyword and cannot be used as a name")), "{src}{output}");
    }
}

#[test]
fn test_a_keyword_a_pattern_would_bind_is_accepted_with_a_warning() {
    for (src, word) in [
        ("val f = (when: Int32) => 1\n", "when"),
        ("val f = (type: Int32): Int32 => 1\n", "type"),
        ("val f = (a: Int32, has: Int32) => a\n", "has"),
        ("val { \"a\": else } = { \"a\": 1 }\n", "else"),
        ("val [is, b] = [1, 2]\n", "is"),
        ("val f = (x: Int32) =>\n  match x\n    is then => 1\n", "then"),
    ] {
        let (ok, output) = check_source(src);
        assert!(ok && output.contains(&format!("`{word}` is a keyword, so nothing is bound to it")), "{src}{output}");
    }
    let out = run(
        r#"import { print } from "std/io"
import { map } from "std/iter"
print("${[4, 5].map((type, i) => i)}")
"#,
    );
    assert_eq!(out, ["[0, 1]"]);
}

#[test]
fn test_a_use_of_an_ignored_keyword_says_it_is_one() {
    let (ok, output) = check_source("val f = (type: Int32): Int32 => type\n");
    assert!(!ok && output.contains("`type` is a keyword and cannot be used as a name"), "{output}");
    assert!(!output.contains("unexpected token"), "{output}");
}

#[test]
fn test_to_int64_of_another_number_type_says_what_to_do_instead() {
    let (ok, output) = check_source(
        r#"import { toInt64 } from "std/number"
val a: Int32 = 1
val x = toInt64(a)
val f: Float64 = 2.5
val y = toInt64(f)
"#,
    );
    assert!(!ok && output.contains("No call is needed here") && output.contains("`toInt32` from `std/number`"), "{output}");
    assert!(!output.contains("expected UInt64"), "{output}");
}

#[test]
fn test_to_float64_of_a_wider_number_says_no_cast_is_needed() {
    for ty in ["Int64", "UInt32", "UInt64", "Float32", "Float64"] {
        let (ok, err) = check_source(&format!(
            "import {{ toFloat64 }} from \"std/number\"\nval f = (v: {ty}): Float64 => toFloat64(v)\n"
        ));
        assert!(!ok && err.contains(&format!("No call is needed here: this `{ty}` can be used as a `Float64` as it is")), "{ty}: {err}");
        assert!(check_source(&format!("val f = (v: {ty}): Float64 => v\n")).0, "{ty}");
    }
}

#[test]
fn test_coalesce_on_an_entry_of_an_untyped_empty_object_asks_for_its_type() {
    let message = "cannot infer the value type of the empty `{}` this reads from";
    let (ok, err) = check_source("val all = { \"n\": 0, \"counts\": {} }\nval x = all[\"counts\"][\"a\"] ?? 0\n");
    assert!(!ok && err.contains(message), "{err}");
    assert!(check_source(
        "val counts: { String: Int32 } = {}\nval all = { \"n\": 0, \"counts\": counts }\nval x = all[\"counts\"][\"a\"] ?? 0\n"
    )
    .0);
    assert!(check_source(
        "type T = { \"counts\": { String: Int32 } }\nval all: T = { \"counts\": {} }\nval x = all[\"counts\"][\"a\"] ?? 0\n"
    )
    .0);
    let (_, other) = check_source("val x = 1 ?? 2\n");
    assert!(!other.contains(message), "{other}");
}

#[test]
fn test_a_keyword_warning_reaches_out_of_string_interpolation_once() {
    let src = "import { map } from \"std/iter\"\nimport { print } from \"std/io\"\nprint(\"${[4].map((type, i) => i)} and ${\"${[5].map((when, i) => i)}\"}\")\n";
    let (ok, output) = check_source(src);
    assert!(ok, "{output}");
    for word in ["type", "when"] {
        assert!(output.contains(&format!("`{word}` is a keyword, so nothing is bound to it")), "{output}");
    }
    assert_eq!(output.matches("Warning:").count(), 2, "{output}");
}

// The result a call's expected type fixes reaches the body of the callback that produces it, so
// arithmetic in the literals it builds is computed at the width they are stored at.
#[test]
fn test_a_callback_building_a_literal_widens_to_the_expected_result() {
    let out = run(
        r#"import { print } from "std/io"
import { range, map, filter, flatMap, reduce } from "std/iter"
type S = { "d": Int64 }
type N = { "s": S, "l": Int64[], "m": { String: Int64 }, "t": [Int64, String] }
type H = { "xs": S[] }
val big = 1000000000
val total = (ss: S[]): Int64 => ss.reduce(0i64, (a, s) => a + s["d"])
val ap = (f: (Int32) => S): S => f(3)
val gen = <T>(f: (Int32) => T): T => f(3)

val sum: S[] = range(3, 4).map(i => { "d": 19000i64 + i * big })
print(sum)
val f = (): S[] => range(3, 4).map(i => { "d": i * big })
print(f())
val chain: S[] = range(3, 4).filter(i => i > 0).map(i => { "d": i * big })
print(chain)
val flat: S[] = range(3, 4).flatMap(i => [{ "d": i * big }, { "d": i }])
print(flat)
val folded: S = range(3, 4).reduce({ "d": 0i64 }, (acc, i) => { "d": acc["d"] + i * big })
print(folded)
val made: S = gen(i => { "d": i * big })
print(made)
print(total(range(3, 4).map(i => { "d": i * big })))
val held: H = { "xs": range(3, 4).map(i => { "d": i * big }) }
print(held)
print(ap(i => { "d": i * big }))
val parts: N[] = range(3, 4).map(i => { "s": { "d": i * big }, "l": [i * big, i], "m": { "a": i * big }, "t": [i * big, "x"] })
print(parts)
val nested: S[][] = range(3, 4).map(j => range(3, 4).map(i => { "d": i * big + j }))
print(nested)
val inside: H[] = range(3, 4).map(j => { "xs": range(3, 4).map(i => { "d": i * big }) })
print(inside)
val early: S[] = range(2, 4).map(i =>
  if i > 2 then
    return { "d": i * big }
  return { "d": i * big + 1 })
print(early)
val branch: S[] = range(3, 4).map(i => if i > 1 then { "d": i * big } else { "d": 0 })
print(branch)
val arm: S[] = range(3, 4).map(i => match i
  is 0 => { "d": 0 }
  else => { "d": i * big })
print(arm)
val spread: S[] = range(3, 4).map(i => { ...{ "d": 1i64 }, "d": i * big })
print(spread)
val extra: S[] = range(3, 4).map(i => { "d": i * big, "e": i })
print(extra)
val free = range(3, 4).map(i => { "d": i * big })
print(free)
"#,
    );
    assert_eq!(out, [
        r#"[{"d": 3000019000}]"#,
        r#"[{"d": 3000000000}]"#,
        r#"[{"d": 3000000000}]"#,
        r#"[{"d": 3000000000}, {"d": 3}]"#,
        r#"{"d": 3000000000}"#,
        r#"{"d": 3000000000}"#,
        "3000000000",
        r#"{"xs": [{"d": 3000000000}]}"#,
        r#"{"d": 3000000000}"#,
        r#"[{"s": {"d": 3000000000}, "l": [3000000000, 3], "m": {"a": 3000000000}, "t": [3000000000, "x"]}]"#,
        r#"[[{"d": 3000000003}]]"#,
        r#"[{"xs": [{"d": 3000000000}]}]"#,
        r#"[{"d": 2000000001}, {"d": 3000000000}]"#,
        r#"[{"d": 3000000000}]"#,
        r#"[{"d": 3000000000}]"#,
        r#"[{"d": 3000000000}]"#,
        r#"[{"d": 3000000000}]"#,
        r#"[{"d": -1294967296}]"#,
    ]);
}

// A callback whose result already fits the expected type, or cannot, keeps the value it built.
#[test]
fn test_a_callback_result_that_fits_is_not_rebuilt() {
    let out = run(
        r#"import { print } from "std/io"
import { range, map } from "std/iter"
import { keys } from "std/object"
type S = { "d": Int64 }
type F = { "d": Float64 }
val src = [{ "d": 1i64, "e": 5 }]
val same: S[] = src.map(x => x)
src[0]["d"] = 7i64
print(same)
print(keys(same[0]))
val wider: S[] = range(0, 1).map(i => { "d": 1i64, "e": 2 })
print(keys(wider[0]))
val some: (S | Null)[] = range(0, 2).map(i => if i > 0 then { "d": i } else null)
print(some)
val asFloat: F[] = range(3, 4).map(i => { "d": i })
print(asFloat)
"#,
    );
    assert_eq!(out, [r#"[{"d": 1}]"#, r#"["d"]"#, r#"["d"]"#, r#"[null, {"d": 1}]"#, r#"[{"d": 3.0}]"#]);
}

#[test]
fn test_nested_callbacks_that_cannot_meet_the_expected_result_are_checked_once() {
    let body = (0..30).fold(r#"{ "d": "x" }"#.to_string(), |body, i| format!("range(0, 1).map(i{i} => {body})"));
    let src = format!("import {{ range, map }} from \"std/iter\"\ntype S = {{ \"d\": Int64 }}\nval x: S{} = {body}\n", "[]".repeat(30));
    let (ok, output) = check_source(&src);
    assert!(!ok && output.contains("Expected type"), "{output}");
}

// Literal types in the result a callback's caller fixes reach the literals the callback builds.
#[test]
fn test_a_callback_building_a_literal_takes_the_literal_types_of_the_expected_result() {
    let out = run(
        r#"import { print } from "std/io"
import { range, map, flatMap, reduce, findMap, tryMap } from "std/iter"
import { sortBy } from "std/array"
type St = { "kind": "idle" } | { "kind": "busy", "n": Int32 }
type Conn = { "id": Int32, "state": St }
type Item = { "tag": "a" | "b", "c": 1 | 2 }
val mine = <T, U>(xs: T[], f: (T) => U): U[] => xs.map(x => f(x))
val wrap = <T>(x: T) => { "id": 1, "state": x }
val show = (cs: Conn[]) => print(cs)
val mk = (): Conn[] => range(3, 4).map(i => { "id": i, "state": { "kind": "idle" } })

show(range(3, 4).map(i => { "id": i, "state": { "kind": "idle" } }))
print(mk())
val field: { "cs": Conn[] } = { "cs": range(3, 4).map(i => i + 1).map(i => { "id": i, "state": { "kind": "idle" } }) }
print(field)
val deep: { "xs": Item[], "m": { String: St }, "t": [Int32, "a" | "b"] }[] = range(3, 4).map(i => { "xs": [{ "tag": "b", "c": 2 }], "m": { "k": { "kind": "idle" } }, "t": [i, "a"] })
print(deep)
val orNull: (Conn | Null)[] = range(3, 5).map(i => if i == 3 then null else { "id": i, "state": { "kind": "idle" } })
print(orNull)
val orError: (Conn | Error)[] = range(3, 5).map(i => if i == 3 then { "type": "error", "message": "x" } else { "id": i, "state": { "kind": "idle" } })
print(orError)
val returned: Conn[] = range(3, 5).map(i =>
  if i == 3 then return { "id": i, "state": { "kind": "idle" } }
  return { "id": i, "state": { "kind": "busy", "n": i } }
)
print(returned)
val called: Conn[] = range(3, 4).map(i => wrap({ "kind": "idle" }))
print(called)
val flat: Conn[] = range(3, 4).flatMap(i => [{ "id": i, "state": { "kind": "idle" } }])
print(flat)
val folded: Conn = range(3, 4).reduce({ "id": 0, "state": { "kind": "idle" } }, (acc, i) => { "id": i, "state": { "kind": "idle" } })
print(folded)
val found: Conn | Null = range(3, 4).findMap(i => { "id": i, "state": { "kind": "idle" } })
print(found)
val tried: Conn[] | Error = [3].tryMap(i => { "id": i, "state": { "kind": "idle" } })
print(tried)
val own: Conn[] = [3].mine(i => { "id": i, "state": { "kind": "idle" } })
print(own)
val sorted: Item[] = range(3, 4).map(i => { "tag": "a", "c": 1 }).sortBy(x => x["c"])
print(sorted)
val extra: Item[] = range(3, 4).map(i => { "tag": "a", "c": 1, "more": i })
print(extra)
"#,
    );
    let idle = |id: i32| format!(r#"{{"id": {id}, "state": {{"kind": "idle"}}}}"#);
    assert_eq!(out, [
        format!("[{}]", idle(3)),
        format!("[{}]", idle(3)),
        format!(r#"{{"cs": [{}]}}"#, idle(4)),
        r#"[{"xs": [{"tag": "b", "c": 2}], "m": {"k": {"kind": "idle"}}, "t": [3, "a"]}]"#.to_string(),
        format!("[null, {}]", idle(4)),
        format!(r#"[{{"type": "error", "message": "x"}}, {}]"#, idle(4)),
        format!(r#"[{}, {{"id": 4, "state": {{"kind": "busy", "n": 4}}}}]"#, idle(3)),
        format!("[{}]", idle(1)),
        format!("[{}]", idle(3)),
        idle(3),
        idle(3),
        format!("[{}]", idle(3)),
        format!("[{}]", idle(3)),
        r#"[{"tag": "a", "c": 1}]"#.to_string(),
        r#"[{"tag": "a", "c": 1}]"#.to_string(),
    ]);
}

#[test]
fn test_a_callback_result_no_literal_type_takes_is_still_refused() {
    for body in [r#"{ "tag": "z" }"#, r#"
  val t = "a"
  return { "tag": t }
"#] {
        let src = format!(
            "import {{ range, map }} from \"std/iter\"\ntype I = {{ \"tag\": \"a\" | \"b\" }}\nval x: I[] = range(0, 1).map(i => {body})\n"
        );
        let (ok, output) = check_source(&src);
        assert!(!ok && output.contains(r#"got { "tag": String }[]"#), "{output}");
    }
}

#[test]
fn test_nested_callbacks_that_cannot_meet_a_literal_type_are_checked_once() {
    let body = (0..30).fold(r#"{ "tag": "z" }"#.to_string(), |body, i| format!("range(0, 1).map(i{i} => {body})"));
    let src = format!("import {{ range, map }} from \"std/iter\"\ntype I = {{ \"tag\": \"a\" }}\nval x: I{} = {body}\n", "[]".repeat(30));
    let (ok, output) = check_source(&src);
    assert!(!ok && output.contains("Expected type"), "{output}");
}

// Where the result type is written, the same widening applies as where the caller fixes it.
#[test]
fn test_a_written_result_type_widens_the_numbers_in_a_literal() {
    let out = run(
        r#"import { print } from "std/io"
import { range, map } from "std/iter"
type S = { "d": Int64 }
type U = { "d": Int64 | Null }
type T = { "d": Int64 | String }
val big = 1000000000
val i: Int32 = 3
val a: S = { "d": if i > 1 then i * big else 0 }
print(a)
val b: Int64 = if i > 1 then i * big else 0
print(b)
val c = range(3, 4).map((q): Int64[] => [if q > 1 then q * big else 0, 1])
print(c)
val d = range(3, 4).map((q): S => { "d": match q
  is 3 => q * big
  else => 1 })
print(d)
val e: U = { "d": 19000i64 + i * big }
print(e)
val f: { String: Int64 | Null } = { "a": -(i * big), "b": 1 }
print(f)
val g: T = { "d": i * big }
print(g)
val h = range(3, 4).map((q): S | Null => if q > 2 then { "d": q * big } else null)
print(h)
val j: S | Null = if i > 2 then { "d": i * big } else null
print(j)
var v: Int64 = 0
v = if i > 1 then i * big else 0
print(v)
var k: U = { "d": 0 }
k["d"] = i * big
print(k)
val l: (Int64 | String)[][] = range(3, 4).map(q => [q * big, 1])
print(l)
val m: (Int64 | Null)[] = range(3, 4).map(q => q * big)
print(m)
"#,
    );
    assert_eq!(out, [
        r#"{"d": 3000000000}"#,
        "3000000000",
        "[[3000000000, 1]]",
        r#"[{"d": 3000000000}]"#,
        r#"{"d": 3000019000}"#,
        r#"{"a": -3000000000, "b": 1}"#,
        r#"{"d": 3000000000}"#,
        r#"[{"d": 3000000000}]"#,
        r#"{"d": 3000000000}"#,
        "3000000000",
        r#"{"d": 3000000000}"#,
        "[[3000000000, 1]]",
        "[3000000000]",
    ]);
}

// Shapes on which typing a lambda towards its expected result must not be tried, or must end.
#[test]
fn test_a_recursive_expected_result_ends_and_a_hidden_record_is_left_alone() {
    let out = run(
        r#"import { print } from "std/io"
import { range, map, for } from "std/iter"
import { length } from "std/array"
type N = { "s": String, "ks": (N | Null)[] }
val ln = (s: String): N => { "s": s, "ks": [] }
range(0, 1).for(i =>
  val m: N = { "s": "m", "ks": range(0, 4).map(j => if j == 1 then null else ln("m${j}")) }
  return print(length(m["ks"]))
)
type Tree = { "l": Tree | Null, "v": Int32 }
val leaf: Tree = { "l": null, "v": 1 }
val trees: Tree[] = range(0, 1).map(i => { "l": leaf, "v": i })
print(trees)
val mk = (o: { "b": Int32 }) =>
  var g = () => [o]
  return g
val mk2 = (o: { "b": Int32 }) => () => () => [o]
val mk3 = (o: { "b": Int32 }) =>
  var g = () => [{ "b": 0 }]
  g = () => [o]
  return g
print(mk3({ "b": 3, "a": "s" })()[0]["b"])
print(mk({ "b": 1, "a": "s" })()[0]["b"])
print(mk2({ "b": 2, "a": "s" })()()[0]["b"])
"#,
    );
    assert_eq!(out, ["4", r#"[{"l": {"l": null, "v": 1}, "v": 0}]"#, "3", "1", "2"]);
}

// A suffixed literal keeps its type, so one too wide for its slot is still refused.
#[test]
fn test_a_suffixed_literal_is_not_narrowed_by_the_annotation() {
    for source in ["val x: Int32 = 5i64\n", "val x: { \"d\": Int32 } = { \"d\": 5i64 }\n", "val x: { \"d\": Int32 } | Null = if true then { \"d\": 5i64 } else null\n"] {
        assert!(!check_source(source).0, "{}", source);
    }
}

// A callback's literal keeps a written suffix too: it takes a slot only by widening into it.
#[test]
fn test_a_suffixed_literal_in_a_callback_is_checked_as_under_an_annotation() {
    for (slot, literal) in [("Float32", "1.5f64"), ("Int8", "5i32"), ("UInt8", "5i32"), ("Int16", "-5i32"), ("Int8", "5u8"), ("UInt8", "300i32")] {
        for source in [
            format!("type C = {{ \"id\": {slot} }}\nval x: C = {{ \"id\": {literal} }}\n"),
            format!("import {{ map }} from \"std/iter\"\ntype C = {{ \"id\": {slot} }}\nval x: C[] = [1].map(i => {{ \"id\": {literal} }})\n"),
            format!("import {{ map }} from \"std/iter\"\nval x: {slot}[][] = [1].map(i => [{literal}])\n"),
        ] {
            assert!(!check_source(&source).0, "{source}");
        }
    }
    let out = run(
        r#"import { print } from "std/io"
import { map } from "std/iter"
type C = { "a": Float32, "b": Int64, "c": Int16 }
val x: C[] = [1].map(i => { "a": 1.5, "b": 5i32, "c": 5u8 })
print(x)
"#,
    );
    assert_eq!(out, [r#"[{"a": 1.5, "b": 5, "c": 5}]"#]);
}

// Typing a returned value a second time must not throw it away, whatever else the union holds.
#[test]
fn test_a_value_returned_from_a_callback_is_kept_under_any_union() {
    let program = |other: &str, early: &str| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, findMap }} from "std/iter"
type C = {{ "id": Int8 }}
val x: C | {other} = range(0, 3).findMap(i =>
  val k = i + 1000
  {early}
  return {{ "id": k }}
)
print(x)
"#
        )
    };
    for early in ["", r#"if i > 5 then return { "id": 1 }"#] {
        assert_eq!(run(&program("AnyVal | Null", early)), [r#"{"id": 1000}"#], "{early}");
        for other in ["Null", "Error", "String"] {
            let (ok, output) = check_source(&program(other, early));
            assert!(!ok && output.contains("Expected type"), "{other} {early}: {output}");
        }
    }
}

// A union with one member for each case a call produces fixes the literals as that member would.
#[test]
fn test_a_union_with_one_list_member_fixes_the_literal_types_of_a_callback() {
    let out = run(
        r#"import { print } from "std/io"
import { range, map, tryMap } from "std/iter"
type Item = { "id": Int32, "tag": "a" | "b" }
val a: Item[] | Null = range(0, 1).map(i => { "id": i, "tag": "a" })
val b: Item[] | String = range(0, 1).map(i => { "id": i, "tag": "a" })
val c: Item[] | Error = range(0, 1).map(i => { "id": i, "tag": "a" })
val d: Item[] | Error | Null = [0].tryMap(i => { "id": i, "tag": "a" })
val f = (): Item[] | Null => range(0, 1).map(i => { "id": i, "tag": "b" })
print(a)
print(b)
print(c)
print(d)
print(f())
"#,
    );
    let item = r#"[{"id": 0, "tag": "a"}]"#;
    assert_eq!(out, [item, item, item, item, r#"[{"id": 0, "tag": "b"}]"#]);
}

#[test]
fn test_declared_return_reaches_a_one_expression_body() {
    let out = run(r#"import { print } from "std/io"
import { reduce, map } from "std/iter"

val one = (): Int32[] => [1, 2].reduce([], (acc, x) => [...acc, x])
val indented = (): Int32[] =>
  [1, 2].reduce([], (acc, x) => [...acc, x])
val paren = (): Int32[] => ([1].reduce([], (acc, x) => [...acc, x]))
val branch = (on: Boolean): Int32[] => if on then [3].reduce([], (acc, x) => [...acc, x]) else []
val arm = (n: Int32): Int32[] => match n
  is 1 => [4].reduce([], (acc, x) => [...acc, x])
  else => [5].reduce([], (acc, x) => [...acc, x])
val nested = (): Int32[][] => [6].map(i => [i].reduce([], (acc, x) => [...acc, x]))
export val exported = (): Int32[] => [7].reduce([], (acc, x) => [...acc, x])
val id = <T>(x: T): T => x
val through = (): Int32[] => id([8].reduce([], (acc, x) => [...acc, x]))

print(one())
print(indented())
print(paren())
print(branch(true))
print(branch(false))
print(arm(1))
print(arm(2))
print(nested())
print(exported())
print(through())
"#);
    assert_eq!(out, ["[1, 2]", "[1, 2]", "[1]", "[3]", "[]", "[4]", "[5]", "[[6]]", "[7]", "[8]"]);
}

#[track_caller]
fn refused_with(source: &str, expected: &[&str]) {
    let (ok, output) = check_source(source);
    assert!(!ok, "accepted: {source}");
    for text in expected {
        assert!(output.contains(text), "missing {text:?} in:\n{output}");
    }
}

#[test]
fn test_nullable_fold_start_field_is_advised_as_nullable() {
    refused_with(
        r#"import { reduce } from "std/iter"
val h = [3, 1].reduce({ "max": null, "n": 0 }, (acc, x) => { "max": x, "n": acc["n"] + 1 })
"#,
        &[r#"val start: { "max": Int32 | Null, "n": Int32 } = { "max": null, "n": 0 }"#],
    );
}

#[test]
fn test_values_that_are_not_types_are_named() {
    refused_with("type T = { \"ok\": true }\n", &["`true` is not a type", "literal types"]);
    refused_with("type T = Int32 | null\n", &["its type is written `Null`"]);
    refused_with("type T = 1.5\n", &["`1.5` is not a type"]);
}

#[test]
fn test_widened_text_is_advised_an_annotation() {
    let decls = r#"import { reduce, for } from "std/iter"
type Msg = { "type": "ping" | "pong" }
type S = { "mode": "on" | "off" }
val show = (m: Msg): Int32 => 1
val dx = (d: "e" | "w"): Int32 => 1
val step = (s: S, x: Int32): S => s
"#;
    refused_with(
        &format!("{decls}val m = {{ \"type\": \"ping\" }}\nval r = show(m)\n"),
        &[r#"write `val m: Msg = { "type": "ping" }`"#],
    );
    refused_with(
        &format!("{decls}[\"e\", \"w\"].for(d => dx(d))\n"),
        &[r#"val items: ("e" | "w")[] = ["e", "w"]"#],
    );
    refused_with(
        &format!("{decls}val u = [1].reduce({{ \"mode\": \"off\" }}, (s, x) => step(s, x))\n"),
        &[r#"val start: S = { "mode": "off" }"#],
    );
    let (ok, output) = check_source(&format!(
        "{decls}val m: Msg = {{ \"type\": \"ping\" }}\nval r = show(m)\nval items: (\"e\" | \"w\")[] = [\"e\", \"w\"]\n\
         items.for(d => dx(d))\nval start: S = {{ \"mode\": \"off\" }}\nval u = [1].reduce(start, (s, x) => step(s, x))\n"
    ));
    assert!(ok, "{output}");
}

#[test]
fn test_untyped_fold_start_is_asked_for_a_type() {
    refused_with(
        "import { reduce } from \"std/iter\"\nval a = [1, 2].reduce([], (acc, x) => [...acc, x])\n",
        &["the `[]` that `reduce` starts from needs a type", "val start: Int32[] = []"],
    );
    refused_with(
        "import { reduce } from \"std/iter\"\nval b = [1, 2].reduce({}, (acc, x) => { ...acc, [\"a\"]: x })\n",
        &["the `{}` that `reduce` starts from needs a type", "val start: { String: Int32 } = {}"],
    );
}

#[test]
fn test_defaulted_parameter_passed_to_map_is_told_of_the_index() {
    refused_with(
        "import { map } from \"std/iter\"\nval label = (n: Int32, prefix: String = \"#\"): String => prefix\nval c = [1, 2].map(label)\n",
        &["passes the index as the second argument", "`x => label(x)`"],
    );
}

#[test]
fn test_bare_lambda_as_a_field_is_reported_once() {
    let (ok, output) = check_source("val rec = { \"run\": x => x * 2, \"n\": 1 }\n");
    assert!(!ok);
    assert!(output.contains("`(x) => ...`"), "{output}");
    assert_eq!(output.matches("Error").count(), 1, "{output}");
}

fn build_of(files: &[(&str, &str)]) -> (bool, String) {
    let proj = TempProject::new("generic_import", files);
    let out = lin_cmd().args(["build", &proj.path("main.lin"), "-o", &proj.path("bin")]).output().unwrap();
    let mut text = String::from_utf8_lossy(&out.stderr).into_owned();
    // ariadne colours each character of the source it quotes
    while let Some(start) = text.find('\x1b') {
        let end = start + text[start..].find('m').unwrap();
        text.replace_range(start..=end, "");
    }
    (out.status.success(), text)
}

const NUMBER_GROW: &str = r#"import { push } from "std/array"

val grow = (values: Number[]): Null =>
  val item: Int32 = 7
  values.push(item)

export val growBytes = (values: UInt8[]): Null => grow(values)
"#;

#[test]
fn test_a_body_an_imported_module_instantiates_is_checked_at_that_type() {
    let main = r#"import { arrayAllocateFilled } from "std/array"
import { growBytes } from "./grow"

val bytes: UInt8[] = arrayAllocateFilled(1, 0u8)
growBytes(bytes)
"#;
    let (ok, output) = build_of(&[("main.lin", main), ("grow.lin", NUMBER_GROW)]);
    assert!(!ok, "a push onto a widened copy was built");
    for text in ["instantiates `grow` with type arguments [UInt8]", "expected Int32[]", "grow.lin:7:", "values.push(item)"] {
        assert!(output.contains(text), "missing {text:?} in:\n{output}");
    }
}

const NUMBER_PUT: &str = r#"import { toUInt16, toUInt8 } from "std/number"

val fit = (like: UInt8, v: Int32): UInt8 => toUInt8(v)
val fit = (like: UInt16, v: Int32): UInt16 => toUInt16(v)

export val put = (t: Number[], v: Int32): Null =>
  t[0] = fit(t[0], v)
"#;

#[test]
fn test_an_overload_of_the_wrong_width_is_refused_through_imports_at_the_caller_and_the_body() {
    let mid = r#"import { put } from "./m"

export val putShort = (t: UInt16[]): Null => put(t, 60000)
"#;
    let main = r#"import { arrayAllocateFilled } from "std/array"
import { putShort } from "./mid"

val b: UInt16[] = arrayAllocateFilled(1, 0u16)
putShort(b)
"#;
    let (ok, output) = build_of(&[("main.lin", main), ("mid.lin", mid), ("m.lin", NUMBER_PUT)]);
    assert!(!ok, "60000 was stored through the UInt8 overload");
    for text in ["argument 1 has type UInt16, expected UInt8", "mid.lin:3:", "m.lin:7:", "t[0] = fit(t[0], v)"] {
        assert!(output.contains(text), "missing {text:?} in:\n{output}");
    }

    let direct = r#"import { arrayAllocateFilled } from "std/array"
import { put } from "./m"

val b: UInt16[] = arrayAllocateFilled(1, 0u16)
put(b, 60000)
"#;
    let (ok, output) = build_of(&[("main.lin", direct), ("m.lin", NUMBER_PUT)]);
    assert!(!ok);
    for text in ["main.lin:5:", "m.lin:7:"] {
        assert!(output.contains(text), "missing {text:?} in:\n{output}");
    }
}

#[test]
fn test_an_imported_body_which_checks_at_its_types_still_builds() {
    let mid = r#"import { put } from "./m"

export val putByte = (t: UInt8[]): Null => put(t, 200)
"#;
    let main = r#"import { arrayAllocateFilled } from "std/array"
import { print } from "std/io"
import { putByte } from "./mid"

val a: UInt8[] = arrayAllocateFilled(1, 0u8)
putByte(a)
print("${a[0]}")
"#;
    let proj = TempProject::new("generic_import_ok", &[("main.lin", main), ("mid.lin", mid), ("m.lin", NUMBER_PUT)]);
    let out = lin_cmd().args(["run", &proj.path("main.lin")]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "200\n", "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn test_a_literal_stored_by_an_uninstantiated_imported_generic_builds() {
    let m = r#"export val first = (values: Number[], i: Int32): Null =>
  values[i] = 300

export val nested = (values: Number[][]): Null =>
  values[0][0] = -2

export val field = (slot: { "v": Number }): Null =>
  slot["v"] = 300

export val assigned = (values: Number[]): Number =>
  return values[0] = 3.5

export val w = (values: UInt16[]): Null => first(values, 1)
"#;
    let main = r#"import { print } from "std/io"
import { arrayAllocateFilled } from "std/array"
import { w, first } from "./m"

val a: UInt16[] = arrayAllocateFilled(2, 1u16)
w(a)
print(a)
val f = first
val b: Int32[] = [1, 2]
f(b, 0)
print(b)
"#;
    let proj = TempProject::new("generic_import_literal", &[("main.lin", main), ("m.lin", m)]);
    let out = lin_cmd().env("LIN_VERIFY_RC", "exact").args(["run", &proj.path("main.lin")]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "[1, 300]\n[300, 2]\n", "{}", String::from_utf8_lossy(&out.stderr));
}

const EITHER_HEAD: &str = r#"import { print } from "std/io"
import { length, push } from "std/array"
import { flatMap } from "std/iter"

type A = { "a": Int32 }
type B = { "b": Int32 }
type Either = A | B
type Held = { "v": Either[] }

val one = (n: Int32): A => { "a": n }
val others = (n: Int32): Either[] => [{ "b": n }]
"#;

#[test]
fn test_the_declared_list_type_reaches_a_literal_in_a_branch_beside_a_call() {
    let body = r#"
val inIf = (n: Int32): Either[] => if n == 0 then [one(n)] else others(n)
val inReturn = (n: Int32): Either[] | Null =>
  return if n == 0 then [one(n)] else others(n)
val inMatch = (n: Int32): Either[] =>
  match n
    is 0 => [one(n)]
    else => others(n)
val inChain = (n: Int32): Either[] =>
  if n == 0 then [one(n)] else if n == 1 then [] else others(n)
val inBlock = (n: Int32): Either[] =>
  if n == 0 then
    val m = n + 1
    [one(m)]
  else
    others(n)
val inField = (n: Int32): Held => { "v": if n == 0 then [one(n)] else others(n) }
val inMap = (n: Int32): { String: Either[] } =>
  match n
    is 0 => { "k": [one(n)] }
    else => { "k": others(n) }

val bound: Either[] = if true then [one(7)] else others(7)
var held: Either[] = []
held = if length(bound) > 0 then [one(8)] else others(8)

print(inIf(0))
print(inReturn(0))
print(inMatch(0))
print(inChain(1))
print(inBlock(0))
print(inField(0))
print(inMap(0))
print(bound)
print(held)
print([0, 1].flatMap((n): Either[] => if n == 0 then [one(n)] else others(n)))
val grown = inIf(0)
grown.push({ "b": 2 })
print(grown)
"#;
    let proj = TempProject::new("branch_literal", &[("main.lin", &format!("{EITHER_HEAD}{body}"))]);
    let out = lin_cmd().env("LIN_VERIFY_RC", "exact").args(["run", &proj.path("main.lin")]).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "[{\"a\": 0}]\n[{\"a\": 0}]\n[{\"a\": 0}]\n[]\n[{\"a\": 1}]\n{\"v\": [{\"a\": 0}]}\n{\"k\": [{\"a\": 0}]}\n[{\"a\": 7}]\n[{\"a\": 8}]\n[{\"a\": 0}, {\"b\": 1}]\n[{\"a\": 0}, {\"b\": 2}]\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn test_an_existing_list_in_a_branch_is_still_not_a_list_of_the_union() {
    for body in [
        "val f = (n: Int32, a: A[]): Either[] => if n == 0 then a else others(n)\n",
        "val f = (n: Int32, a: A[]): Either[] =>\n  match n\n    is 0 => a\n    else => others(n)\n",
        "val f = (n: Int32, a: A[]): Either[][] => if n == 0 then [a] else [others(n)]\n",
        "val f = (n: Int32, a: A[]): Either[] =>\n  if n == 0 then\n    val b = a\n    b\n  else\n    others(n)\n",
    ] {
        let (ok, msg) = check_source(&format!("{EITHER_HEAD}{body}"));
        assert!(!ok && msg.contains("Expected type"), "{body}: {msg}");
    }
}
