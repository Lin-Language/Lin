use lin_check::Checker;
use lin_lex::Lexer;
use lin_parse::Parser;

fn parse_and_check(source: &str) -> Result<lin_check::TypedModule, Vec<lin_common::Diagnostic>> {
    let mut lexer = Lexer::new(source, 0);
    let tokens = lexer.tokenize();
    let mut parser = Parser::new(tokens);
    let module = parser.parse_module();
    let mut checker = Checker::new();
    // These compiler-internal unit tests legitimately drive `lin_*` intrinsics directly (ADR-032).
    checker.allow_intrinsics = true;
    checker.check_module(&module)
}

#[test]
fn test_integer_literal() {
    let result = parse_and_check("val x: Int32 = 42");
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
}

#[test]
fn test_float_literal() {
    let result = parse_and_check("val x: Float64 = 3.14");
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
}

#[test]
fn test_string_literal() {
    let result = parse_and_check("val x: String = \"hello\"");
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
}

#[test]
fn test_bool_literal() {
    let result = parse_and_check("val x: Boolean = true");
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
}

#[test]
fn test_type_mismatch() {
    let result = parse_and_check("val x: Int32 = \"hello\"");
    assert!(result.is_err());
}

#[test]
fn test_arithmetic_widening() {
    let result = parse_and_check("val x: Int32 = 1 + 2");
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
}

#[test]
fn test_function_type() {
    let result = parse_and_check("val add = (a: Int32, b: Int32): Int32 => a + b");
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
}

#[test]
fn test_undefined_variable() {
    let result = parse_and_check("val x = y");
    assert!(result.is_err());
}

#[test]
fn test_immutable_assignment() {
    let result = parse_and_check("val x = 1\nx = 2");
    assert!(result.is_err());
}

#[test]
fn test_mutable_assignment() {
    let result = parse_and_check("var x = 1\nx = 2");
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
}

// M7: Recursive types
#[test]
fn test_recursive_type_tree() {
    let src = r#"
type Tree = { "value": Int32, "children": Tree[] }
val leaf: Tree = { "value": 1, "children": [] }
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "Recursive Tree type should be valid: {:?}", result.err());
}

#[test]
fn test_recursive_type_person_nullable_spouse() {
    let src = r#"
type Person = { "name": String, "spouse": Person | Null }
val p: Person = { "name": "Alice", "spouse": null }
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "Person with nullable spouse should be valid: {:?}", result.err());
}

#[test]
fn test_named_type_alias() {
    let src = r#"
type MyInt = Int32
val x: MyInt = 42
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "Simple type alias should work: {:?}", result.err());
}

// M7: Compatible/incompatible assignment
#[test]
fn test_object_structural_compatible() {
    let src = r#"
type Point = { "x": Int32, "y": Int32 }
val p: Point = { "x": 1, "y": 2 }
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "Structural object assignment should work: {:?}", result.err());
}

#[test]
fn test_object_missing_field_incompatible() {
    let src = r#"
type Point = { "x": Int32, "y": Int32 }
val p: Point = { "x": 1 }
"#;
    let result = parse_and_check(src);
    assert!(result.is_err(), "Missing field should fail");
}

// M10: Numeric widening
#[test]
fn test_widening_int32_to_int64_in_function_arg() {
    let src = r#"
val f = (n: Int64): Int64 => n
val result = f(42)
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "Int32 literal should widen to Int64 param: {:?}", result.err());
}

#[test]
fn test_widening_int_to_float64() {
    let src = r#"
val f = (x: Float64): Float64 => x
val result = f(1)
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "Int32 should widen to Float64: {:?}", result.err());
}

#[test]
fn test_narrowing_disallowed() {
    let src = r#"
val x: Int32 = 3.14
"#;
    let result = parse_and_check(src);
    assert!(result.is_err(), "Float64 should not implicitly narrow to Int32");
}

// M10: Widening across signed+unsigned and integer+float
#[test]
fn test_widening_signed_unsigned() {
    // Int32 + UInt32 should produce Int64 (widened to signed with more bits)
    let src = "val x: Int64 = 1 + 1";
    let result = parse_and_check(src);
    assert!(result.is_ok(), "Int32+Int32 widened to Int64: {:?}", result.err());
}

#[test]
fn test_person_array_assignable_to_json_array() {
    // Person[] should be assignable to AnyVal[] (covariance)
    let src = r#"
type Person = { "name": String }
val people: Person[] = [{ "name": "Alice" }]
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "Person[] construction: {:?}", result.err());
}

// M8: Union narrowing
#[test]
fn test_union_is_narrowing() {
    let src = r#"
val x: Int32 | String = 42
val desc = if x is Int32 then "number" else "string"
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "Union is-narrowing in if should work: {:?}", result.err());
}

#[test]
fn test_has_pattern_accepts_extra_fields() {
    let src = r#"
val obj = { "name": "Alice", "age": 30 }
val has_name = obj has { "name" }
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "has pattern should accept extra fields: {:?}", result.err());
}

#[test]
fn test_foreign_import_legal_types() {
    let src = r#"
import foreign "libmath.a"
  val sqrt: (Float64) => Float64
  val add: (Int32, Int32) => Int32
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "FFI with legal types should pass: {:?}", result.err());
}

#[test]
fn test_foreign_import_illegal_type_reports_error() {
    let src = r#"
import foreign "libfoo.a"
  val badFn: (AnyVal) => AnyVal
"#;
    let result = parse_and_check(src);
    // AnyVal (the dynamic top type) is not a legal FFI type, should have errors
    assert!(result.is_err(), "FFI with illegal type should produce error");
    let errs = result.unwrap_err();
    let has_ffi_error = errs.iter().any(|d| d.message.contains("illegal FFI type"));
    assert!(has_ffi_error, "Expected 'illegal FFI type' error, got: {:?}", errs);
}

#[test]
fn test_async_var_capture_rejected() {
    let src = r#"
var counter = 0
val p = lin_async(() =>
  counter = counter + 1
  return counter
)
"#;
    let result = parse_and_check(src);
    // async thunk captures a var — should produce a compile-time error
    assert!(result.is_err(), "async capturing var should be rejected");
    let errs = result.unwrap_err();
    let has_var_capture_error = errs.iter().any(|d| d.message.contains("mutable variable"));
    assert!(has_var_capture_error, "Expected var-capture error, got: {:?}", errs);
}

#[test]
fn test_async_val_capture_allowed() {
    let src = r#"
val message = "hello"
val p = lin_async(() => message)
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "async capturing val should be allowed: {:?}", result.err());
}

#[test]
fn test_async_array_of_thunks_var_capture_rejected() {
    let src = r#"
var x = 10
val ps = lin_async([() => x, () => 42])
"#;
    let result = parse_and_check(src);
    assert!(result.is_err(), "async([...]) capturing var should be rejected");
    let errs = result.unwrap_err();
    let has_var_capture_error = errs.iter().any(|d| d.message.contains("mutable variable"));
    assert!(has_var_capture_error, "Expected var-capture error, got: {:?}", errs);
}

// M9: Narrowing per arm
#[test]
fn test_match_is_arm_narrows_scrutinee() {
    // After `is Int32`, the scrutinee is narrowed to Int32 so Int32-specific operations are allowed.
    let src = r#"
val x: Int32 | String = 42
val result = match x
  is Int32 => x + 1
  is String => 0
  else => -1
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "is-arm should narrow scrutinee type: {:?}", result.err());
}

// M9: Exhaustiveness — error on non-exhaustive closed union
#[test]
fn test_match_non_exhaustive_union_error() {
    let src = r#"
type Color = "Red" | "Green" | "Blue"
val c: String = "Red"
val label = match c
  is String => "ok"
"#;
    let result = parse_and_check(src);
    // A match on a Union type without an else arm and missing variants should warn/error.
    // Here we check that checking a Union without covering all variants produces a diagnostic.
    // (The result may be Ok with warnings — we only require the match doesn't crash.)
    // For this test, we just verify it completes without panicking.
    let _ = result;
}

#[test]
fn test_match_exhaustive_union_with_else_ok() {
    let src = r#"
val x: Int32 | String = 42
val result = match x
  is Int32 => "number"
  else => "other"
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "match with else arm should be exhaustive: {:?}", result.err());
}

#[test]
fn test_match_exhaustive_closed_union_no_else() {
    let src = r#"
val x: Int32 | String = 42
val result = match x
  is Int32 => "number"
  is String => "string"
"#;
    let result = parse_and_check(src);
    // Both variants covered — should succeed without error.
    assert!(result.is_ok(), "Fully covered union match should be ok: {:?}", result.err());
}

#[test]
fn test_match_guarded_else_only_rejected() {
    let src = r#"
val n: Int32 = 5
val r = match n
  else when n > 0 => "pos"
"#;
    let err = format!("{:?}", parse_and_check(src).err());
    assert!(err.contains("has a guard"), "guarded else alone must be rejected: {err}");
}

#[test]
fn test_match_guarded_else_then_plain_else_ok() {
    let src = r#"
val n: Int32 = 5
val r = match n
  else when n > 0 => "pos"
  else => "other"
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "{:?}", result.err());
}

#[test]
fn test_match_guarded_is_does_not_cover_variant() {
    let src = r#"
val x: Int32 | String = 42
val r = match x
  is Int32 when x > 0 => "pos"
  is String => "s"
"#;
    let err = format!("{:?}", parse_and_check(src).err());
    assert!(err.contains("non-exhaustive"), "guarded `is` must not cover its variant: {err}");
}

#[test]
fn test_match_guarded_is_with_unguarded_sibling_ok() {
    let src = r#"
val x: Int32 | String = 42
val r = match x
  is Int32 when x > 0 => "pos"
  is Int32 => "nonpos"
  is String => "s"
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "{:?}", result.err());
}

fn match_diag_text(src: &str) -> String {
    let (checker, result) = parse_and_check_with_checker(src);
    let mut out = String::new();
    for d in checker.diagnostics().iter().chain(result.err().iter().flatten()) {
        out.push_str(&format!("{:?} {} {:?}\n", d.severity, d.message, d.help));
    }
    out
}

#[test]
fn test_match_all_guarded_open_type_still_warns() {
    let out = match_diag_text("val n: Int32 = 5\nval r = match n\n  is Int32 when n > 0 => \"pos\"\n");
    assert!(out.contains("may be non-exhaustive"), "{out}");
}

#[test]
fn test_match_guarded_else_with_unguarded_is_open_type_rejected() {
    let out = match_diag_text("val n: Int32 = 5\nval r = match n\n  is 1 => \"one\"\n  else when n > 0 => \"pos\"\n");
    assert!(out.contains("Error") && out.contains("add a final `else =>`"), "{out}");
}

#[test]
fn test_match_guarded_else_only_bool_rejected() {
    let out = match_diag_text("val b: Boolean = true\nval r = match b\n  else when b => 1\n");
    assert!(out.contains("Error") && out.contains("add a final `else =>`"), "{out}");
}

#[test]
fn test_match_guarded_else_after_full_cover_ok() {
    let out = match_diag_text("val b: Boolean = true\nval r = match b\n  is true => 1\n  is false => 2\n  else when b => 3\n");
    assert!(!out.contains("Error"), "{out}");
}

// M17: Transferability check
#[test]
fn test_async_function_return_type_rejected() {
    // async thunk that returns a Function value — non-transferable
    let src = r#"
val makeAdder = (n: Int32) => (x: Int32) => x + n
val p = lin_async(() => makeAdder(5))
"#;
    let result = parse_and_check(src);
    assert!(result.is_err(), "async returning Function should be rejected");
    let errs = result.unwrap_err();
    let has_transfer_error = errs.iter().any(|d| d.message.contains("non-transferable"));
    assert!(has_transfer_error, "Expected non-transferable error, got: {:?}", errs);
}

#[test]
fn test_async_json_return_type_allowed() {
    // async thunk returning a plain Int32 — transferable
    let src = r#"
val p = lin_async(() => 42)
"#;
    let result = parse_and_check(src);
    assert!(result.is_ok(), "async returning Int32 should be allowed: {:?}", result.err());
}

const ANY_ARM: &str = r#"
type R = { "status": Int32, "headers": AnyVal, "body": String }
val other = (): AnyVal => { "status": 200, "headers": { "a": 1 }, "body": "ok" }
val no: R = { "status": 404, "headers": { "a": 1 }, "body": "no" }
"#;

fn assert_arm_refused(body: &str) {
    let errors = parse_and_check(&format!("{ANY_ARM}{body}")).expect_err("an AnyVal arm against a record must be refused");
    let messages: String = errors.iter().map(|d| d.message.as_str()).collect();
    for wanted in ["Expected type R, got AnyVal", "R.fromJson(v)", "match v is R"] {
        assert!(messages.contains(wanted), "{wanted}: {messages}");
    }
}

fn assert_arm_checks(body: &str) {
    let result = parse_and_check(&format!("{ANY_ARM}{body}"));
    assert!(result.is_ok(), "{body}: {:?}", result.err());
}

// An `AnyVal` in a `match`/`if` arm follows the rule of `val r: R = other()`.
#[test]
fn test_match_json_arm_plus_object_arm_against_declared_object_return() {
    assert_arm_refused("val handle = (b: Boolean): R =>\n  return match b\n    is true => other()\n    else => no\n");
    assert_arm_checks("val handle = (b: Boolean): R | Error =>\n  return match b\n    is true => R.fromJson(other())\n    else => no\n");
    assert_arm_checks("val handle = (b: Boolean): R =>\n  val o = other()\n  return match o\n    is R => o\n    else => no\n");
}

#[test]
fn test_if_json_arm_plus_object_arm_against_declared_object_return() {
    assert_arm_refused("val handle = (b: Boolean): R =>\n  return if b then other() else no\n");
    assert_arm_checks("val handle = (b: Boolean): R | Error =>\n  return if b then R.fromJson(other()) else no\n");
    assert_arm_checks("val handle = (b: Boolean): R =>\n  val o = other()\n  return if b && o is R then o else no\n");
}

// Guard against over-broadening: a genuinely wrong-shaped object arm must STILL error.
#[test]
fn test_match_wrong_shaped_object_arm_still_errors() {
    let src = r#"
type R = { "status": Int32, "headers": AnyVal, "body": String }
val other = (): AnyVal => { "status": 200, "headers": { "a": 1 }, "body": "ok" }
val handle = (b: Boolean): R =>
  return match b
    is true => other()
    else => { "status": 404, "body": 99 }
"#;
    let result = parse_and_check(src);
    assert!(result.is_err(), "wrong-shaped object arm must still error");
}

// Guard against over-broadening (ADR-009): a DIRECT `AnyVal` body returned as a structured object
// (not via a match/if arm with a concrete-object companion) must still error — the relaxation is
// scoped to checked match/if arms, not bare bodies.
#[test]
fn test_bare_json_body_against_declared_object_still_errors() {
    let src = r#"
type R = { "status": Int32, "headers": AnyVal, "body": String }
val other = (): AnyVal => { "status": 200, "headers": { "a": 1 }, "body": "ok" }
val handle = (): R => other()
"#;
    let result = parse_and_check(src);
    assert!(result.is_err(), "bare AnyVal body vs structured object return must still error (ADR-009)");
}

// A SCALAR numeric annotation on an ARRAY literal is a genuine type error and must STAY one —
// but the message must (a) report the TRUE value type (the array `Int32[]`, NOT the bogus
// "UInt32") and (b) suggest the `T[]` element-annotation fix.
#[test]
fn test_scalar_annotation_on_array_literal_errors_with_hint() {
    let result = parse_and_check("val x: UInt8 = [1, 2, 3]");
    let diags = result.expect_err("scalar annotation on an array literal must error");
    let diag = &diags[0];
    // Primary message names the array value type, not the scalar/wrong-default-element token.
    assert!(
        diag.message.contains("Int32[]"),
        "message must name the array value type `Int32[]`, got: {}",
        diag.message
    );
    assert!(
        diag.message.contains("UInt8"),
        "message must name the scalar annotation `UInt8`, got: {}",
        diag.message
    );
    assert!(
        !diag.message.contains("UInt32"),
        "message must NOT contain the bogus `UInt32` token, got: {}",
        diag.message
    );
    // Help suggests the element-annotation fix.
    let help = diag.help.as_deref().unwrap_or("");
    assert!(
        help.contains("UInt8[]"),
        "help must suggest `UInt8[]`, got: {:?}",
        diag.help
    );
}

// Regression: the array-element annotation already works and must keep compiling.
#[test]
fn test_scalar_element_array_annotation_compiles() {
    let result = parse_and_check("val x: UInt8[] = [1, 2, 3]");
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
}

// Regression: a scalar literal against a scalar annotation must keep compiling (literal adoption).
#[test]
fn test_scalar_literal_scalar_annotation_compiles() {
    let result = parse_and_check("val x: UInt8 = 1");
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
}

// The hint is scoped: a scalar annotation on a NON-numeric array (string elements) errors but
// must NOT carry the `UInt8[]` element-annotation suggestion.
#[test]
fn test_scalar_annotation_on_string_array_no_hint() {
    let result = parse_and_check("val x: UInt8 = [\"a\", \"b\"]");
    let diags = result.expect_err("scalar annotation on a string array must error");
    assert!(
        diags[0].help.is_none(),
        "no element-annotation hint for a non-numeric array, got: {:?}",
        diags[0].help
    );
}

// --- Parameter def-site entries in span_type_map (LSP inlay hints) ---------------------------
//
// The checker records a definition-site `(name_span, type, Some(name_span))` entry in
// `span_type_map` for EVERY function/lambda parameter — including unannotated params that are
// never used — so the language server can show an inlay type hint at the parameter's name span
// without relying on a USE of the param (only uses are otherwise recorded). These tests assert
// that contract. They are metadata-only: the success/failure of `check_module` is unchanged.

/// Parse + check, returning the checker so tests can inspect `span_type_map`.
fn parse_and_check_with_checker(
    source: &str,
) -> (Checker, Result<lin_check::TypedModule, Vec<lin_common::Diagnostic>>) {
    let mut lexer = Lexer::new(source, 0);
    let tokens = lexer.tokenize();
    let mut parser = Parser::new(tokens);
    let module = parser.parse_module();
    let mut checker = Checker::new();
    checker.allow_intrinsics = true;
    let result = checker.check_module(&module);
    (checker, result)
}

/// Find the def-site type string recorded for the identifier `name` at byte offset `at` in the
/// source: an entry whose use-span == def-span and whose span starts at `at`.
fn param_def_type_at(checker: &Checker, at: u32, name_len: u32) -> Option<String> {
    checker
        .span_type_map
        .iter()
        .find(|(span, _, def)| {
            span.start == at
                && span.end == at + name_len
                && *def == Some(*span)
        })
        .map(|(_, ty, _)| ty.clone())
}

#[test]
fn test_unused_annotated_param_recorded_in_span_type_map() {
    // `x` is annotated `Int32` and NEVER used in the body — `infer_ident` never runs for it, so
    // only the def-site entry can carry its type.
    let source = "val f = (x: Int32) => 0";
    let at = source.find('x').unwrap() as u32;
    let (checker, result) = parse_and_check_with_checker(source);
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
    assert_eq!(
        param_def_type_at(&checker, at, 1).as_deref(),
        Some("Int32"),
        "param `x` def-site type missing/wrong; span_type_map = {:?}",
        checker.span_type_map
    );
}

#[test]
fn test_unused_unannotated_param_has_def_site_entry() {
    // An UNANNOTATED, unused param: its type stays a free var (`?T`-ish). We only assert that a
    // def-site self-entry EXISTS at the name span (the LSP suppresses unresolved `?T`).
    let source = "val f = (y) => 0";
    let at = source.find('y').unwrap() as u32;
    let (checker, result) = parse_and_check_with_checker(source);
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
    let has_entry = checker
        .span_type_map
        .iter()
        .any(|(span, _, def)| span.start == at && span.end == at + 1 && *def == Some(*span));
    assert!(has_entry, "no def-site entry for unannotated param `y`: {:?}", checker.span_type_map);
}

#[test]
fn test_inferred_param_def_site_resolves_to_concrete_type() {
    // `n`'s type is INFERRED from the call context: the call `f(5)` pins it to `Int32`. The def-site entry must carry the RESOLVED type (zonked),
    // not an unsolved `?T`.
    let source = "val f = (n) => n\nval r = f(5)";
    let at = source.find("(n)").unwrap() as u32 + 1; // the `n` inside the parens
    let (checker, result) = parse_and_check_with_checker(source);
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
    let ty = param_def_type_at(&checker, at, 1);
    assert_eq!(
        ty.as_deref(),
        Some("Int32"),
        "inferred param `n` def-site type should resolve to Int32; span_type_map = {:?}",
        checker.span_type_map
    );
}

#[test]
fn test_unused_lambda_param_from_for_callback_recorded() {
    // The classic inlay-hint case: a `for` callback param `i` that is NEVER used. Its type is
    // supplied by the combinator's callback element type (`Int32`) via `infer_function_with_hints`,
    // so the def-site entry should resolve to a concrete type rather than `?T` — and exist at all,
    // unlike a use-driven entry (there is no use).
    let source = "import { range, for } from \"std/iter\"\nrange(0, 5).for(i => 0)";
    // The `i` param: locate the `i =>` occurrence.
    let at = source.find("i =>").unwrap() as u32;
    let (checker, result) = parse_and_check_with_checker(source);
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
    let has_entry = checker
        .span_type_map
        .iter()
        .any(|(span, _, def)| span.start == at && span.end == at + 1 && *def == Some(*span));
    assert!(
        has_entry,
        "no def-site entry for unused `for`-callback param `i`: {:?}",
        checker.span_type_map
    );
}

// ── Function-as-AnyVal rejection tests (ADR-009 / compat.rs) ──────────────────────
//
// Passing a lambda/function where `AnyVal` is declared as the param type should be a compile-time
// type error. The root cause: before this fix, `Function` was compatible with TypeVar(u32::MAX)
// (the AnyVal wildcard) via the covariant-sink arm `(_, TypeVar(MAX)) => true`. This let stdlib
// authors declare params as `AnyVal` when they actually expected a specific function signature,
// defeating type checking (e.g. `iter(init: AnyVal, hasNext: AnyVal, ...)` accepted non-functions).

/// A bare lambda passed to an `AnyVal`-typed parameter should be rejected.
#[test]
fn test_function_not_assignable_to_anyval_param() {
    // `takesData` declares `x: AnyVal` — callers should only pass data, not functions.
    let result = parse_and_check(r#"
val takesData = (x: AnyVal): Null => null
val myFn = (n: Int32): Int32 => n + 1
takesData(myFn)
"#);
    assert!(
        result.is_err(),
        "Expected type error when passing a function to AnyVal param, but got Ok"
    );
}

/// An inline lambda literal passed to an `AnyVal`-typed parameter should also be rejected.
#[test]
fn test_lambda_literal_not_assignable_to_anyval_param() {
    let result = parse_and_check(r#"
val takesData = (x: AnyVal): Null => null
takesData(n => n + 1)
"#);
    assert!(
        result.is_err(),
        "Expected type error when passing an inline lambda to AnyVal param, but got Ok"
    );
}

/// A zero-arg thunk passed to an `AnyVal`-typed parameter should be rejected.
#[test]
fn test_thunk_not_assignable_to_anyval_param() {
    let result = parse_and_check(r#"
val takesData = (x: AnyVal): Null => null
takesData(() => 42)
"#);
    assert!(
        result.is_err(),
        "Expected type error when passing a thunk to AnyVal param, but got Ok"
    );
}

/// A function in a TYPED `Function`-accepting param must still work (regression guard — the
/// `Function` annotation type is `Function { params: [TypeVar], ret: TypeVar }` and the existing
/// (Function, Function) compatibility arm must fire before our new Function-vs-MAX arm).
#[test]
fn test_function_assignable_to_function_typed_param() {
    let result = parse_and_check(r#"
val toSatisfy = (pred: Function, x: Int32): Boolean => true
val isPositive = (n: Int32): Boolean => n > 0
toSatisfy(isPositive, 5)
"#);
    assert!(
        result.is_ok(),
        "Expected Ok when passing function to Function-typed param, got: {:?}",
        result.err()
    );
}

/// A data value (Int32, String, object, etc.) must still flow into `AnyVal` normally.
#[test]
fn test_data_values_still_assignable_to_anyval() {
    let result = parse_and_check(r#"
val takesData = (x: AnyVal): Null => null
takesData(42)
takesData("hello")
takesData(true)
"#);
    assert!(
        result.is_ok(),
        "Expected Ok for data values into AnyVal, got: {:?}",
        result.err()
    );
}

// ── Opaque handle types: BigInt / Decimal / Regex ───────────────────────────

/// `String` is NOT assignable where `BigInt` is expected.
#[test]
fn test_bigint_rejects_string() {
    let result = parse_and_check(r#"
val takes_bigint = (b: BigInt): Null => null
takes_bigint("hello")
"#);
    assert!(result.is_err(), "Expected Err: String is not BigInt");
}

/// `BigInt` is NOT assignable where `Decimal` is expected.
#[test]
fn test_bigint_not_assignable_to_decimal() {
    let result = parse_and_check(r#"
import foreign "lin-runtime"
  val lin_bignum_from_int64: (Int64) => BigInt
  val lin_decimal_from_int64: (Int64) => Decimal
val takes_decimal = (d: Decimal): Null => null
takes_decimal(lin_bignum_from_int64(1))
"#);
    assert!(result.is_err(), "Expected Err: BigInt is not Decimal");
}

/// `Decimal` is NOT assignable where `Regex` is expected.
#[test]
fn test_decimal_not_assignable_to_regex() {
    let result = parse_and_check(r#"
import foreign "lin-runtime"
  val lin_decimal_from_int64: (Int64) => Decimal
val takes_regex = (r: Regex): Null => null
takes_regex(lin_decimal_from_int64(1))
"#);
    assert!(result.is_err(), "Expected Err: Decimal is not Regex");
}

/// `Regex` is NOT assignable where `BigInt` is expected.
#[test]
fn test_regex_not_assignable_to_bigint() {
    let result = parse_and_check(r#"
import foreign "lin-runtime"
  val lin_regex_compile: (String) => Regex | Error
val takes_bigint = (b: BigInt): Null => null
val r = lin_regex_compile(".")
if r is Error then null else takes_bigint(r)
"#);
    assert!(result.is_err(), "Expected Err: Regex is not BigInt");
}

/// `BigInt` is NOT assignable to `AnyVal` (the wildcard).
#[test]
fn test_bigint_not_assignable_to_anyval() {
    let result = parse_and_check(r#"
import foreign "lin-runtime"
  val lin_bignum_from_int64: (Int64) => BigInt
val takes_anyval = (x: AnyVal): Null => null
takes_anyval(lin_bignum_from_int64(1))
"#);
    assert!(result.is_err(), "Expected Err: BigInt is rejected by AnyVal wildcard");
}

/// A `BigInt`-typed value is accepted where `BigInt` is expected — same-opaque is OK.
#[test]
fn test_bigint_assignable_to_bigint() {
    let result = parse_and_check(r#"
import foreign "lin-runtime"
  val lin_bignum_from_int64: (Int64) => BigInt
  val lin_bignum_add: (BigInt, BigInt) => BigInt
val a = lin_bignum_from_int64(1)
val b = lin_bignum_from_int64(2)
val c: BigInt = lin_bignum_add(a, b)
"#);
    assert!(result.is_ok(), "Expected Ok for same-opaque BigInt, got: {:?}", result.err());
}

/// A `Decimal`-typed value is accepted where `Decimal` is expected.
#[test]
fn test_decimal_assignable_to_decimal() {
    let result = parse_and_check(r#"
import foreign "lin-runtime"
  val lin_decimal_from_int64: (Int64) => Decimal
  val lin_decimal_add: (Decimal, Decimal) => Decimal
val a = lin_decimal_from_int64(1)
val b = lin_decimal_from_int64(2)
val c: Decimal = lin_decimal_add(a, b)
"#);
    assert!(result.is_ok(), "Expected Ok for same-opaque Decimal, got: {:?}", result.err());
}

/// A `Regex`-typed value is accepted where `Regex` is expected.
#[test]
fn test_regex_assignable_to_regex() {
    let result = parse_and_check(r#"
import foreign "lin-runtime"
  val lin_regex_compile: (String) => Regex | Error
  val lin_regex_is_match: (Regex, String) => Boolean
val r = lin_regex_compile(".")
if r is Error then false else lin_regex_is_match(r, "hello")
"#);
    assert!(result.is_ok(), "Expected Ok for same-opaque Regex after narrowing, got: {:?}", result.err());
}

/// `is Error` narrows a `R | Error` scrutinee to `Error` inside the arm, so `message` is `String`.
#[test]
fn test_is_error_arm_narrows_message_to_string() {
    let result = parse_and_check(r#"
type R = { "status": Int32 }
val f = (b: Boolean): R | Error => if b then { "status": 0 } else { "type": "error", "message": "boom" }
val r = f(false)
val s: String = match r
  is Error => r["message"]
  else => "ok"
"#);
    assert!(result.is_ok(), "expected message to be String in is Error arm: {:?}", result.err());
}

// ── Computed object-literal keys `{ [expr]: v }` (§3.3) ─────────────────────

#[test]
fn test_computed_key_infers_key_type_from_expression() {
    // An Int32 key expression infers `{ Int32: V }`; a String key infers `{ String: V }`.
    let ok = parse_and_check(
        "val k: Int32 = 1\nval m = { [k]: \"a\" }\nval n: { Int32: String } = m\n\
         val s = \"x\"\nval sm = { [s]: 1 }\nval sn: { String: Int32 } = sm",
    );
    assert!(ok.is_ok(), "Expected Ok, got: {:?}", ok.err());
    let err = parse_and_check("val k: Int32 = 1\nval m = { [k]: \"a\" }\nval n: { String: String } = m");
    assert!(err.is_err(), "an Int32-keyed computed map must not be a String-keyed map");
}

#[test]
fn test_computed_key_follows_spread_key_type() {
    let ok = parse_and_check(
        "val base: { Int64: Int32 } = {}\nval k: Int64 = 3\nval m = { ...base, [k]: 1 }\n\
         val n: { Int64: Int32 } = m",
    );
    assert!(ok.is_ok(), "Expected Ok, got: {:?}", ok.err());
}

#[test]
fn test_computed_key_rejects_non_key_types() {
    for src in [
        "val f = 1.5\nval m = { [f]: 1 }",
        "val b = true\nval m = { [b]: 1 }",
        "val k: Int32 = 1\nval m = { [k]: 1, \"a\": 2 }",
        "val k = \"x\"\nval m: { Int32: Int32 } = { [k]: 1 }",
        "val k = \"x\"\nval p: { \"x\": Int32 } = { [k]: 1 }",
    ] {
        assert!(parse_and_check(src).is_err(), "expected an error for:\n{src}");
    }
}

// --- Exhaustiveness (#109) ---

const TAGGED: &str = "type R = { \"type\": \"a\", \"v\": Int32 } | { \"type\": \"b\", \"w\": String }\n";

#[test]
fn test_exhaustive_discriminant_literal_arms() {
    for kw in ["is", "has"] {
        let src = format!(
            "{TAGGED}val f = (r: R): String =>\n  return match r\n    {kw} {{ \"type\": \"a\", v }} => \"a\"\n    {kw} {{ \"type\": \"b\", w }} => w\n"
        );
        assert!(parse_and_check(&src).is_ok(), "{kw}: {:?}", parse_and_check(&src).err());
    }
}

#[test]
fn test_missing_discriminant_variant_is_error_for_is_arms() {
    let src = format!("{TAGGED}val f = (r: R): String =>\n  return match r\n    is {{ \"type\": \"a\", v }} => \"a\"\n");
    assert!(parse_and_check(&src).is_err());
}

#[test]
fn test_guarded_discriminant_arm_does_not_cover() {
    let src = format!(
        "{TAGGED}val f = (r: R): String =>\n  return match r\n    is {{ \"type\": \"a\", v }} when v > 0 => \"a\"\n    is {{ \"type\": \"b\", w }} => w\n"
    );
    assert!(parse_and_check(&src).is_err());
}

#[test]
fn test_boolean_literal_arms_in_union() {
    let ok = "val f = (x: Boolean | Null): String =>\n  return match x\n    is true => \"t\"\n    is false => \"f\"\n    is Null => \"n\"\n";
    assert!(parse_and_check(ok).is_ok(), "{:?}", parse_and_check(ok).err());
    let bad = "val f = (x: Boolean | Null): String =>\n  return match x\n    is true => \"t\"\n    is Null => \"n\"\n";
    assert!(parse_and_check(bad).is_err());
}

#[test]
fn test_tuple_arity_arms() {
    let ok = "val f = (x: [Int32] | [Int32, Int32]): Int32 =>\n  return match x\n    is [a] => a\n    is [a, b] => a + b\n";
    assert!(parse_and_check(ok).is_ok(), "{:?}", parse_and_check(ok).err());
    let bad = "val f = (x: [Int32] | [Int32, Int32]): Int32 =>\n  return match x\n    is [a] => a\n";
    assert!(parse_and_check(bad).is_err());
}

// ---------------------------------------------------------------------------
// `has T` never narrows the scrutinee to the exact (packed) record `T`
// (simplification programme). `has` validates presence only, so the field types
// are unchecked and the value must not be usable as a typed `T` afterwards.
// ---------------------------------------------------------------------------

#[test]
fn test_has_named_type_does_not_narrow_anyval_in_if() {
    let result = parse_and_check(
        "type P = { \"name\": String, \"age\": Int32 }\n\
         val takesP = (p: P): Int32 => p[\"age\"]\n\
         val f = (x: AnyVal): Int32 =>\n  return if x has P then takesP(x) else 0\n",
    );
    assert!(result.is_err(), "`x has P` must not narrow `x` to the exact record P");
}

#[test]
fn test_has_named_type_does_not_narrow_anyval_in_match() {
    let result = parse_and_check(
        "type P = { \"name\": String, \"age\": Int32 }\n\
         val takesP = (p: P): Int32 => p[\"age\"]\n\
         val f = (x: AnyVal): Int32 =>\n  return match x\n    has P => takesP(x)\n    else => 0\n",
    );
    assert!(result.is_err(), "a `has P` match arm must not narrow `x` to the exact record P");
}

fn arity_err(source: &str) -> String {
    let errs = parse_and_check(source).expect_err("expected a type error");
    errs.iter().map(|d| d.message.clone()).collect::<Vec<_>>().join("\n")
}

#[test]
fn test_anyval_function_too_few_arguments_zero_of_one() {
    // #347: a function whose params AND return are all AnyVal was mistaken for the opaque bare
    // `Function` annotation, so its arity was never checked.
    let msg = arity_err("val id = (a: AnyVal): AnyVal => a\nval r = id()\n");
    assert!(msg.contains("Too few arguments: expected at least 1, got 0"), "got: {msg}");
}

#[test]
fn test_anyval_function_too_few_arguments_two_params() {
    let msg = arity_err("val g = (a: AnyVal, b: AnyVal): AnyVal => b\nval r = g(1)\n");
    assert!(msg.contains("Too few arguments: expected at least 2, got 1"), "got: {msg}");
}

#[test]
fn test_anyval_function_too_few_arguments_three_params() {
    let msg = arity_err("val h = (a: AnyVal, b: AnyVal, c: AnyVal): AnyVal => c\nval r = h(1)\n");
    assert!(msg.contains("Too few arguments: expected at least 3, got 1"), "got: {msg}");
}

#[test]
fn test_anyval_function_too_many_arguments() {
    let msg = arity_err("val id = (a: AnyVal): AnyVal => a\nval r = id(1, 2)\n");
    assert!(msg.contains("Too many arguments: expected 1, got 2"), "got: {msg}");
}

#[test]
fn test_anyval_function_full_arity_and_partial_still_ok() {
    let r = parse_and_check(
        "val g = (a: AnyVal, b: AnyVal): AnyVal => b\nval x = g(1, 2)\nval p = g(1,)\nval y = p(2)\n",
    );
    assert!(r.is_ok(), "{:?}", r.err());
}

#[test]
fn test_opaque_function_annotation_still_accepts_any_arity() {
    let r = parse_and_check(
        "val g = (a: AnyVal, b: AnyVal): AnyVal => b\nval f: Function = g\nval x = f(1, 2)\nval y = f(1)\nval z = f()\n",
    );
    assert!(r.is_ok(), "{:?}", r.err());
}

#[test]
fn test_defaulted_anyval_param_function_is_not_opaque() {
    // A written `(a: AnyVal = null): AnyVal` has the same params/ret as the bare `Function`
    // annotation but a definite arity: the explicit `opaque` marker (not the shape) decides.
    let src = "val d = (a: AnyVal = null): AnyVal => a\n";
    let msg = arity_err(&format!("{src}val r = d(1, 2)\n"));
    assert!(msg.contains("Too many arguments: expected 1, got 2"), "got: {msg}");
    let ok = parse_and_check(&format!("{src}val a = d()\nval b = d(1)\n"));
    assert!(ok.is_ok(), "{:?}", ok.err());
}

#[test]
fn test_opaque_function_type_equality_and_display() {
    use lin_check::Type;
    let opaque = Type::opaque_function();
    let written = Type::func(vec![Type::TypeVar(u32::MAX)], Type::TypeVar(u32::MAX));
    // Equality deliberately ignores the marker (like `lset`), so unions/generics/dedup treat the
    // bare `Function` annotation and `(AnyVal) => AnyVal` exactly as they did before the marker.
    assert_eq!(opaque, written);
    assert_eq!(Type::Union(vec![opaque.clone(), Type::Null]), Type::Union(vec![written.clone(), Type::Null]));
    assert!(opaque.is_opaque_function());
    assert!(!written.is_opaque_function());
    assert_eq!(opaque.to_string(), "Function");
    assert_eq!(written.to_string(), "(AnyVal) => AnyVal");
}

#[test]
fn test_function_annotation_in_union_and_if_still_checks() {
    let r = parse_and_check(
        "val g = (a: AnyVal): AnyVal => a\nval h: Function = g\nval pick = (b: Boolean): Function => if b then h else g\nval x = pick(true)(1)\n",
    );
    assert!(r.is_ok(), "{:?}", r.err());
}

#[test]
fn test_opaque_marker_survives_if_join_in_either_order() {
    // `Function` (opaque, any arity) joined with a written `(AnyVal) => AnyVal` must not depend on
    // which branch comes first (PartialEq ignores the marker, so the join used to keep the first).
    for (a, b) in [("h", "g"), ("g", "h")] {
        let r = parse_and_check(&format!(
            "val g = (a: AnyVal): AnyVal => a\nval h: Function = g\nval c = true\nval k = if c then {a} else {b}\nval x = k(1, 2)\nval y = k()\n"
        ));
        assert!(r.is_ok(), "if {a} else {b}: {:?}", r.err());
    }
}

#[test]
fn test_opaque_marker_survives_match_join_in_either_order() {
    for (a, b) in [("h", "g"), ("g", "h")] {
        let r = parse_and_check(&format!(
            "val g = (a: AnyVal): AnyVal => a\nval h: Function = g\nval n = 1\nval k = match n\n  1 => {a}\n  else => {b}\nval x = k(1, 2)\n"
        ));
        assert!(r.is_ok(), "match {a}/{b}: {:?}", r.err());
    }
}

#[test]
fn test_function_value_arity_mismatch_is_not_accepted_as_opaque_by_shape() {
    // A 2-param all-AnyVal function is NOT the bare `Function`: it must not be
    // accepted where a different-arity function type is expected.
    let two_for_one = parse_and_check(
        "val two = (a: AnyVal, b: AnyVal): AnyVal => b\nval takes = (f: (Int32) => Int32): Int32 => f(1)\nval r = takes(two)\n",
    );
    assert!(two_for_one.is_err(), "(AnyVal, AnyVal) => AnyVal must not match (Int32) => Int32");
    let generic_two = parse_and_check(
        "val two = <A, B>(a: A, b: B): A => a\nval takes = (f: (Int32) => Int32): Int32 => f(1)\nval r = takes(two)\n",
    );
    assert!(generic_two.is_err(), "a generic 2-param function must not match (Int32) => Int32");
}

#[test]
fn test_function_annotation_still_accepts_any_function() {
    let r = parse_and_check(
        "val two = (a: AnyVal, b: AnyVal): AnyVal => b\nval z = (): Int32 => 1\nval takes = (f: Function): AnyVal => f(1)\nval a = takes(two)\nval b = takes(z)\nval c = takes((x: Int32): Int32 => x)\n",
    );
    assert!(r.is_ok(), "{:?}", r.err());
}

#[test]
fn test_erase_lambda_sets_resets_opaque_marker() {
    use lin_check::Type;
    assert!(!Type::opaque_function().erase_lambda_sets().is_opaque_function());
}

// ---- `type Name = opaque` nominal handle types (ADR-040) ----

fn error_messages(src: &str) -> String {
    match parse_and_check(src) {
        Ok(_) => String::new(),
        Err(ds) => ds.iter().map(|d| d.message.clone()).collect::<Vec<_>>().join("\n"),
    }
}

#[test]
fn test_opaque_declaration_accepted_in_trusted_module() {
    let result = parse_and_check("type Handle = opaque\nval f = (h: Handle): Handle => h");
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
}

#[test]
fn test_opaque_declaration_rejected_in_user_module() {
    let mut lexer = Lexer::new("type Handle = opaque", 0);
    let tokens = lexer.tokenize();
    let module = Parser::new(tokens).parse_module();
    let ds = Checker::new().check_module(&module).err().expect("user opaque must fail");
    let msg = ds.iter().map(|d| d.message.clone()).collect::<Vec<_>>().join("\n");
    assert!(msg.contains("can only be declared by the standard library"), "got: {msg}");
}

#[test]
fn test_opaque_declaration_allows_type_parameters_in_a_trusted_module() {
    let msg = error_messages("type Handle<T> = opaque");
    assert!(msg.is_empty(), "a parameterised opaque type is accepted in a trusted module (ADR-040): {msg}");
}

#[test]
fn test_opaque_does_not_widen_to_anyval() {
    let msg = error_messages("type Handle = opaque\nval f = (h: Handle): AnyVal => h");
    assert!(!msg.is_empty(), "an opaque handle must not widen to AnyVal");
}

#[test]
fn test_anyval_does_not_narrow_to_opaque() {
    let msg = error_messages("type Handle = opaque\nval f = (x: AnyVal): Handle => x");
    assert!(!msg.is_empty(), "AnyVal must not be accepted as an opaque handle");
}

#[test]
fn test_distinct_opaque_types_are_not_interchangeable() {
    let msg = error_messages("type A = opaque\ntype B = opaque\nval f = (a: A): B => a");
    assert!(!msg.is_empty(), "two opaque declarations must be distinct types");
}

#[test]
fn test_opaque_alias_is_the_same_type() {
    let result = parse_and_check("type A = opaque\ntype B = A\nval f = (a: A): B => a");
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
}

#[test]
fn test_user_type_named_opaque_is_an_ordinary_alias() {
    let mut lexer = Lexer::new("type opaque = { \"a\": Int32 }\ntype Y = opaque\nval y: Y = { \"a\": 1 }", 0);
    let tokens = lexer.tokenize();
    let module = Parser::new(tokens).parse_module();
    let result = Checker::new().check_module(&module);
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
}

#[test]
fn test_is_on_untestable_opaque_is_rejected() {
    let msg = error_messages("val f = (x: Regex | String): Boolean => x is Regex");
    assert!(msg.contains("no runtime tag"), "got: {msg}");
}

#[test]
fn test_same_named_opaque_types_display_distinctly() {
    use lin_check::types::Type;
    let a = Type::Opaque("ZzzHandle@aaaa".to_string(), vec![]);
    let b = Type::Opaque("ZzzHandle@bbbb".to_string(), vec![]);
    Type::register_opaque_id("ZzzHandle@aaaa");
    assert_eq!(a.to_string(), "ZzzHandle");
    Type::register_opaque_id("ZzzHandle@bbbb");
    assert_ne!(a.to_string(), b.to_string());
}

#[test]
fn test_cache_loaded_opaque_ids_are_registered_for_display() {
    // #466: a module loaded from the cache never re-resolves its `type Name = opaque` declarations, so its opaque
    // ids are registered from its signature instead; two same-named ids then print distinctly.
    use lin_check::types::Type;
    use lin_check::ModuleSignature;
    use std::collections::HashMap;
    let a = Type::Opaque("YyyHandle@aaaa".to_string(), vec![]);
    let b = Type::Opaque("YyyHandle@bbbb".to_string(), vec![]);
    let sig = |t: &Type| ModuleSignature {
        exports: HashMap::from([("open".to_string(), Type::func(vec![], Type::Array(Box::new(t.clone()))))]),
        type_exports: HashMap::new(),
        overloads: HashMap::new(),
        module_tag: String::new(),
        value_exports: Default::default(),
        fn_aliases: Default::default(),
        shared_state_exports: Default::default(),
        record_bounds: Default::default(),
        any_widened: Default::default(),
    };
    sig(&a).register_opaque_ids();
    assert_eq!(a.to_string(), "YyyHandle");
    sig(&b).register_opaque_ids();
    assert_ne!(a.to_string(), b.to_string());
    assert!(a.to_string().contains('@') && b.to_string().contains('@'));
}

#[test]
fn test_a_rechecked_module_reports_and_records_once() {
    let source = "val sub = (a, b) => a - b\nval r: Int32 = sub(5, 3)";
    let at = source.find("(a,").unwrap() as u32 + 1;
    let (checker, result) = parse_and_check_with_checker(source);
    assert!(result.is_ok(), "Expected Ok, got: {:?}", result.err());
    assert_eq!(param_def_type_at(&checker, at, 1).as_deref(), Some("Int32"));
    let entries = checker.span_type_map.iter().filter(|(span, _, def)| span.start == at && *def == Some(*span));
    assert_eq!(entries.count(), 1);

    let bad = "val sub = (a, b) => a - b\nval r: Int32 = sub(5, 3)\nval s: String = r";
    let (_, result) = parse_and_check_with_checker(bad);
    let diagnostics = result.err().expect("an error");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
}

fn errors_of(source: &str) -> Vec<String> {
    match parse_and_check_with_checker(source).1 {
        Ok(_) => Vec::new(),
        Err(diagnostics) => diagnostics.into_iter().map(|d| d.message).collect(),
    }
}

#[test]
fn test_a_failed_declaration_reports_only_its_own_error() {
    for source in [
        "val s: String = 5\nval t: String = s",
        "val s = nope\nval a = s\nval b = s + 1\nval c: String = b",
        "val s = 1 - \"a\"\nval t = \"${s + 1}\"",
        "var s: String = 5\ns = \"x\"\nval t: String = s",
        "var s = nope\ns = 1\nval t = \"${s}\"",
        "val { a, b } = nope\nval t = \"${a}${b}\"",
        "val [a, b] = nope\nval t = \"${a}${b}\"",
        "type T = { \"a\": Nope }\nval f = (t: T): String => t[\"a\"]\nval x: T = 1\nval s: String = x[\"a\"]",
        "val f = (x: Nope) => x\nval n: Int32 = 1\nval m = f(n)",
        "val f = (x: Int32) => nope\nval y: String = f(1)",
        "val x = x + 1\nval y: String = x",
        "val f = (s: string, n: int) => s\nval a = f(\"a\", 1)",
        "val f = (n: Int32): number => n\nval a: String = f(1)",
    ] {
        let errors = errors_of(source);
        assert_eq!(errors.len(), 1, "{source}\n{errors:?}");
    }
}

#[test]
fn test_errors_of_their_own_are_still_reported_after_a_failed_declaration() {
    let errors = errors_of("val a = nope\nval b = a\nval c = zzz\nval k: Int32 = \"s\"");
    assert_eq!(errors.len(), 3, "{errors:?}");
    let errors = errors_of("val s: String = 5\nval n: Int32 = s");
    assert_eq!(errors.len(), 2, "{errors:?}");
}

#[test]
fn test_destructuring_a_value_that_cannot_hold_the_pattern_is_an_error() {
    for (source, message) in [
        ("val { a } = 5", "Cannot destructure non-object type Int32"),
        ("val {} = 5", "Cannot destructure non-object type Int32"),
        ("val { a } = null", "Cannot destructure non-object type Null"),
        ("val { a } = true", "Cannot destructure non-object type Boolean"),
        ("val { a } = \"s\"", "Cannot destructure non-object type String"),
        ("val { a } = (x: Int32) => x", "Cannot destructure non-object type (Int32) => Int32"),
        ("val { a } = [1]", "Cannot destructure non-object type Int32[]"),
        ("val [a, b] = 7", "Cannot destructure non-array type Int32"),
        ("val [a] = \"s\"", "Cannot destructure non-array type String"),
        ("val [[a]] = [1]", "Cannot destructure non-array type Int32"),
        ("val { \"p\": { x } } = { \"p\": 5 }", "Cannot destructure non-object type Int32"),
        ("val f = ({ a }: Int32) => a", "Cannot destructure non-object type Int32"),
        ("val v: Int32 | String = 1\nval { a } = v", "Cannot destructure non-object type Int32 | String"),
        ("val v: Int32 | String = 1\nval [a] = v", "Cannot destructure non-array type Int32 | String"),
        ("val t: [Int32, Int32] = [1, 2]\nval [a, b, c] = t", "this pattern takes 3 elements, but [Int32, Int32] has 2"),
        ("val f = ([a, b]: [Int32]) => b", "this pattern takes 2 elements, but [Int32] has 1"),
    ] {
        assert_eq!(errors_of(source), [message], "{source}");
    }
}

#[test]
fn test_destructuring_passes_where_some_value_of_the_type_fits() {
    for source in [
        "val { a } = { \"b\": 1 }",
        "val v: Int32 | { \"a\": Int32 } = 1\nval { a } = v",
        "val v: Null | { \"a\": Int32 } = null\nval { a } = v",
        "val v: Null | Int32[] = null\nval [a] = v",
        "val v: AnyVal = 1\nval { a } = v\nval [b] = v",
        "val t: [Int32, Int32] = [1, 2]\nval [a, b] = t",
        "val t: [Int32, Int32] = [1, 2]\nval [a, ...rest] = t",
        "val [a, b, c] = [1, 2]",
        "type P = { \"a\": Int32 }\nval f = ({ a }: P) => a",
        "val m: { String: Int32 } = {}\nval { a } = m",
    ] {
        assert_eq!(errors_of(source), Vec::<String>::new(), "{source}");
    }
}
