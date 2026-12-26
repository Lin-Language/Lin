//! Strings, interpolation, and string intrinsics.

#[allow(unused_imports)]
use super::*;

#[test]
fn test_interpolation_scalar_parts_match_to_string() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val i8: Int8 = -128
val i16: Int16 = 32767
val i32: Int32 = -2147483648
val i64min: Int64 = -9223372036854775808
val i64max: Int64 = 9223372036854775807
val u8: UInt8 = 255
val u32: UInt32 = 4294967295
val u64: UInt64 = 18446744073709551615
val z: Int32 = 0
val f1: Float64 = 2.0
val f2: Float64 = -0.5
val f3: Float64 = 0.0 * -1.0
val f4: Float64 = 1.0e15
val f5: Float64 = 123456789012345.0
val f6: Float64 = 5.0e-324
val f7: Float64 = 1.7976931348623157e308
val f8: Float64 = 0.1
val g: Float32 = 0.1
val g2: Float32 = 3.0
val t = true
val n = 5 > 9
val s = "str"
val line1 = "${i8}|${i16}|${i32}|${i64min}|${i64max}|${u8}|${u32}|${u64}|${z}"
val line2 = "${f1}|${f2}|${f3}|${f4}|${f5}|${f6}|${f7}|${f8}|${g}|${g2}"
val line3 = "${t} ${n} ${s} ${i16}${s}${f1}"
print(line1)
print(line2)
print(line3)
print(toString(line1 == "${toString(i8)}|${toString(i16)}|${toString(i32)}|${toString(i64min)}|${toString(i64max)}|${toString(u8)}|${toString(u32)}|${toString(u64)}|${toString(z)}"))
print(toString(line2 == "${toString(f1)}|${toString(f2)}|${toString(f3)}|${toString(f4)}|${toString(f5)}|${toString(f6)}|${toString(f7)}|${toString(f8)}|${toString(g)}|${toString(g2)}"))
print(toString(line3 == "${toString(t)} ${toString(n)} ${s} ${toString(i16)}${s}${toString(f1)}"))
"#);
    assert_eq!(output[0], "-128|32767|-2147483648|-9223372036854775808|9223372036854775807|255|4294967295|18446744073709551615|0");
    assert!(output[1].starts_with("2.0|-0.5|-0.0|1000000000000000|123456789012345.0|"), "{}", output[1]);
    assert!(output[1].ends_with("|0.1|0.1|3.0"), "{}", output[1]);
    assert_eq!(output[2], "true false str 32767str2.0");
    assert_eq!(&output[3..], ["true", "true", "true"]);
}

#[test]
fn test_unary_negation_of_string_is_error() {
    let err = run_expect_err(r#"val s = "a"
val t = -s
"#);
    assert!(!err.is_empty());
}

// Regression: elements of a `split()` (and `lines()`) result must iterate correctly under the
// generic `for`/`map` path. `lin_string_split` previously pushed each element with tag 0
// (TAG_NULL) instead of TAG_STR, so generic iteration read every element as `null` (index access
// happened to work because codegen knew the static String[] element type). The runtime now tags
// split elements TAG_STR, so `.for`/`.map` see the real strings.
#[test]
fn test_split_result_iterates_as_strings() {
    let output = run(r#"import { print } from "std/io"
import { split } from "std/string"
import { for, map } from "std/iter"

val parts = split("alpha,beta,gamma", ",")
parts.for(s => print(s))
val wrapped = parts.map(s => "<${s}>")
wrapped.for(s => print(s))
"#);
    assert_eq!(
        output,
        vec!["alpha", "beta", "gamma", "<alpha>", "<beta>", "<gamma>"]
    );
}

// Regression (string-interpolation transient-use RC, leak #3): a string interpolation
// `"${expr}"` used TRANSIENTLY — the RAPTOR query-phase hot path `m["${k}"] = v`, where the
// interp string is an index-write KEY — leaked its +1 on every write (~19 B / write; unbounded
// RSS in a scan). Two distinct leaks: (a) the per-part `ToString` result, which `lin_string_concat`
// only BORROWS; (b) the final accumulator, which the container `set` RETAINS internally (so the
// interp string's own +1 was never reclaimed). The fix makes `ToString` UNIFORMLY return an owned
// (+1) string (the codegen Str arm now retains, matching the fresh numeric/json arms), then
// each per-part temp is released after the concat and the final result is owned — so transient uses release at scope exit while moves (val binding / return /
// stored VALUE) transfer the single +1 through the existing escape machinery. A wrong (over-eager)
// free of a key the map still holds would be a use-after-free corrupting the map / crashing; ASan
// (the stdlib+examples leg) guards the no-leak / no-double-free halves. This test guards that
// building interp-keyed maps in a hot loop and reading them back stays CORRECT.
#[test]
fn test_string_interp_key_in_loop_released_and_correct() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

val build = (n: Int32): Int32 =>
  var m: AnyVal = {}
  range(0, n).for(k => m["${k}"] = k * 2)
  // Read back through an interp key used as a transient lookup operand too.
  var sum = 0
  range(0, n).for(k =>
    val v = m["${k}"]
    if v is Int32 then sum = sum + v else sum = sum
  )
  return sum

var total = 0
range(0, 50).for(i => total = total + build(20))
print(toString(total))
"#);
    // build(20) writes m["0"]..m["19"] = 0,2,..,38; sum = 2*(0+..+19) = 2*190 = 380.
    // Summed 50 times = 19000.
    assert_eq!(output, vec!["19000"]);
}

#[test]
fn test_string_escape_sequences() {
    // "hello\tworld\n" has an embedded newline; print adds another.
    // Raw output: "hello\tworld\n\nshe said \"hi\"\nback\\slash\n"
    // After lines() + empty-filter the embedded \n splits into two entries.
    let output = run(r#"import { print } from "std/io"

val s = "hello\tworld\n"
print(s)
val q = "she said \"hi\""
print(q)
val bs = "back\\slash"
print(bs)
"#);
    assert_eq!(output, vec!["hello\tworld", "she said \"hi\"", "back\\slash"]);
}

#[test]
fn test_string_vs_null_equality() {
    // Regression: comparing a String to `null` (the ubiquitous `s != null` guard) must be a
    // plain boolean, not a null-pointer deref. `lin_string_eq` previously dereferenced both
    // operands unconditionally; a Lin `null` is a null pointer, so `"s" == null` / `s != null`
    // crashed. Now null-safe (matching lin_object_eq / lin_array_eq).
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val s = "hello"
print(toString(s == null))
print(toString(s != null))
print(toString(null == s))

val obj = { "k": "v" }
print(toString(obj["k"] != null))
print(toString(obj["missing"] != null))
"#);
    assert_eq!(output, vec!["false", "true", "false", "true", "false"]);
}

// WAVE D — BARRIER SPLITS, NOT KILLS: a chain with a mid-chain UNFUSABLE stage (a `map` with a
// heap/non-scalar output, which the fuser gates off) must terminate the current fused run by
// materialising ONE intermediate array and start a fresh fused run for the downstream stages — two
// fused passes, not N unfused. This already falls out of the recursive lowering: `extract_fuse_chain`
// stops peeling at the barrier and `lower_expr(base)` recursively re-fuses the prefix. Locks in the
// value equivalence across the split (and over a flatMap-bearing downstream run).
#[test]
fn test_stdlib_fusion_barrier_split() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { filter, map, reduce, flatMap } from "std/iter"
import { length } from "std/array"

// filter+map (fused) → map(heap-out) BARRIER → map+filter+reduce (fused)
print(toString([1, 2, 3, 4, 5, 6].filter(x => x > 1).map(x => x + 1).map(x => [x, x, x]).map(ys => length(ys)).filter(n => n > 0).reduce(0, (a, n) => a + n)))
// barrier with a flatMap downstream run
print([1, 2, 3].map(x => [x, x]).flatMap(ys => ys).toString())
// flatMap upstream, heap-out map barrier, scalar map+reduce downstream
print(toString([1, 2, 3].flatMap(x => [x, x * 10]).map(x => [x, x]).map(ys => length(ys)).reduce(0, (a, n) => a + n)))
"#);
    assert_eq!(output, vec![
        // filter>1 → [2,3,4,5,6]; +1 → [3,4,5,6,7]; →[[x,x,x]]; length → [3,3,3,3,3]; >0 all; sum=15
        "15",
        "[1, 1, 2, 2, 3, 3]",
        // flatMap → [1,10,2,20,3,30]; map [x,x]; length → six 2s; sum=12
        "12",
    ]);
}

#[test]
fn test_ffi_string_argument_read_through_lin_h() {
    // A foreign function receives a `String` as a pointer to the runtime string header; the
    // `LinString` in `lin.h` must describe that layout (len and inline bytes).
    let ws = workspace_root();
    let lin_bin = lin_bin();
    if !lin_bin.exists() {
        eprintln!("SKIP: lin binary not built; run `cargo build -p lin` first");
        return;
    }
    let c_src = scratch("ffi_lin_h_str.c");
    let obj = scratch("ffi_lin_h_str.o");
    let lib = scratch("ffi_lin_h_str.a");
    let lin_src = scratch("ffi_lin_h_str.lin");
    let bin = scratch("ffi_lin_h_str");
    std::fs::write(&c_src, concat!(
        "#include \"lin.h\"\n",
        "int32_t lin_h_str_len(const LinString *s) { return (int32_t)s->len; }\n",
        "int32_t lin_h_str_sum(const LinString *s) {\n",
        "  int32_t t = 0;\n",
        "  for (uint32_t i = 0; i < s->len; i++) t += s->data[i];\n",
        "  return t;\n",
        "}\n",
    )).unwrap();
    let cc = Command::new("cc")
        .args(["-c", "-I", ws.join("crates/lin-runtime").to_str().unwrap(),
               c_src.to_str().unwrap(), "-o", obj.to_str().unwrap()])
        .status();
    if cc.map(|s| !s.success()).unwrap_or(true) {
        eprintln!("SKIP: failed to compile C library");
        return;
    }
    let ar = Command::new("ar").args(["rcs", lib.to_str().unwrap(), obj.to_str().unwrap()]).status();
    if ar.map(|s| !s.success()).unwrap_or(true) {
        eprintln!("SKIP: failed to create static archive");
        return;
    }
    std::fs::write(&lin_src, concat!(
        "import { print } from \"std/io\"\n",
        "import { toString } from \"std/string\"\n",
        "import foreign \"{LIB}\"\n",
        "  val lin_h_str_len: (String) => Int32\n",
        "  val lin_h_str_sum: (String) => Int32\n",
        "print(toString(lin_h_str_len(\"hello, world\")))\n",
        "print(toString(lin_h_str_sum(\"AB\")))\n",
    ).replace("{LIB}", &format!("target/{}", lib.file_name().unwrap().to_str().unwrap()))).unwrap();
    let compile = Command::new(&lin_bin)
        .args(["build", lin_src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to run lin build");
    assert!(compile.status.success(), "lin build failed: {}", String::from_utf8_lossy(&compile.stderr));
    let run_out = Command::new(&bin).output().expect("failed to run ffi binary");
    assert!(run_out.status.success());
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    assert_eq!(stdout.lines().collect::<Vec<_>>(), vec!["12", "131"]);
    for f in [&c_src, &obj, &lib, &lin_src, &bin] {
        let _ = std::fs::remove_file(f);
    }
}

#[test]
fn test_ffi_string_return_type_rejected() {
    // `String` is argument-only in a foreign signature; the checker must reject it as a return.
    let out = run_expect_err(r#"
import foreign "target/does_not_matter.a"
  val make_text: (Int32) => String
"#);
    assert!(out.contains("illegal FFI type") && out.contains("String (argument only)"), "{out}");
}

#[test]
fn test_concrete_string_into_json_var_loop() {
    // Regression: reassigning a fresh CONCRETE value (toString -> String) into an AnyVal/union
    // `var` inside a loop boxes the value via Coerce, producing a transient TaggedVal* shell.
    // The LocalSet store path used to clone that box for the global/cell AND for the result
    // but never freed the transient shell, leaking ~36 bytes per iteration. The fix frees the
    // shell (FreeBoxShell) after both clones. This asserts correctness: the var must hold the
    // last assigned value and the program must not crash (no use-after-free / double-free).
    let out = run(r#"import { range, for } from "std/iter"
import { toString } from "std/string"
import { print } from "std/io"

var last: AnyVal = ""
range(0, 5).for(i => last = toString(i))
print(toString(last))
"#);
    assert_eq!(out, vec!["4"]);
}

#[test]
fn test_string_not_assignable_to_literal() {
    // A plain String value is NOT assignable to a singleton literal type (load-bearing reject).
    let err = run_expect_err(r#"import { print } from "std/io"
type Tag = "ok"
val s: String = "ok"
val t: Tag = s
print("x")
"#);
    assert!(err.contains("ok") && (err.contains("Expected") || err.contains("String")),
        "expected a literal-type rejection, got:\n{}", err);
}

#[test]
fn test_literal_assignable_to_string() {
    // A literal-typed value widens to String (ADR-010 rule 2).
    let out = run(r#"import { print } from "std/io"
type Tag = "ok"
val t: Tag = "ok"
val s: String = t
print(s)
"#);
    assert_eq!(out, vec!["ok"]);
}

// ADR-036: `replace` is a TEST-ONLY mock. In a normal `lin build` program (this harness writes a
// `.lin`, not a `.test.lin`) it must be a hard compile error — a shipped binary must never silently
// swap a real import. The positive cases (mocking user modules + stdlib, internal call-sites seeing
// the mock, spies, val mocks, type-drift rejection) are exercised end-to-end by `lin test` over
// `crates/lin/tests/replace_mocking/*.test.lin` and under ASan in the CI example-suite leg.
#[test]
fn test_replace_rejected_in_non_test_program() {
    let err = run_expect_err(
        r#"import { print } from "std/io"
import { readFile } from "std/fs"
replace readFile = (path: String): AnyVal => "mock"
print(readFile("x"))
"#,
    );
    assert!(
        err.contains("`replace` is only allowed in a `*.test.lin`"),
        "expected test-only rejection, got:\n{}",
        err
    );
}

#[test]
fn test_replace_inline_lowered_exports_rejected() {
    let cases = [
        ("std/iter", "reduce", "<T, U>(arr: T[], init: U, f: (U, T, Int32) => U): U => init"),
        ("std/iter", "map", "<T, U>(arr: T[], f: (T) => U): U[] => []"),
        ("std/array", "length", "(x: AnyVal): Int32 => 0"),
    ];
    for (module, name, mock) in cases {
        let (ok, out) = check_test_lin(&format!("import {{ {name} }} from \"{module}\"\nreplace {name} = {mock}\n"));
        assert!(
            !ok && out.contains(&format!("`{name}` from `{module}` is lowered inline")),
            "{module} {name}: got:\n{out}"
        );
    }
}

#[test]
fn test_replace_stream_only_redirected_exports_allowed() {
    // Redirected only for a Stream receiver (#89), so arrays can mock them: each gets a type-correct body.
    let cases = [
        ("intersperse", "<T>(src: T[] | Iterator | Stream, sep: T): T[] => []"),
        ("dedup", "<T>(src: T[] | Iterator | Stream): T[] => []"),
        ("zipWith", "<A, B, C>(a: A[] | Stream, b: B[], f: (A, B) => C): C[] => []"),
        ("take", "<T>(arr: T[] | Iterator | Stream, n: Int32): T[] => []"),
        ("drop", "<T>(arr: T[] | Iterator | Stream, n: Int32): T[] => []"),
        ("takeWhile", "<T>(arr: T[] | Iterator | Stream, f: (T, Int32) => Boolean): T[] => []"),
        ("dropWhile", "<T>(arr: T[] | Iterator | Stream, f: (T, Int32) => Boolean): T[] => []"),
        ("sliding", "<T>(src: T[] | Iterator | Stream, size: Int32): T[][] => []"),
        ("pairwise", "<T>(src: T[] | Iterator | Stream): [T, T][] => []"),
        ("flatten", "<T>(arr: T[][]): T[] => []"),
    ];
    for (name, mock) in cases {
        let (ok, out) = check_test_lin(&format!("import {{ {name} }} from \"std/iter\"\nreplace {name} = {mock}\n"));
        assert!(ok, "{name} should be mockable:\n{out}");
    }
}

#[test]
fn test_replace_stream_receiver_call_of_mocked_export_rejected() {
    let (ok, out) = check_test_lin(
        "import { dedup, count, take } from \"std/iter\"\nreplace dedup = <T>(src: T[] | Iterator | Stream): T[] => []\nval s = count(0).take(3).dedup()\n",
    );
    assert!(
        !ok && out.contains("`dedup` is mocked in this test, but calls on a Stream use the built-in lazy version"),
        "got:\n{out}"
    );
}

#[test]
fn test_replace_find_map_covers_its_overloads() {
    let (ok, out) = check_test_lin(
        "import { findMap } from \"std/iter\"\nreplace findMap = <T, U>(arr: T[] | Iterator | Stream, f: (T, Int32) => U | Null): U | Null => null\n",
    );
    assert!(ok, "got:\n{out}");
}

#[test]
fn test_replace_stream_call_of_mocked_overloaded_export_rejected() {
    let (ok, out) = check_test_lin(
        "import { flatten, repeat, take } from \"std/iter\"\nreplace flatten = <T>(arr: T[][]): T[] => []\nval s = repeat([1]).take(3).flatten()\n",
    );
    assert!(
        !ok && out.contains("`flatten` is mocked in this test, but calls on a Stream use the built-in lazy version"),
        "got:\n{out}"
    );
}

#[test]
fn test_replace_ordinary_std_iter_export_still_allowed() {
    let (ok, out) = check_test_lin(
        "import { repeat } from \"std/iter\"\nreplace repeat = <T>(value: T, n: Int32 = -1): Stream => repeat(value, n)\n",
    );
    assert!(!out.contains("lowered inline"), "repeat wrongly rejected:\n{out}");
    let _ = ok;
}

#[test]
fn test_string_interpolation_in_loop_does_not_grow_stack() {
    let out = run(INTERP_LOOP_SRC);
    assert_eq!(out, vec!["0"]);
}

#[test]
fn test_string_interpolation_parts_alloca_only_in_entry_block() {
    let ir = build_ir(INTERP_LOOP_SRC);
    let mut offenders = Vec::new();
    let mut fn_name = String::new();
    let mut in_entry = false;
    let mut labels_seen = 0;
    for line in ir.lines() {
        if line.starts_with("define ") {
            fn_name = line.to_string();
            in_entry = true;
            labels_seen = 0;
        } else if line.starts_with('}') {
            in_entry = false;
        } else if !line.starts_with(' ') && line.trim_end().ends_with(':') {
            labels_seen += 1;
            in_entry = labels_seen == 1;
        } else if !in_entry && line.contains("= alloca ") && line.contains("bldn_parts") {
            offenders.push(format!("{fn_name}\n  {line}"));
        }
    }
    assert!(offenders.is_empty(), "bldn_parts alloca outside entry block:\n{}", offenders.join("\n"));
}

#[test]
fn test_substr_fuse_soundness_escape_disqualifies() {
    // Soundness: if the substring result ESCAPES (used outside map-key positions),
    // fusion must NOT fire — the full LinString must be preserved and printed correctly.
    let output = run(r#"import { print } from "std/io"
import { substring } from "std/string"
import { while } from "std/iter"
var counts: { String: Int64 } = {}
var i = 0
var last = ""
while(() =>
  if i >= 4 then
    false
  else
    val key = substring("ACGT", i, i + 1)
    last = key
    val cur = counts[key]
    counts[key] = if cur == null then 1i64 else cur + 1i64
    i = i + 1
    true
)
print(last)
"#);
    // last should be "T" (the final character)
    assert_eq!(output, vec!["T"]);
}

#[test]
fn test_substr_fuse_soundness_value_use_disqualifies() {
    // Soundness regression: a substring STORED AS A MAP VALUE (not a key) must NOT be
    // fused — the materialized LinString is what gets stored. The original pass only
    // checked the KEY operand of IndexSet, so `m[k] = substring(...)` mis-fused the value
    // and stored an empty/undefined string. This locks that fix.
    let output = run(r#"import { print } from "std/io"
import { substring } from "std/string"
val s = "HELLOWORLD"
var m: { String: String | Null } = {}
m["k"] = substring(s, 0, 5)
val got = m["k"]
print(got)
"#);
    assert_eq!(output, vec!["HELLO"]);
}

#[test]
fn test_anyval_key_non_int_non_string_key_is_null() {
    // Float / Bool / Null keys match nothing: `Null`, never a `LinString*` read of their bits.
    // Unsigned int keys still index arrays.
    let output = run_rc_strict(r#"import { print } from "std/io"
val get = (j: AnyVal, k: AnyVal): AnyVal => j[k]
print("${ get({ "a": 1 }, 1.5) }")
print("${ get({ "a": 1 }, true) }")
print("${ get({ "a": 1 }, null) }")
print("${ get([5, 6], 1.5) }")
val u: UInt8 = 1
print("${ get([5, 6], u) }")
"#);
    assert_eq!(output, vec!["null", "null", "null", "null", "6"]);
}

#[test]
fn test_rest_binding_interpolation_non_scalar() {
    // Issue #98 companion: string/record array rest and object rest through interpolation,
    // toString and print.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
val [h3, ...t3] = ["a", "b", "c"]
print("${t3}")
print(toString(t3))
val [h4, ...t4] = [{"k": 1}, {"k": 2}, {"k": 3}]
print("${t4}")
val { "a": x, ...rest } = { "a": 1, "b": 2, "c": "z" }
print("${rest}")
print(toString(rest))
"#);
    assert_eq!(
        output,
        vec![
            r#"["b", "c"]"#, r#"["b", "c"]"#, r#"[{"k": 2}, {"k": 3}]"#,
            r#"{"b": 2, "c": "z"}"#, r#"{"b": 2, "c": "z"}"#,
        ]
    );
}

/// #197: only the escapes in spec 2.5.1 are accepted; everything else is a diagnostic.
#[test]
fn test_invalid_string_escapes_rejected() {
    for (lit, msg) in [
        (r#""[\q]""#, "unknown escape sequence `\\q`"),
        (r#""[\x41]""#, "unknown escape sequence `\\x`"),
        (r#""C:\path""#, "unknown escape sequence `\\p`"),
        (r#""[\u0041]""#, "invalid unicode escape: expected `\\u{HHHH}`"),
        (r#""[\u{110000}]""#, "invalid unicode escape `\\u{110000}`"),
        (r#""[\u{zz}]""#, "invalid unicode escape `\\u{zz}`"),
        (r#""[\u{}]""#, "invalid unicode escape `\\u{}`"),
        (r#""[\u{41]""#, "unterminated unicode escape"),
    ] {
        let err = run_expect_err(&format!("import {{ print }} from \"std/io\"\nprint({lit})\n"));
        assert!(err.contains(msg), "literal {lit}: expected `{msg}`, got:\n{err}");
    }
}

/// Diagnostics from inside a `${ ... }` interpolation (a bad escape in a nested string, a malformed
/// expression, a second expression) used to be dropped with the sub-parser: the expression compiled
/// to `null` and the program printed `null` instead of failing.
#[test]
fn test_interpolation_errors_are_reported() {
    for (interp, msg) in [
        (r#""A ${"a\u0001b"} B""#, "invalid unicode escape"),
        (r#""A ${"x\qy"} B""#, "unknown escape sequence `\\q`"),
        (r#""A ${1 +} B""#, "something is missing after `+`"),
        (r#""A ${} B""#, "unexpected token"),
        (r#""A ${1 2} B""#, "holds exactly one expression"),
    ] {
        let err = run_expect_err(&format!("import {{ print }} from \"std/io\"\nprint({interp})\n"));
        assert!(err.contains(msg), "interpolation {interp}: expected `{msg}`, got:\n{err}");
    }
}

// #369: a Stream used ONCE inside the argument of an overloaded AnyVal wrapper (`toString`,
// `length`) must not be counted as consumed twice (the retried argument inference used to leave
// the first attempt's consumption behind).
#[test]
fn test_stream_single_use_in_tostring_length_arg_accepted() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { take, repeat } from "std/iter"
val a = repeat("cd", 2)
print(toString(a.take(5)))
val b = repeat("cd", 2)
print(length(b.take(5)))
val d = repeat("cd", 2)
print("${toString(d.take(5))}")
"#;
    let (ok, out) = check_source(src);
    assert!(ok, "single use inside toString/length arg must type-check:\n{}", out);
}

#[test]
fn test_stream_reuse_after_tostring_arg_still_rejected() {
    // Real reuse stays rejected through every wrapper shape that used to double-count.
    let prelude = r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { take, repeat } from "std/iter"
val a = repeat("cd", 2)
"#;
    for use_twice in [
        "print(toString(a.take(5)))\nprint(toString(a.take(5)))\n",
        "print(length(a.take(5)))\nprint(length(a.take(5)))\n",
        "print(\"${toString(a.take(5))}\")\nprint(\"${toString(a.take(5))}\")\n",
    ] {
        let src = format!("{prelude}{use_twice}");
        let (ok, out) = check_source(&src);
        assert!(!ok, "real reuse must still be rejected:\n{src}\n{out}");
        assert!(out.contains("used after it was consumed"), "{src}\n{out}");
    }
}

// ADR-010: `is` with a string/integer literal type narrows a `String`/`Int32` (or `String | X`)
// to the literal(s), and the runtime test compares the VALUE (a literal type has no tag of its own).
#[test]
fn test_is_literal_type_narrows_string() {
    let out = run(r#"
import { print } from "std/io"
type StopId = "r" | "o" | "y" | "g" | "b" | "v"
val viaIf = (c: String): StopId | Null => if c is StopId then c else null
val viaMatch = (c: String): StopId | Null =>
  return match c
    is StopId => c
    else => null
val viaLit = (c: String): StopId | Null =>
  return match c
    is "r" => c
    is "o" => c
    else => null
val ifLit = (c: String): StopId | Null => if c is "g" then c else null
val nullable = (c: String | Null): StopId | Null => if c is StopId then c else null
val asBool = (c: String): Boolean => c is StopId
val litBool = (c: String): Boolean => c is "rb"
val intLit = (n: Int32): Boolean => n is 3
print(viaIf("r"))
print(viaIf("x"))
print(viaMatch("o"))
print(viaMatch("x"))
print(viaLit("o"))
print(viaLit("y"))
print(ifLit("g"))
print(ifLit("r"))
print(nullable(null))
print(nullable("y"))
print(nullable("q"))
print(asBool("b"))
print(asBool("x"))
print(litBool("rb"))
print(litBool("r"))
print(intLit(3))
print(intLit(4))
"#);
    assert_eq!(
        out,
        vec![
            "r", "null", "o", "null", "o", "null", "g", "null", "null", "y", "null", "true", "false", "true",
            "false", "true", "false",
        ]
    );
}

// #518: `compile` leaked every compiled pattern (`Box::leak`). A `Regex` is now a refcounted
// `TAG_HANDLE`: compiling in a loop (and sharing a pattern with a worker) must not grow live
// allocations, and a pattern stays usable while any value still refers to it.
#[test]
fn test_regex_handles_are_freed() {
    let out = run(r##"import { print } from "std/io"
import { toString } from "std/string"
import { compile, isMatch, replace } from "std/regex"
import { map } from "std/iter"

val mk = (p: String) => compile(p)
val res = ["a+", "[0-9]+", "x"].map(p => mk(p))
val r0 = res[0]
if r0 is Error then print("bad") else print(toString(isMatch(r0, "baaa")))
val r1 = res[1]
if r1 is Error then print("bad") else print(replace(r1, "a1b22", "#"))
val bad = compile("(")
if bad is Error then print("error") else print("unexpected")
"##);
    assert_eq!(out, vec!["true", "a#b22", "error"]);
    let prog = |n: u32| format!(r#"import {{ compile, isMatch }} from "std/regex"
import {{ range, for }} from "std/iter"
import {{ worker, request, close }} from "std/async"

range(0, {n}).for(i =>
  val re = compile("(?P<w>[a-z]+)[0-9]*")
  return if re is Error then null else isMatch(re, "ab12")
)
range(0, {n}).for(i => compile("("))
val shared = compile("[0-9]+")
if shared is Error then null else
  val w = worker(s => isMatch(shared, s), () => null)
  range(0, {n}).for(i => request(w, "a1"))
  close(w)
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(5), "regex_handles_a"),
        live_allocs_with_leak_runtime(&prog(200), "regex_handles_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with compile count ({a} -> {b}): regex handle leak");
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_strings_1() {
    run_cases(&[
        ("test_interpolation_many_parts_and_long_floats", r####"import { print } from "std/io"
import { toString } from "std/string"

val big: Float64 = 1.7976931348623157e308
val tiny: Float64 = 5.0e-324
val k: Int32 = 7
val s = "${k}${big}${k}${tiny}${big}${tiny}${k}${big}${k}${tiny}${k}${k}${k}${k}${k}${k}${k}${k}${k}${k}"
val t = "${toString(k)}${toString(big)}${toString(k)}${toString(tiny)}${toString(big)}${toString(tiny)}${toString(k)}${toString(big)}${toString(k)}${toString(tiny)}7777777777"
print(toString(s == t))
"####, &["true"]),
        ("test_string_interpolation", r####"import { print } from "std/io"

val name = "Bob"
val age = 42
print("Hello ${name}, age ${age}")
"####, &["Hello Bob, age 42"]),
        ("test_string_literal_eq_inline", r####"import { print } from "std/io"
import { toString } from "std/string"

val parts: String[] = ["", "xyz"]
val dyn = (head: String, tail: String): String => "${head}${tail}"

print(toString(dyn("", "") == ""))
print(toString(dyn("", "a") == ""))
print(toString(dyn("", "") != ""))
print(toString(dyn("", "a") == "a"))
print(toString("a" == dyn("", "a")))
print(toString(dyn("", "a") != "a"))
print(toString(dyn("", "") == "a"))
print(toString(dyn("", "az") == "a"))
print(toString(dyn("", "~") == "a"))
print(toString(dyn("~", "") == "a"))
print(toString(dyn("abc", "defg") == "abcdefg"))
print(toString("abcdefg" == dyn("abc", "defg")))
print(toString(dyn("abc", "defg") != "abcdefg"))
print(toString(dyn("abc", "def") == "abcdefg"))
print(toString(dyn("abc", "defgz") == "abcdefg"))
print(toString(dyn("abc", "def~") == "abcdefg"))
print(toString(dyn("~", "bcdefg") == "abcdefg"))
print(toString(dyn("abcd", "efgh") == "abcdefgh"))
print(toString("abcdefgh" == dyn("abcd", "efgh")))
print(toString(dyn("abcd", "efgh") != "abcdefgh"))
print(toString(dyn("abcd", "efg") == "abcdefgh"))
print(toString(dyn("abcd", "efghz") == "abcdefgh"))
print(toString(dyn("abcd", "efg~") == "abcdefgh"))
print(toString(dyn("~", "bcdefgh") == "abcdefgh"))
print(toString(dyn("abcd", "efghi") == "abcdefghi"))
print(toString("abcdefghi" == dyn("abcd", "efghi")))
print(toString(dyn("abcd", "efghi") != "abcdefghi"))
print(toString(dyn("abcd", "efgh") == "abcdefghi"))
print(toString(dyn("abcd", "efghiz") == "abcdefghi"))
print(toString(dyn("abcd", "efgh~") == "abcdefghi"))
print(toString(dyn("~", "bcdefghi") == "abcdefghi"))
print(toString(dyn("abcdefgh", "ijklmnop") == "abcdefghijklmnop"))
print(toString("abcdefghijklmnop" == dyn("abcdefgh", "ijklmnop")))
print(toString(dyn("abcdefgh", "ijklmnop") != "abcdefghijklmnop"))
print(toString(dyn("abcdefgh", "ijklmno") == "abcdefghijklmnop"))
print(toString(dyn("abcdefgh", "ijklmnopz") == "abcdefghijklmnop"))
print(toString(dyn("abcdefgh", "ijklmno~") == "abcdefghijklmnop"))
print(toString(dyn("~", "bcdefghijklmnop") == "abcdefghijklmnop"))
print(toString(dyn("abcdefgh", "ijklmnopq") == "abcdefghijklmnopq"))
print(toString("abcdefghijklmnopq" == dyn("abcdefgh", "ijklmnopq")))
print(toString(dyn("abcdefgh", "ijklmnopq") != "abcdefghijklmnopq"))
print(toString(dyn("abcdefgh", "ijklmnop") == "abcdefghijklmnopq"))
print(toString(dyn("abcdefgh", "ijklmnopqz") == "abcdefghijklmnopq"))
print(toString(dyn("abcdefgh", "ijklmnop~") == "abcdefghijklmnopq"))
print(toString(dyn("~", "bcdefghijklmnopq") == "abcdefghijklmnopq"))
print(toString(dyn("abcdefghijklmnopqrst", "uvwxyz0123456789ABCD") == "abcdefghijklmnopqrstuvwxyz0123456789ABCD"))
print(toString("abcdefghijklmnopqrstuvwxyz0123456789ABCD" == dyn("abcdefghijklmnopqrst", "uvwxyz0123456789ABCD")))
print(toString(dyn("abcdefghijklmnopqrst", "uvwxyz0123456789ABCD") != "abcdefghijklmnopqrstuvwxyz0123456789ABCD"))
print(toString(dyn("abcdefghijklmnopqrst", "uvwxyz0123456789ABC") == "abcdefghijklmnopqrstuvwxyz0123456789ABCD"))
print(toString(dyn("abcdefghijklmnopqrst", "uvwxyz0123456789ABCDz") == "abcdefghijklmnopqrstuvwxyz0123456789ABCD"))
print(toString(dyn("abcdefghijklmnopqrst", "uvwxyz0123456789ABC~") == "abcdefghijklmnopqrstuvwxyz0123456789ABCD"))
print(toString(dyn("~", "bcdefghijklmnopqrstuvwxyz0123456789ABCD") == "abcdefghijklmnopqrstuvwxyz0123456789ABCD"))
print(toString(dyn("héllo ", "wörld ✓") == "héllo wörld ✓"))
print(toString("héllo wörld ✓" == dyn("héllo ", "wörld ✓")))
print(toString(dyn("héllo ", "wörld ✓") != "héllo wörld ✓"))
print(toString(dyn("héllo ", "wörld ") == "héllo wörld ✓"))
print(toString(dyn("héllo ", "wörld ✓z") == "héllo wörld ✓"))
print(toString(dyn("héllo ", "wörld ~") == "héllo wörld ✓"))
print(toString(dyn("~", "éllo wörld ✓") == "héllo wörld ✓"))
print(toString(dyn("日", "本語") == "日本語"))
print(toString("日本語" == dyn("日", "本語")))
print(toString(dyn("日", "本語") != "日本語"))
print(toString(dyn("日", "本") == "日本語"))
print(toString(dyn("日", "本語z") == "日本語"))
print(toString(dyn("日", "本~") == "日本語"))
print(toString(dyn("~", "本語") == "日本語"))
"####, &["true", "false", "false", "true", "true", "false", "false", "false", "false", "false", "true", "true", "false", "false", "false", "false", "false", "true", "true", "false", "false", "false", "false", "false", "true", "true", "false", "false", "false", "false", "false", "true", "true", "false", "false", "false", "false", "false", "true", "true", "false", "false", "false", "false", "false", "true", "true", "false", "false", "false", "false", "false", "true", "true", "false", "false", "false", "false", "false", "true", "true", "false", "false", "false", "false", "false"]),
        ("test_string_comparison", r####"import { print } from "std/io"
import { toString } from "std/string"

print(toString("a" < "b"))
print(toString("b" < "a"))
print(toString("abc" <= "abc"))
print(toString("z" > "a"))
"####, &["true", "false", "true", "true"]),
        ("nested_self_call_not_tail_interpolation", r####"import { print } from "std/io"
val g = (n: Int32): String => if n == 0 then "z" else "${g(n - 1)}${n}"
print(g(2))
val h = (n: Int32): String =>
  return match n
    is 0 => "z"
    else => "[${h(n - 1)}|${n}]"
print(h(2))
"####, &["z12", "[[z|1]|2]"]),
        ("test_valid_string_escapes_accepted", r####"import { print } from "std/io"
print("a\tb\\c\"d\u{41}\$x")
print("${1 + 1}\u{1F600}")
"####, &["a\tb\\c\"dA$x", "2😀"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_strings_2() {
    run_cases(&[
        ("test_single_character_substrings_behave_as_ordinary_strings", r####"
import { print } from "std/io"
import { toString, substring, at } from "std/string"
val s = "12+345 é"
val a = s.substring(0, 1)
val b = s.substring(2, 3)
val c = s.substring(3, 6)
print(a)
print(b)
print(c)
print("${a}${b}${c}")
print(toString(a == s.at(0)))
print(toString(substring(s, 1, 2) == "2"))
print(toString(s.substring(3, 3) == ""))
print(substring(s, 7, 8))
"####, &["1", "+", "345", "1+345", "true", "true", "true", "é"]),
        ("test_string_literal_pattern", r####"import { print } from "std/io"

val greet = (name: String): String =>
  return match name
    is "Dave" => "Big Dave!"
    is String => "Hello ${name}"

print(greet("Dave"))
print(greet("Bob"))
"####, &["Big Dave!", "Hello Bob"]),
        ("test_interp_with_expressions", r####"import { print } from "std/io"

val x = 10
val y = 20
print("sum = ${x + y}")
print("cond = ${if x > 5 then "big" else "small"}")
"####, &["sum = 30", "cond = big"]),
        ("test_yaml_parse_and_stringify", r####"import { print } from "std/io"
import { toString } from "std/string"
import { parse, stringify } from "std/yaml"

val doc = parse("name: Bob\nage: 30\n")
print(doc["name"])
print(toString(doc["age"]))
val back = parse(stringify(doc))
print(back["name"])
"####, &["Bob", "30", "Bob"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_strings_3() {
    run_cases(&[
        ("test_single_byte_substring_bytes_behave_as_ordinary_strings", r####"
import { print } from "std/io"
import { toString, substringBytes } from "std/string"
import { length } from "std/array"
val s = "2+3é"
val plus = s.substringBytes(1, 2)
val two = s.substringBytes(0, 1)
val empty = s.substringBytes(2, 2)
print(plus)
print("${two}${plus}${s.substringBytes(2, 3)}")
print(toString(plus == "+"))
print(toString(length(empty)))
print(toString(substringBytes(s, 3, 5) == "é"))
"####, &["+", "2+3", "true", "0", "true"]),
        ("test_stdlib_string_extended", r####"import { print } from "std/io"
import { toString } from "std/string"

import { contains, startsWith, endsWith, split, join, replace } from "std/string"

print(toString("hello world".contains("world")))
print(toString("hello".startsWith("hel")))
print(toString("hello".endsWith("xyz")))

val parts = "a,b,c".split(",")
print(parts.join("-"))
print("foo bar".replace("bar", "baz"))
"####, &["true", "true", "false", "a-b-c", "foo baz"]),
        // A UInt64 with the high bit set (>= 2^63) must compare UNSIGNED and stringify UNSIGNED.
        // The compare predicate selection forced signed predicates for any 64-bit operand, so a
        // UInt64 >= 2^63 compared as negative; direct stringification routed UInt64 through the
        // signed lin_int_to_string. Both now treat UInt64 as unsigned.
        ("test_uint64_high_bit_compare_and_stringify", r####"import { print } from "std/io"
import { toString } from "std/string"

val big: UInt64 = 18446744073709551615
val mid: UInt64 = 9223372036854775808
val one: UInt64 = 1

print(toString(big > one))     // true  (was false: big read as -1)
print(toString(mid > one))     // true  (was false: mid read as i64::MIN)
print(toString(one < mid))     // true
print(toString(mid >= mid))    // true
print(toString(mid))           // 9223372036854775808 (was -9223372036854775808)
print(toString(big))           // 18446744073709551615 (was -1)
"####, &["true", "true", "true", "true", "9223372036854775808", "18446744073709551615"]),
    ]);
}

const SUBSTRING_PARSE_SRC: &str = r##"import { print } from "std/io"
import { substring } from "std/string"
import { parseInt32, parseInt64, parseUInt8, parseUInt16, parseUInt32, parseUInt64, parseFloat32, parseFloat64, tryParseInt32, tryParseInt64, tryParseUInt8, tryParseUInt16, tryParseUInt32, tryParseUInt64, tryParseFloat32, tryParseFloat64 } from "std/number"
import { for } from "std/iter"

val inputs = ["12345", "-42", "  7  ", "+9", "", "0", "007", "2147483647", "2147483648", "-2147483649", "99999999999", "18446744073709551616", "1.5e3", "x12y", "1 2", "日本123語", "é42é", "255", "256", "65536", "3.14abc", "nan"]
val bounds = [-9, -3, -1, 0, 1, 2, 3, 5, 8, 100]
inputs.for(s =>
  bounds.for(i =>
    bounds.for(j =>
      val int32 = if tryParseInt32(substring(s, i, j)) == null then "-" else "${parseInt32(substring(s, i, j))}"
      val int64 = if tryParseInt64(substring(s, i, j)) == null then "-" else "${parseInt64(substring(s, i, j))}"
      val uint8 = if tryParseUInt8(substring(s, i, j)) == null then "-" else "${parseUInt8(substring(s, i, j))}"
      val uint16 = if tryParseUInt16(substring(s, i, j)) == null then "-" else "${parseUInt16(substring(s, i, j))}"
      val uint32 = if tryParseUInt32(substring(s, i, j)) == null then "-" else "${parseUInt32(substring(s, i, j))}"
      val uint64 = if tryParseUInt64(substring(s, i, j)) == null then "-" else "${parseUInt64(substring(s, i, j))}"
      val float32 = if tryParseFloat32(substring(s, i, j)) == null then "-" else "${parseFloat32(substring(s, i, j))}"
      val float64 = if tryParseFloat64(substring(s, i, j)) == null then "-" else "${parseFloat64(substring(s, i, j))}"
      print("${int32} ${int64} ${uint8} ${uint16} ${uint32} ${uint64} ${float32} ${float64}")
    )
  )
)
"##;

#[test]
fn test_parsing_a_substring_in_place_matches_parsing_the_copy() {
    let fused = run(SUBSTRING_PARSE_SRC);
    let copied = run_env(SUBSTRING_PARSE_SRC, &[("LIN_NO_PARSE_RANGE_FUSE", "1")]);
    assert_eq!(fused.len(), 22 * 10 * 10);
    assert_eq!(fused, copied);
    assert_eq!(fused[3 * 100], "- - - - - - - -");
    assert!(fused.iter().any(|l| l.starts_with("12345 12345 ")));
}

#[test]
fn test_substring_try_parse_is_fused_and_keeps_null() {
    let src = r#"import { print } from "std/io"
import { substring } from "std/string"
import { tryParseInt32, tryParseFloat64 } from "std/number"
val s = "ab -12 2.5"
val show = (i: Int32, j: Int32): Null =>
  print("${tryParseInt32(substring(s, i, j))} ${tryParseFloat64(substring(s, i, j))}")
show(3, 6)
show(0, 2)
show(7, 10)
show(-3, 99)
"#;
    let ir = build_ir(src);
    assert!(ir.contains("lin_pair_try_parse_int32_range"), "the substring should be parsed in place");
    assert!(ir.contains("lin_pair_try_parse_float64_range"), "the substring should be parsed in place");
    assert_eq!(run(src), vec!["-12 -12.0", "null null", "null 2.5", "null 2.5"]);
}

#[test]
fn test_substring_parse_fuses_only_when_the_substring_has_no_other_use() {
    let fused = build_ir(r#"import { print } from "std/io"
import { substring } from "std/string"
import { parseInt32 } from "std/number"
val s = "abc123def"
print("${parseInt32(substring(s, 3, 6))}")
"#);
    assert!(fused.contains("lin_parse_int32_range"), "the substring should be parsed in place");
    let kept = build_ir(r#"import { print } from "std/io"
import { substring } from "std/string"
import { parseInt32 } from "std/number"
val s = "abc123def"
val part = substring(s, 3, 6)
print("${parseInt32(part)} ${part}")
"#);
    assert!(!kept.contains("lin_parse_int32_range"), "a substring that is also used must still be built");
    assert_eq!(
        run(r#"import { print } from "std/io"
import { substring } from "std/string"
import { parseInt32 } from "std/number"
val s = "abc123def"
val part = substring(s, 3, 6)
print("${parseInt32(part)} ${part} ${parseInt32(substring(s, 3, 5))}")
"#),
        vec!["123 123 12"]
    );
}

#[test]
fn test_pad_counts_code_points_and_repeats_the_pad() {
    let out = run(r#"
import { print } from "std/io"
import { padStart, padEnd } from "std/string"

print(padStart("7", 4, "0"))
print(padEnd("é", 4, "日本"))
print(padStart("🙂", 6, "a-é"))
print(padEnd("abc", 2))
print(padStart("", 3))
print(padEnd("x", 5, ""))
"#);
    assert_eq!(out, vec!["0007", "é日本日", "a-éa-🙂", "abc", "   ", "x"]);
}

#[test]
fn test_pad_allocates_only_its_result() {
    let program = |n: u32| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ padStart, padEnd }} from "std/string"
import {{ length }} from "std/array"

var total = 0
val words = ["a", "bc"]
range(0, {n}).for(i => total = total + length(padStart(words[i % 2], 12, "0")) + length(padEnd(words[i % 2], 12)))
print(total)
"#
        )
    };
    let Some((_, small)) = leak_counts_with_leak_runtime_env(&program(1000), "pad_small", &[]) else { return };
    let (_, large) = leak_counts_with_leak_runtime_env(&program(2000), "pad_large", &[]).unwrap();
    assert!(large - small <= 2100, "two pads per iteration allocated {} times in 1000 iterations", large - small);
}

const ALIASED_APPEND_SRC: &str = r##"import { print } from "std/io"
import { range, for, reduce, length, map } from "std/iter"
import { push } from "std/array"
import { toString } from "std/string"

type R = { "s": String }

val keep: String[] = []
val byName: { String: Int32 } = {}

val suffix = (p: String): String => "${p}!"
val store = (p: String) => keep.push(p)
val hold = (p: String) => () => p

val vars = () =>
  var s = "é"
  val t = s
  s = "${s}a"
  val u = s
  s = "${s}b"
  keep.push(s)
  s = "${s}c"
  val r: R = { "s": s }
  s = "${s}d"
  val f = hold(s)
  s = "${s}e"
  val c = s
  val g = () => c
  s = "${s}€"
  byName[s] = 1
  s = "${s}g"
  store(s)
  s = "${s}h"
  val v = suffix(s)
  val l = [s, s]
  s = "${s}${s}"
  s = "x${s}"
  print("${t} ${u} ${r["s"]} ${f()} ${g()} ${v} ${l[0]} ${l[1]}")
  print("${s} ${length(s)}")

val fields = () =>
  var r: R = { "s": "" }
  val held: String[] = []
  range(0, 4).for(i =>
    held.push(r["s"])
    r["s"] = "${r["s"]}${i}"
  )
  val same = r
  r["s"] = "${r["s"]}é"
  print("${held} ${same["s"]} ${length(r["s"])}")

val folds = () =>
  var seed = "s"
  seed = "${seed}0"
  val one = range(0, 4).reduce(seed, (x, i) => "${x}${i}")
  val two = range(0, 4).reduce(seed, (a, i) =>
    if i % 2 == 0 then "${a}${a}" else "${a}.${seed}")
  val three = range(0, 4).reduce("", (acc, i) =>
    if i > 1 then "${acc}${i}" else acc)
  print("${seed} ${one} ${two} ${three}")

val bare = (p: String, k: Int32): String =>
  if k == 0 then p
  else bare("${p}t", k - 1)

val carry = (p: String, q: String, k: Int32): String =>
  if k == 0 then "${p}/${q}"
  else carry("${p}x", p, k - 1)

val back = (p: String, q: String, k: Int32): String =>
  if k == 0 then "${p}/${q}"
  else back("${q}y", q, k - 1)

val sized = (p: String, k: Int32, n: Int32): String =>
  if k == 0 then "${p}:${n}"
  else sized("${p}é", k - 1, length(p))

val tails = () =>
  var s = "q"
  s = "${s}r"
  print("${bare(s, 3)} ${carry(s, s, 3)} ${back(s, s, 3)} ${sized(s, 2, 0)} ${s}")

var g = ""
val bang = (): String =>
  g = "${g}!"
  return "?"

val globals = () =>
  range(0, 3).for(i =>
    keep.push(g)
    g = "${g}${i}${bang()}"
    keep.push(g)
    g = "${g}${g}"
  )
  print(g)

var empty = ""
empty = "${empty}"
empty = "${empty}${empty}"
empty = "${empty}${1}${2.5}${true}"
print(empty)
vars()
fields()
folds()
tails()
globals()
print("${keep}")
print("${byName}")
"##;

const ALIASED_APPEND_OUT: &[&str] = &[
    r##"12.5true"##,
    r##"é éa éabc éabcd éabcde éabcde€gh! éabcde€gh éabcde€gh"##,
    r##"xéabcde€ghéabcde€gh 19"##,
    r##"["", "0", "01", "012"] 0123é 5"##,
    r##"s0 s00123 s0s0.s0s0s0.s0.s0 23"##,
    r##"qrttt qrxxx/qrxx qry/qr qréé:3 qr"##,
    r##"0?0?1?0?0?1?2?0?0?1?0?0?1?2?"##,
    r##"["éab", "éabcde€g", "", "0?", "0?0?", "0?0?1?", "0?0?1?0?0?1?", "0?0?1?0?0?1?2?"]"##,
    r##"{"éabcde€": 1}"##,
];

/// Appending in place must never change a string anything else holds: aliases, containers,
/// closures, records, map keys, parameters, repeated parts, tail calls and module variables.
#[test]
fn test_appending_never_changes_a_string_held_elsewhere() {
    assert_eq!(run(ALIASED_APPEND_SRC), ALIASED_APPEND_OUT);
    assert_eq!(run_rc_exact(ALIASED_APPEND_SRC), ALIASED_APPEND_OUT);
    if let Some(out) = run_asan_case(ALIASED_APPEND_SRC, true, true) {
        assert_eq!(out, ALIASED_APPEND_OUT);
    }
}

const FAULTING_APPEND_SRC: &str = r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { async, await } from "std/async"

var g = "g"

val inLoop = (n: Int32): String =>
  val xs = ["a", "b", "c"]
  var s = "é"
  range(0, n).for(i => s = "${s}${s}${xs[i]}")
  return s

val inTail = (s: String, i: Int32): String =>
  val xs = ["a", "b", "c"]
  return if i == 9 then s
  else inTail("${s}${xs[i]}", i + 1)

val intoGlobal = (n: Int32): String =>
  val xs = ["a", "b", "c"]
  range(0, n).for(i => g = "${g}<${xs[i]}>")
  return g

val show = (r: String | Error) =>
  if r is Error then print("error: ${r["message"]}")
  else print(r)

show(await(async(() => inLoop(3))))
show(await(async(() => inLoop(5))))
show(await(async(() => inTail("", 0))))
print(intoGlobal(2))
print(g)
"##;

#[test]
fn test_fault_in_the_middle_of_an_appending_interpolation() {
    let want: &[&str] = &[
    r##"ééaééabééaééabc"##,
    r##"error: Runtime error: array index 3 out of bounds (len 3)"##,
    r##"error: Runtime error: array index 3 out of bounds (len 3)"##,
    r##"g<a><b>"##,
    r##"g<a><b>"##,
    ];
    assert_eq!(run(FAULTING_APPEND_SRC), want);
    if let Some(out) = run_asan_case(FAULTING_APPEND_SRC, true, true) {
        assert_eq!(out, want);
    }
}

/// How many appends `source` did in place, from the leak-count runtime's report.
fn in_place_appends(source: &str, tag: &str) -> Option<u64> {
    let rt = leak_runtime::fresh_default_runtime();
    let Some(rt) = rt else {
        assert!(
            std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_none_or(|v| v != "1"),
            "leak-count runtime not built (scripts/build-leakcount-runtime.sh)"
        );
        return None;
    };
    let ws = workspace_root();
    let src = scratch(&format!("lin_append_{tag}.lin"));
    let bin = scratch(&format!("lin_append_{tag}"));
    fs::write(&src, source).unwrap();
    let compile = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_RUNTIME_LIB", &rt)
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    let _ = fs::remove_file(&src);
    assert!(compile.status.success(), "compile failed: {}", String::from_utf8_lossy(&compile.stderr));
    let out = Command::new(&bin).output().unwrap();
    let _ = fs::remove_file(&bin);
    assert!(out.status.success(), "binary failed: {}", String::from_utf8_lossy(&out.stderr));
    let err = String::from_utf8_lossy(&out.stderr);
    Some(err.lines().find_map(|l| l.strip_prefix("STRING_APPENDS: ")).map_or(0, |n| n.trim().parse().unwrap()))
}

/// Each accumulating form copies its string at most a few times out of a thousand steps; every other
/// step extends it in place, so building it takes linear time.
#[test]
fn test_accumulating_strings_appends_in_place() {
    let head = r##"import { print } from "std/io"
import { range, for, reduce, length, map } from "std/iter"
import { push } from "std/array"
type R = { "s": String }
"##;
    let forms: &[(&str, &str)] = &[
        ("top_var", r##"var s = ""
range(0, 1000).for(i => s = "${s}l ${i}\n")
print("${length(s)}")
"##),
        ("fn_var", r##"val f = (n: Int32): String =>
  var s = ""
  range(0, n).for(i => s = "${s}l ${i}\n")
  return s
print("${length(f(1000))}")
"##),
        ("closure_var", r##"val f = (n: Int32): String =>
  var s = ""
  val add = (i: Int32) =>
    s = "${s}l ${i}\n"
  range(0, n).for(add)
  add(1)
  return s
print("${length(f(999))}")
"##),
        ("global_fn", r##"var s = ""
val add = (i: Int32) =>
  s = "${s}l ${i}\n"
range(0, 1000).for(i => add(i))
print("${length(s)}")
"##),
        ("if_assign", r##"var s = ""
range(0, 1000).for(i =>
  if i % 2 == 0 then
    s = "${s}a"
  else
    s = "${s}b"
)
print("${length(s)}")
"##),
        ("if_value", r##"var s = ""
range(0, 1000).for(i => s = if i >= 0 then "${s}a" else s)
print("${length(s)}")
"##),
        ("record", r##"val f = (n: Int32): String =>
  var r: R = { "s": "" }
  range(0, n).for(i => r["s"] = "${r["s"]}x")
  return r["s"]
print("${length(f(1000))}")
"##),
        ("record_val", r##"val f = (r: R, n: Int32) =>
  range(0, n).for(i => r["s"] = "${r["s"]}x")
val r: R = { "s": "" }
f(r, 1000)
print("${length(r["s"])}")
"##),
        ("reduce_arr", r##"val xs = range(0, 1000).map(i => i)
print("${length(xs.reduce("", (a, x) => "${a}${x}"))}")
"##),
        ("reduce_range", r##"print("${length(range(0, 1000).reduce("", (a, x) => "${a}${x}"))}")
"##),
        ("reduce_str", r##"val xs = range(0, 1000).map(i => "${i}")
print("${length(xs.reduce("", (a, x) => "${a}${x},"))}")
"##),
        ("reduce_if", r##"print("${length(range(0, 1000).reduce("", (a, x) => if x > 10 then "${a}${x}" else a))}")
"##),
        ("tail", r##"val f = (s: String, i: Int32): String =>
  if i == 1000 then s
  else f("${s}l ${i}\n", i + 1)
print("${length(f("", 0))}")
"##),
        ("tail_last", r##"val f = (i: Int32, s: String): String =>
  if i == 1000 then s
  else f(i + 1, "${s}l ${i}\n")
print("${length(f(0, ""))}")
"##),
        ("nullable_var", r##"val f = (n: Int32): String | Null =>
  var s: String | Null = null
  range(0, n).for(i => s = "${s ?? ""}x")
  return s
print("${length(f(1000) ?? "")}")
"##),
        ("nullable_narrowed", r##"val f = (n: Int32): String | Null =>
  var s: String | Null = null
  range(0, n).for(i =>
    if s == null then
      s = "y"
    else
      s = "${s}x"
  )
  return s
print("${length(f(1000) ?? "")}")
"##),
        ("nullable_top", r##"var s: String | Null = null
range(0, 1000).for(i => s = "${s ?? ""}x")
print("${length(s ?? "")}")
"##),
        ("map_entry", r##"val f = (m: { String: String }, k: String, n: Int32): Null =>
  range(0, n).for(i => m[k] = "${m[k] ?? ""}x")
val m: { String: String } = {}
f(m, "a", 1000)
print("${length(m["a"] ?? "")}")
"##),
        ("record_top", r##"val r: R = { "s": "" }
range(0, 1000).for(i => r["s"] = "${r["s"]}x")
print("${length(r["s"])}")
"##),
        ("map_entry_top", r##"val m: { String: String } = {}
range(0, 1000).for(i => m["a"] = "${m["a"] ?? ""}${i}")
print("${length(m["a"] ?? "")}")
"##),
        ("two_appends", r##"var s = ""
var t = ""
range(0, 1000).for(i =>
  s = "${s}a"
  s = "${s}b${i}"
  t = "${t}c"
)
print("${length(s)} ${length(t)}")
"##),
    ];
    for (name, body) in forms {
        if let Some(appends) = in_place_appends(&format!("{head}{body}"), name) {
            assert!(appends >= 980, "{name}: only {appends} appends were in place");
        }
    }
}

/// A box borrows its string without a count of its own, so it must stop an append that would move it.
#[test]
fn test_appending_respects_boxes_borrowing_the_string() {
    let src = r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { push } from "std/array"
import { toString } from "std/string"

val keep: AnyVal[] = []

val boxedTail = (s: String, j: AnyVal, k: Int32): String =>
  return if k == 0 then "${s}|${toString(j)}"
  else
    val b: AnyVal = s
    boxedTail("${s}0123456789abcdef", b, k - 1)

val unionTail = (s: String, j: String | Int32, k: Int32): String =>
  return if k == 0 then "${s}|${j}"
  else unionTail("${s}0123456789abcdef", s, k - 1)

val storeTail = (s: String, k: Int32): String =>
  return if k == 0 then s
  else
    keep.push(s)
    storeTail("${s}0123456789abcdef", k - 1)

val boxedVar = () =>
  var s = "s"
  range(0, 4).for(i =>
    val b: AnyVal = s
    s = "${s}0123456789abcdef"
    print("${toString(b)} ${s}")
  )

val maybe = (s: String, i: Int32) =>
  val pair = [s, "${i}"]
  val t = if i % 2 == 0 then s else pair[1]
  val u = "${s}0123456789abcdef"
  print("${t} ${u}")

print(boxedTail("s", 1, 5))
print(unionTail("s", 1, 5))
print(storeTail("s", 4))
print("${keep}")
boxedVar()
range(0, 4).for(i => maybe("m${i}", i))
"##;
    let want: &[&str] = &[
        r##"s0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef|s0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"##,
        r##"s0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef|s0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"##,
        r##"s0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"##,
        r##"["s", "s0123456789abcdef", "s0123456789abcdef0123456789abcdef", "s0123456789abcdef0123456789abcdef0123456789abcdef"]"##,
        r##"s s0123456789abcdef"##,
        r##"s0123456789abcdef s0123456789abcdef0123456789abcdef"##,
        r##"s0123456789abcdef0123456789abcdef s0123456789abcdef0123456789abcdef0123456789abcdef"##,
        r##"s0123456789abcdef0123456789abcdef0123456789abcdef s0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"##,
        r##"m0 m00123456789abcdef"##,
        r##"1 m10123456789abcdef"##,
        r##"m2 m20123456789abcdef"##,
        r##"3 m30123456789abcdef"##,
    ];
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

/// Entries of a map and nullable variables that alias, or hold a different string from the one read.
#[test]
fn test_appending_to_map_entries_and_nullable_strings_leaves_other_holders_alone() {
    let src = r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { push } from "std/array"
import { join } from "std/string"

val run = (m: { String: String }, mixed: { String: String | Int32 }, n: Int32): Null =>
  val held: String[] = []
  val alias = m
  var s: String | Null = null
  var t: String | Null = "lit"
  range(0, n).for(i =>
    val old = m["a"]
    m["a"] = "${m["a"] ?? ""}é"
    m["b"] = "${m["a"]}|"
    push(held, old ?? "-")
    push(held, m["b"] ?? "-")
    alias["a"] = "${alias["a"] ?? ""}y"
    s = "${s ?? ""}a"
    t = s
    s = "${s ?? ""}b"
    push(held, t ?? "-")
    val read = () => s
    s = "${s ?? ""}${s ?? ""}"
    push(held, read() ?? "-")
    mixed["a"] = "${mixed["a"] ?? ""}m"
    mixed["n"] = 1
    mixed["n"] = "${mixed["n"] ?? ""}m"
    val key = m["k"] ?? "k"
    m[key] = "${key}z"
  )
  print(held.join(","))
  print("${m["a"] ?? "-"} ${m["b"] ?? "-"} ${m["k"] ?? "-"} ${m["kz"] ?? "-"}")
  print("${mixed["a"] ?? "-"} ${mixed["n"] ?? "-"} ${s ?? "-"} ${t ?? "-"}")

run({}, {}, 3)
"##;
    let want = vec![
        "-,é|,a,abab,éy,éyé|,ababa,abababababab,éyéy,éyéyé|,ababababababa,abababababababababababababab",
        "éyéyéy éyéyé| kz kzz",
        "mmm 1m abababababababababababababab ababababababa",
    ];
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

/// Indexing a long non-ASCII string moves a remembered position, and its length is counted once.
#[test]
fn test_non_ascii_indexing_and_length_agree_with_a_walk() {
    let src = r#"
import { print } from "std/io"
import { charCode, at, substring, toString } from "std/string"
import { range, for, reduce } from "std/iter"
import { length } from "std/array"

val s = range(0, 30).reduce("", (acc, i) => "${acc}a\u{00e9}\u{20ac}z")
val forwards = range(0, s.length()).reduce(0, (acc, i) => acc + s.charCode(i))
val backwards = range(0, s.length()).reduce(0, (acc, i) => acc + s.charCode(s.length() - 1 - i))
print("${s.length()} ${forwards} ${backwards}")
print("${s.charCode(-1)} ${s.charCode(61)} ${s.charCode(120)} ${s.charCode(-121)} ${s.at(62)}${s.at(-2)}${s.at(500)}")
print("${s.substring(58, 66)}${s.substring(117)}")
"#;
    let want = ["120 264480 264480", "122 233 -1 -1 \u{20ac}\u{20ac}", "\u{20ac}za\u{e9}\u{20ac}za\u{e9}\u{e9}\u{20ac}z"];
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

/// A walk from the start on every call would take minutes over this string.
#[test]
fn test_non_ascii_index_loop_is_linear() {
    let src = r#"
import { print } from "std/io"
import { charCode, repeat } from "std/string"
import { range, reduce } from "std/iter"
import { length } from "std/array"

val s = "abcdefg\u{00e9}".repeat(250000)
print(range(0, s.length()).reduce(0, (acc, i) => if i < s.length() then acc + s.charCode(i) % 2 else acc))
"#;
    let start = std::time::Instant::now();
    assert_eq!(run(src), vec!["1250000"]);
    assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
}

// A short haystack is searched in place and a short string's length is cached: both must answer as
// the general search does, repeated calls included.
#[test]
fn test_short_string_searches_and_lengths() {
    assert_eq!(
        run(r#"import { print } from "std/io"
import { toString, contains, indexOf, repeat } from "std/string"
import { length } from "std/array"
val find = (s: String, n: String): Null =>
  print("${toString(contains(s, n))} ${toString(indexOf(s, n))}")
find("", "")
find("abc", "")
find("abc", "c")
find("abc", "d")
find("abc", "abc")
find("abc", "abcd")
find("aaab", "aab")
find("ababac", "abac")
find("héllo", "llo")
find("${repeat("x", 40)}yz", "yz")
find("${repeat("x", 30)}yz", "yz")
val twice = (s: String): String => "${length(s)}/${length(s)}"
print("${twice("")} ${twice("abc")} ${twice("héllo")} ${twice("${repeat("é", 40)}")}")
"#),
        vec![
            "true 0", "true 0", "true 2", "false -1", "true 0", "false -1", "true 1", "true 2", "true 2",
            "true 40", "true 30", "0/0 3/3 5/5 40/40",
        ]
    );
}

/// Each thread indexes through its own cursor: over one string frozen and captured by several
/// thunks, and over strings that are made on one thread and dropped on another.
#[test]
fn test_shared_non_ascii_string_indexed_from_several_threads() {
    let src = r#"
import { print } from "std/io"
import { charCode, at, substring, toString } from "std/string"
import { range, reduce, map } from "std/iter"
import { length } from "std/array"
import { async, await, frozen } from "std/async"

val sum = (s: String, step: Int32): Int32 =>
  val n = s.length()
  return range(0, n * 3).reduce(0, (acc, i) =>
    val k = if i < n then i else if i < n * 2 then n * 2 - 1 - i else (i * step) % n
    return acc + s.charCode(k) + s.substring(k, k + 2).length() + s.at(k).length())

val text = (seed: Int32): String => range(0, 40).reduce("${seed}", (acc, i) => "${acc}a\u{00e9}\u{20ac}z")

val shared = frozen(text(1))
// The steps share no factor with the length, so each thread reads every character a third time.
val readers = [2, 3, 4, 5, 8, 9, 10, 11].map((step) => async(() => sum(shared, step)))
val here = sum(shared, 11)
print("${here}")
readers.map((p) => print("${await(p)}"))

val made = range(0, 40).map((round) =>
  val theirs = async(() => text(round % 9))
  val mine = text(round % 9)
  val reader = async(() => sum(mine, 13))
  val got = await(theirs)
  return if got is String then sum(got, 13) - sum(mine, 13) + (if await(reader) == sum(mine, 13) then 0 else 1) else 1)
print(toString(made.reduce(0, (acc, d) => acc + d)))
"#;
    let out = run(src);
    assert_eq!(out.len(), 10, "{out:?}");
    assert!(out[..9].iter().all(|l| l == &out[0]), "{out:?}");
    assert_eq!(out[9], "0");
    if let Some(asan) = run_asan_case(src, true, true) {
        assert_eq!(asan, out);
    }
}

const TYPED_TO_STRING: &str = r#"
import { print } from "std/io"
import { toString, join } from "std/string"
import { range, map } from "std/iter"

val each = (n: Int32, f: (Int32) => String): String => f(n)

val ints = (a: Int8, b: UInt8, c: Int32, d: UInt32, e: Int64, f: UInt64): String =>
  "${toString(a)} ${b.toString()} ${toString(c)} ${toString(d)} ${toString(e)} ${toString(f)}"

val others = (x: Float32, y: Float64, t: Boolean, s: String): String =>
  "${toString(x)} ${toString(y)} ${toString(t)} ${toString(s)}"

val lists = (ns: Int32[], xs: Float64[], ws: String[]): String =>
  "${ns.map(toString).join(",")} ${xs.map(toString).join(",")} ${ws.map(toString).join(",")}"

val rest = (n: Int32): String => "${range(0, n).map(toString).join("")} ${each(n, toString)}"

print(ints(-128, 255, -2147483647, 4294967295, -9223372036854775807, 18446744073709551615))
print(others(0.1, 2.0, false, "s"))
print(lists([1, -2], [1.5, 3.0], ["a", "b"]))
print(rest(4))
"#;

#[test]
fn test_to_string_of_a_known_type_gives_the_same_text() {
    let want = [
        "-128 255 -2147483647 4294967295 -9223372036854775807 18446744073709551615",
        "0.1 2.0 false s",
        "1,-2 1.5,3.0 a,b",
        "0123 4",
    ];
    assert_eq!(run(TYPED_TO_STRING), want);
    if let Some(out) = run_asan_case(TYPED_TO_STRING, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_to_string_of_a_known_type_boxes_nothing() {
    let ir = build_ir(TYPED_TO_STRING);
    for name in ["ints", "others", "lists", "rest"] {
        let body = ir_function(&ir, name);
        assert!(!body.contains("std_string_toString") && !body.contains("lin_box_"), "{name}:\n{body}");
    }
}

/// A widened number reads as the type it was widened to, also where the widening is the argument.
#[test]
fn test_to_string_keeps_a_numeric_widening() {
    let src = r#"
import { print } from "std/io"
import { toString, join } from "std/string"
import { map } from "std/iter"

val each = (x: Float64, f: (Float64) => String): String => f(x)

val go = (n: Int32, f: Float32, c: Boolean): Null =>
  val a: Float64 = n
  val b: Float64 = f
  print("${toString(a)} ${toString(b)} ${each(n, toString)} ${each(f, toString)}")
  print(toString(if c then n else 2.5))
  print(toString(if c then f else 2.5))
  val ns: Float64[] = [n, 2]
  val fs: Float64[] = [f]
  print("${ns.map(toString).join(",")} ${fs.map(toString).join(",")}")
  print([1.5, n, f].map(toString).join(","))

go(1, 0.1, true)
"#;
    assert_eq!(
        run(src),
        [
            "1.0 0.10000000149011612 1.0 0.10000000149011612",
            "1.0",
            "0.10000000149011612",
            "1.0,2.0 0.10000000149011612",
            "1.5,1.0,0.10000000149011612",
        ]
    );
}

const ELEMENT_TESTS_SRC: &str = r#"import { print } from "std/io"
import { toString, contains, startsWith, endsWith, indexOf, charCode } from "std/string"
import { some, find, every, range, map, for } from "std/iter"
import { push } from "std/array"
val tests = (ws: String[], needle: String): String =>
  val a = ws.some(w => w.contains(needle))
  val b = ws.find(w => w.startsWith(needle))
  val c = ws.every(w => w.endsWith(needle) || w.indexOf(needle) >= -1 && w.charCode(0) > 0)
  return "${a} ${b} ${c}"
val words = range(0, 5).map(i => "w${i}x")
print(tests(words, "3"))
print(tests(words, "w4"))
print(toString(words))
var held = range(0, 3).map(i => "h${i}")
val seen = held.map(w =>
  val before = w.startsWith("h")
  held[0] = "changed${w}"
  return "${before} ${w}"
)
print(toString([seen, held]))
"#;

/// A string test on a list element only reads it, so the element is not retained for the call.
#[test]
fn test_string_tests_on_elements_keep_them_alive() {
    let want = [
        "true null true",
        "true w4x true",
        "[\"w0x\", \"w1x\", \"w2x\", \"w3x\", \"w4x\"]",
        "[[\"true h0\", \"true h1\", \"true h2\"], [\"changedh2\", \"h1\", \"h2\"]]",
    ];
    assert_eq!(run_rc_strict(ELEMENT_TESTS_SRC), want);
    if let Some(out) = run_asan_case(ELEMENT_TESTS_SRC, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_string_tests_on_elements_take_no_reference() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString, contains } from "std/string"
import { some, range, map } from "std/iter"
val any = (ws: String[], needle: String): Boolean => ws.some(w => w.contains(needle))
print(toString(any(range(0, 5).map(i => "w${i}x"), "3")))
"#,
    );
    let body: Vec<&str> = ir
        .lines()
        .skip_while(|l| !(l.starts_with("define") && l.contains("@any(")))
        .take_while(|l| *l != "}")
        .collect();
    assert!(!body.is_empty(), "any was not found:\n{ir}");
    assert!(!body.iter().any(|l| l.contains("lin_string_release") || l.starts_with("rcret_inc")), "{}", body.join("\n"));
}

// `at(s, i) == "x"` is lowered to a code point compare (`char_fuse`): out-of-range and negative
// indices, non-ASCII text and two `at` results must answer as the string compare did.
#[test]
fn test_at_compared_with_characters() {
    let src = r#"import { print } from "std/io"
import { at } from "std/string"

val check = (s: String, i: Int32, j: Int32): String =>
  val c = at(s, i)
  val literal = at(s, i) == "é"
  val unequal = c != "a" && "b" != c
  val pair = at(s, i) == at(s, j)
  val arm = match at(s, i)
    is "é" => "accent"
    is "😀" => "face"
    else => "other"
  return "${literal} ${unequal} ${pair} ${arm}"

val s = "aébé😀"
print(check(s, 1, 3))
print(check(s, 0, 2))
print(check(s, 4, -1))
print(check(s, -4, 1))
print(check(s, 9, -9))
print(check(s, 9, 0))
"#;
    assert_eq!(
        run(src),
        [
            "true true true accent",
            "false false false other",
            "false true true face",
            "true true true accent",
            "false true true other",
            "false true false other",
        ]
    );
}

// `startsWith`/`endsWith` are open-coded in codegen: empty and over-long affixes, affixes that are
// not literals, and multi-byte text.
#[test]
fn test_starts_with_and_ends_with() {
    let src = r#"import { print } from "std/io"
import { startsWith, endsWith } from "std/string"

val both = (s: String, affix: String): String => "${startsWith(s, affix)}/${endsWith(s, affix)}"

val s = "héllo wörld, héllo wörld"
print("${startsWith(s, "héllo")} ${startsWith(s, "hello")} ${endsWith(s, "wörld")} ${endsWith(s, "world")}")
print("${startsWith(s, "")} ${endsWith(s, "")} ${startsWith("", "")} ${startsWith("", "a")} ${endsWith("ab", "cab")}")
print(both(s, "héllo wörld, héllo wörld"))
print(both(s, "h"))
print(both(s, "d"))
print(both("ab", "abc"))
print(both("", ""))
"#;
    assert_eq!(
        run(src),
        ["true false true false", "true true true false false", "true/true", "true/false", "false/true", "false/false", "true/true"]
    );
}

#[test]
fn test_equality_of_two_strings_known_only_at_run_time() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
import { indexOf } from "std/array"

val built = (a: String, b: String): String => "${a}${b}"
val xs = ["", "a", "ab", built("a", "b"), "ba", "k999", "k199", "é", "abc"]
val opt: (String | Null)[] = [null, "a", built("", "")]
val nul: String | Null = null
val at = ["", "a", "ab", built("k", "999"), "é", "zz", "abd"].map(n => "${xs.indexOf(n)}/${opt.indexOf(n)}")
print(toString(at))
print(toString(xs.map(x => x == built("a", "b"))))
print(toString(opt.map(x => x != nul)))
print(toString(opt.indexOf(nul)))
"#);
    assert_eq!(
        output,
        [
            r#"["0/2", "1/1", "2/-1", "5/-1", "7/-1", "-1/-1", "-1/-1"]"#,
            "[false, false, true, true, false, false, false, false, false]",
            "[false, true, true]",
            "0",
        ]
    );
}

#[test]
fn at_reads_the_same_character_at_every_index_of_every_string() {
    let repeated = "ab".repeat(40);
    let mixed = format!("{repeated}é");
    let built: String = (0..6).map(|i| format!("a{i}")).collect();
    let strings = ["", "a", "abc xyz", "héllo wörld", "a€b😀c", &built, &repeated, &mixed];
    let source = format!(
        r#"
import {{ print }} from "std/io"
import {{ range, map, for }} from "std/iter"
import {{ join, at, lengthBytes, repeat }} from "std/string"
import {{ push }} from "std/array"
val show = (s: String): Null =>
  val n = s.lengthBytes()
  val parts: String[] = []
  val counts: {{ String: Int32 }} = {{}}
  range(0, 2).for(pass => range(-n - 2, n + 2).for(i =>
    val c = s.at(i)
    parts.push("<${{c}}>")
    counts[c] = (counts[c] ?? 0) + (if c == "a" then 100 else 1)
  ))
  print("${{parts.join("")}} ${{counts[""] ?? 0}} ${{counts["a"] ?? 0}}")
  return null
show("")
show("a")
show("abc xyz")
show("héllo wörld")
show("a€b😀c")
show(range(0, 6).map(i => "a${{i}}").join(""))
show("ab".repeat(40))
show("${{"ab".repeat(40)}}é")
"#
    );
    let expected: Vec<String> = strings
        .iter()
        .map(|s| {
            let chars: Vec<char> = s.chars().collect();
            let (len, n) = (chars.len() as i64, s.len() as i64);
            let at = |i: i64| {
                let i = if i < 0 { i + len } else { i };
                usize::try_from(i).ok().and_then(|i| chars.get(i)).map(|c| c.to_string()).unwrap_or_default()
            };
            let read: Vec<String> = (0..2).flat_map(|_| -n - 2..n + 2).map(at).collect();
            let parts: String = read.iter().map(|c| format!("<{c}>")).collect();
            let empty = read.iter().filter(|c| c.is_empty()).count();
            let a = 100 * read.iter().filter(|c| *c == "a").count();
            format!("{parts} {empty} {a}")
        })
        .collect();
    assert_eq!(run(&source), expected);
}

// A split that is only measured and read at constant indexes builds no list (`lin_ir::split_fields`):
// each read cuts its field, and gives what the list would have.
#[test]
fn test_a_field_of_a_split_is_tried_as_a_number_where_it_is() {
    let src = r##"import { print } from "std/io"
import { split, toString } from "std/string"
import { tryParseInt32, tryParseInt64, tryParseUInt8, tryParseUInt16, tryParseUInt32, tryParseUInt64, tryParseFloat32, tryParseFloat64 } from "std/number"
import { for } from "std/iter"

val show = (line: String): Null =>
  val f = line.split(",")
  print("${toString(tryParseInt32(f[0]))} ${toString(tryParseInt64(f[0]))} ${toString(tryParseUInt8(f[0]))} ${toString(tryParseUInt16(f[0]))}")
  print("${toString(tryParseUInt32(f[0]))} ${toString(tryParseUInt64(f[0]))} ${toString(tryParseFloat32(f[1]))} ${toString(tryParseFloat64(f[1]))}")
  return null

["7,2.5", " 42 , 1e2 ", "x,y", ",", "-1,-0.5", "300,inf", "99999999999,nan"].for(l => show(l))
"##;
    let want = "7 7 7 7\n7 7 2.5 2.5\n42 42 42 42\n42 42 100.0 100.0\nnull null null null\nnull null null null\nnull null null null\nnull null null null\n-1 -1 null null\nnull null -0.5 -0.5\n300 300 null 300\n300 300 inf inf\nnull 99999999999 null null\nnull 99999999999 NaN NaN\n";
    assert_eq!(run(src), want.lines().collect::<Vec<_>>());
    assert_eq!(run_rc_exact(src), want.lines().collect::<Vec<_>>());
}

#[test]
fn test_a_split_read_only_by_field_gives_what_the_list_gives() {
    let src = r##"import { print } from "std/io"
import { split, toString, trim, toUpper } from "std/string"
import { length, push } from "std/array"
import { parseInt32, parseFloat64, tryParseInt32, tryParseFloat64 } from "std/number"
import { for, range, map, reduce } from "std/iter"
import { async, await } from "std/async"

val show = (line: String, d: String): Null =>
  val f = line.split(d)
  val n = f.length()
  if n < 3 then
    print("short ${toString(n)}")
    return null
  val whole = if tryParseInt32(f[1]) == null then 0 else parseInt32(f[1])
  val real = if tryParseFloat64(f[2]) == null then 0.0 else parseFloat64(f[2])
  print("${f[0]}|${f[2]}|${toString(n)}|${toString(whole)}|${toString(real)}")
  return null

["a,1,2.5", "", ",", ",,", "x, 42 ,y,z", "é,7,日本", "a,b"].for(l => show(l, ","))
["a::1::2", "a:1:2", "::::"].for(l => show(l, "::"))
["abc", "é1日", "", "a1"].for(l => show(l, ""))
show("a, b, c", ", ")

val pair = (line: String): Int32 =>
  val [a, b] = line.split("=")
  return parseInt32(a) * 100 + parseInt32(b)
print(toString(pair("4=2")))

var current = "1;2;3"
val moved = () =>
  val f = current.split(";")
  current = "9;9"
  print("${f[0]}${f[2]} ${current}")
moved()

val temps = (i: Int32): String =>
  var line = " q${toString(i)},r${toString(i)} "
  val f = line.trim().toUpper().split(",")
  line = "gone"
  print(line)
  return "${f[1]}${f[0]}"
print(toString(range(0, 3).map(i => temps(i))))

val kept: String[] = []
["k1,v1", "k2,v2"].for(l =>
  val f = l.split(",")
  push(kept, f[1])
  if f[0] == "k2" then
    push(kept, f[0]))
print(toString(kept))

val sum = ["1,2,3", "4,5,6"].reduce(0, (acc: Int32, l) =>
  val f = l.split(",")
  return acc + parseInt32(f[0]) + parseInt32(f[f.length() - 1]) + parseInt32(f[2]))
print(toString(sum))

val inClosure = (line: String) =>
  val f = line.split("-")
  val later = () => f[1]
  print(later())
inClosure("u-v")

val faulting = (line: String) =>
  val f = line.split(",")
  print("first ${toString(parseInt32(f[0]))}")
  print("second ${f[1]}")
  print("third ${f[2]}")
val r = async(() => faulting("5,6"))
print(toString(await(r)))
"##;
    let want = vec![
        r#"a|2.5|3|1|2.5"#,
        r#"short 1"#,
        r#"short 2"#,
        r#"||3|0|0.0"#,
        r#"x|y|4|42|0.0"#,
        r#"é|日本|3|7|0.0"#,
        r#"short 2"#,
        r#"a|2|3|1|2.0"#,
        r#"short 1"#,
        r#"||3|0|0.0"#,
        r#"a|c|3|0|0.0"#,
        r#"é|日|3|1|0.0"#,
        r#"short 0"#,
        r#"short 2"#,
        r#"a|c|3|0|0.0"#,
        r#"402"#,
        r#"13 9;9"#,
        r#"gone"#,
        r#"gone"#,
        r#"gone"#,
        r#"["R0Q0", "R1Q1", "R2Q2"]"#,
        r#"["v1", "v2", "k2"]"#,
        r#"23"#,
        r#"v"#,
        r#"first 5"#,
        r#"second 6"#,
        r#"{"type": "error", "message": "Runtime error: array index 2 out of bounds (len 2)"}"#,
    ];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_a_field_past_the_end_of_a_split_faults_as_the_list_index_does() {
    let src = r##"import { print } from "std/io"
import { split } from "std/string"
import { parseInt32 } from "std/number"
import { toString } from "std/string"

val faulting = (line: String) =>
  val f = line.split(",")
  print("first ${toString(parseInt32(f[0]))}")
  print("second ${f[1]}")
faulting("7")
"##;
    let ir = build_ir(src);
    assert!(!ir_function(&ir, "faulting").contains("std_string_split"), "the list is built:\n{ir}");
    assert_eq!(run_failing_binary_stdout(src), "first 7\n");
    assert_eq!(run_failing_binary(src), "Runtime error: array index 1 out of bounds (len 1)\n");
}

const SPLIT_PRELUDE: &str = r##"import { print } from "std/io"
import { split, toString } from "std/string"
import { length } from "std/array"
import { for, range, reduce, while } from "std/iter"
import { parseInt32 } from "std/number"
"##;

/// The calls of the whole-list split and of the field search in the program's IR.
fn split_and_field_calls(source: &str) -> (usize, usize) {
    let ir = build_ir(source);
    let calls = |name: &str| ir.lines().filter(|l| l.contains("call ") && l.contains(&format!("@{name}("))).count();
    (calls("std_string_split"), calls("lin_string_field"))
}

/// A list read more often than it is split, or far along more than once over, is built: searching
/// the string again for each read would cost more than the list.
#[test]
fn test_a_split_read_in_a_loop_or_by_many_fields_keeps_its_list() {
    for body in [
        "return range(0, 3).reduce(0, (acc, i) => acc + f[2].length())",
        "var n = 0\n  range(0, 3).for(i => n = n + f[1].length())\n  return n",
        "var n = 0\n  var i = 0\n  while(() =>\n    n = n + f[0].length()\n    i = i + 1\n    return i < 3)\n  return n",
        "return f[0].length() + f[1].length() + f[2].length() + f[3].length()",
        "return f[3].length() + f[4].length() + f[5].length()",
    ] {
        let source = format!(
            "{SPLIT_PRELUDE}\nval g = (s: String): Int32 =>\n  val f = s.split(\",\")\n  {body}\nprint(toString(g(\"a,bb,ccc,d,e,f\")))\n"
        );
        assert_eq!(split_and_field_calls(&source), (1, 0), "{body}");
    }
}

#[test]
fn test_a_split_with_few_reads_searches_each_field_once() {
    let source = format!(
        r##"{SPLIT_PRELUDE}
val few = (s: String): Int32 =>
  val f = s.split(",")
  return parseInt32(f[1]) + parseInt32(f[2])

val twice = (s: String, c: Boolean): String =>
  val f = s.split(",")
  val a = f[1]
  var seen = ""
  if c then
    seen = f[1]
  return "${{a}}${{seen}}${{f[1]}}${{toString(f[1].length())}}"

val perRound = (): Int32 =>
  return range(0, 3).reduce(0, (acc, i) =>
    val f = "${{i}},${{i * 10}},z".split(",")
    val x = f[1]
    return acc + parseInt32(x) + parseInt32(f[1]) + f[0].length())

print(toString(few("0,20,22")))
print(twice("p,qq,r", true))
print(twice("p,qq,r", false))
print(toString(perRound()))
"##
    );
    let (split, field) = split_and_field_calls(&source);
    assert_eq!((split, field), (0, 3), "one search in `twice`, two in `perRound`");
    let want = ["42", "qqqqqq2", "qqqq2", "63"];
    assert_eq!(run(&source), want);
    assert_eq!(run_rc_exact(&source), want);
    if let Some(out) = run_asan_case_full(&source, None, true, true, true) {
        assert_eq!(out, want);
    }
}

/// A `range` loop that reads a string by its own element is run without per-read tests where the
/// range is inside an all-ASCII string; every other string and range answers as the tested read does.
#[test]
fn test_string_reads_in_a_range_loop() {
    let output = run(r#"import { print } from "std/io"
import { charCode, at } from "std/string"
import { range, for, reduce, filter, map } from "std/iter"
import { length } from "std/array"

val sum = (s: String, from: Int32, to: Int32): Int32 =>
  return range(from, to).reduce(0, (a, i) => a * 3 % 10000 + s.charCode(i))

val text = (s: String): String =>
  var out = ""
  range(0, s.length()).for(i => if s.at(i) != "," then out = "${out}${s.at(i)}")
  return out

val growing = (): String =>
  var s = "ab"
  var out = ""
  range(0, 5).for(i =>
    out = "${out}${s.charCode(i)};"
    s = "${s}c"
  )
  return out

val long = range(0, 100).reduce("", (a, i) => "${a}x,")
print("${sum("abc", 0, 3)} ${sum("abc", 0, 5)} ${sum("abc", -2, 2)} ${sum("abc", 2, 1)}")
print("${sum("héllo", 0, 5)} ${sum("", 0, 2)} ${sum(long, 0, 200)} ${sum(long, 10, 12)}")
print("${text("a,b,c")} ${text("é,€,😀")} ${text(long).length()}")
print(growing())
print("${range(0, 5).filter(i => "a-b-c".at(i) == "-").map(i => i * 10).reduce(0, (a, v) => a + v)}")
"#);
    assert_eq!(output, ["1266 1390 3926 0", "6122 -4 2000 404", "abc é€😀 100", "97;98;99;99;99;", "40"]);
}

/// The test before a `range` loop reads the string, so it may only name a variable stored as a
/// `String`: one narrowed inside the callback can hold anything before the loop.
#[test]
fn test_string_reads_narrowed_inside_the_loop() {
    let output = run(r#"import { print } from "std/io"
import { toString, charCode, at } from "std/string"
import { range, reduce, for, map, filter } from "std/iter"
val nul = (s: String | Null, n: Int32): Int32 =>
  return range(0, n).reduce(0, (acc, i) => if s != null then acc + s.charCode(i) else acc + 1)
val other = (s: String | Int32, n: Int32): Int32 =>
  return range(0, n).reduce(0, (acc, i) => if s is String then acc + s.charCode(i) else acc + 1)
print(toString(nul("abc", 3)))
print(toString(nul(null, 5)))
print(toString(other("abc", 3)))
print(toString(other(7, 5)))
"#);
    assert_eq!(output, ["294", "5", "294", "5"]);
}

/// The same for a captured union, a string bound in the callback and a `match` arm.
#[test]
fn test_string_reads_of_captured_and_callback_bound_strings() {
    let output = run(r#"import { print } from "std/io"
import { toString, charCode, at } from "std/string"
import { range, reduce, for, map, filter } from "std/iter"
val run = (s: String | Null, t: String | Int32, n: Int32): Null =>
  val inner = () => range(0, n).reduce(0, (acc, i) => if s != null then acc + s.charCode(i) else acc + 1)
  print(toString(inner()))
  range(0, n).for(i =>
    if t is String then print(t.at(i))
  )
  val joined = range(0, n).reduce("", (acc, i) =>
    val u = s ?? "xyz"
    return "${acc}${u.charCode(i)};"
  )
  print(joined)
  val matched = range(0, n).reduce(0, (acc, i) =>
    match t
      is String => acc + t.charCode(i)
      else => acc + 1
  )
  print(toString(matched))
run("abc", "de", 3)
run(null, 4, 3)
"#);
    assert_eq!(output, ["294", "d", "e", "97;98;99;", "200", "3", "120;121;122;", "3"]);
}

/// The same for a module-level `String | Null`.
#[test]
fn test_string_reads_of_a_global_union() {
    let output = run(r#"import { print } from "std/io"
import { toString, charCode, at } from "std/string"
import { range, reduce, for, map, filter } from "std/iter"
val mk = (x: Int32): String | Null => if x > 0 then "hello" else null
val g: String | Null = mk(0)
val h: String | Null = mk(1)
val f = (n: Int32): Int32 =>
  return range(0, n).reduce(0, (acc, i) => if g != null then acc + g.charCode(i) else acc + 1)
val k = (n: Int32): Int32 =>
  return range(0, n).reduce(0, (acc, i) => if h != null then acc + h.charCode(i) else acc + 1)
print(toString(f(5)))
print(toString(k(5)))
"#);
    assert_eq!(output, ["5", "532"]);
}

/// A function run by a `val`'s own initialiser loops over nothing and must not look at it.
#[test]
fn test_empty_range_reads_no_uninitialised_string() {
    let output = run(r#"import { print } from "std/io"
import { toString, charCode, at } from "std/string"
import { range, reduce, for, map, filter } from "std/iter"
val late: String = build(0)
val build = (n: Int32): String =>
  val seen = range(0, n).reduce(0, (acc, i) => acc + late.charCode(i))
  return "abc${seen}"
print(late)
"#);
    assert_eq!(output, ["abc0"]);
}

/// An accumulator read by the element is a different string at each step.
#[test]
fn test_string_reads_of_an_accumulator() {
    let output = run(r#"import { print } from "std/io"
import { toString, charCode, at } from "std/string"
import { range, reduce, for, map, filter } from "std/iter"
val run = (n: Int32): Null =>
  val folded = range(0, n).reduce("abc", (s, i) => "${s}${s.charCode(i)}")
  print(folded)
  val xs = range(0, n).filter(i => "a-b".at(i) == "-").map(i => i + 1)
  print(toString(xs))
run(3)
"#);
    assert_eq!(output, ["abc979899", "[2]"]);
}

/// The inline append writes into the room it computes from the length, so pieces of every width are
/// appended across many size classes, with other strings allocated beside them and aliases kept.
#[test]
fn test_appending_pieces_of_every_width_across_size_classes() {
    let src = r#"import { print } from "std/io"
import { substring, join } from "std/string"
import { for, range, map } from "std/iter"
import { push, length } from "std/array"

val letters = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
val piece = (i: Int32): String => letters.substring(0, (i * 7) % 41)

val pieces: String[] = []
val kept: String[] = []
var s = ""
var t = "-"
range(0, 30000).for(i =>
  val p = piece(i)
  pieces.push(p)
  s = "${s}${p}"
  t = "${t}${p}|${p}"
  if i % 997 == 0 then
    kept.push(s)
    s = "${s}"
  if i % 4999 == 0 then t = "-"
)
print(s == pieces.join(""))
print(s.length())
print(t.length())
print(kept.map(k => k.length()))
val last = kept[kept.length() - 1]
print(s.substring(0, last.length()) == last)
"#;
    let out = run(src);
    assert_eq!(out[0], "true");
    assert_eq!(out[4], "true");
    run_asan_case(src, true, true);
}

const STRING_EQUALITY: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, map, range } from "std/iter"
import { join } from "std/string"

val eq = (a: String, b: String) => "${a == b}${a != b}"

val show = (n: Int32) =>
  val pairs = [
    ["", ""], ["", "a"], ["a", ""], ["ab", "ab"], ["ab", "abc"], ["ab", "ac"], ["abc", "xbc"],
    ["a string well over sixteen bytes", "a string well over sixteen bytes"],
    ["é日", "é日"], ["é日", "é月"]
  ]
  return pairs.map(p => eq("${p[0]}${n}", "${p[1]}${n}")).join(" ")

print(show(1))
val same = "s${1}"
print(eq(same, same))
val maybe = (i: Int32): String | Null => if i == 0 then null else "x${i}"
range(0, 2).for(i =>
  val a = maybe(i)
  val b = maybe(i + 1)
  print("${a == b} ${a == "x1"} ${a != null}"))
"#;

/// `==` and `!=` on strings through each way the inline comparison can end, a `String | Null` included.
#[test]
fn test_string_equality_at_every_exit() {
    let t = "truefalse";
    let f = "falsetrue";
    let want = vec![
        [t, f, f, t, f, f, f, t, t, f].join(" "),
        t.to_string(),
        "false false false".to_string(),
        "false true true".to_string(),
    ];
    assert_eq!(run(STRING_EQUALITY), want);
    if let Some(out) = run_asan_case_full(STRING_EQUALITY, None, true, true, true) {
        assert_eq!(out, want);
    }
    // Each constant answer has a branch of its own, rather than being folded into one flag.
    let ir = build_ir(r#"import { print } from "std/io"
val eq = (a: String, b: String) => a == b
print(eq("a", "b"))
"#);
    assert!(ir.contains("seq_some:") && !ir.contains("seq_haslast"), "{ir}");
}

/// `some`, `every` and `find` over a `range` read the string the same way, stopping early or not.
#[test]
fn test_string_reads_in_a_searching_range_loop() {
    let output = run(r#"import { print } from "std/io"
import { toString, charCode, at } from "std/string"
import { range, some, every, find, map } from "std/iter"

val digitsFrom = (s: String, from: Int32, to: Int32): Null =>
  val end = range(from, to).find(i => s.charCode(i) < 48 || s.charCode(i) > 57)
  val any = range(from, to).some(i => s.at(i) == ",")
  val all = range(from, to).every(i => s.charCode(i) >= 44)
  print("${toString(end)} ${toString(any)} ${toString(all)}")
  return null

digitsFrom("12,345", 0, 6)
digitsFrom("12,345", 3, 6)
digitsFrom("12,345", 0, 40)
digitsFrom("12é,3", 0, 5)
digitsFrom("12,345", -3, 0)
digitsFrom("", 0, 0)
print(toString(range(0, 3).map(i => i * 2).find(i => "abcdefg".at(i) == "e")))
"#);
    assert_eq!(output, ["2 true true", "null false true", "2 true false", "2 true true", "null false true", "null false true", "4"]);
}

/// Integer and Boolean parts are written by the inline append itself, with the text of `toString`.
#[test]
fn test_appending_every_integer_type_at_its_limits() {
    let src = r#"import { print } from "std/io"
import { toString, join } from "std/string"
import { for, range, map } from "std/iter"
import { length } from "std/array"

val i8s: Int8[] = [-128, -1, 0, 9, 10, 127]
val i16s: Int16[] = [-32768, -100, 99, 100, 32767]
val i32s: Int32[] = [-2147483648, -10, 0, 1000000000, 2147483647]
val i64s: Int64[] = [-9223372036854775808i64, -1000i64, 0i64, 999i64, 9223372036854775807i64]
val u8s: UInt8[] = [0u8, 255u8]
val u16s: UInt16[] = [0u16, 65535u16]
val u32s: UInt32[] = [0u32, 4294967295u32]
val u64s: UInt64[] = [0u64, 9999999999999999999u64, 10000000000000000000u64, 18446744073709551615u64]

var s = ""
var want: String[] = []
range(0, 40).for(i =>
  val a = i8s[i % i8s.length()]
  val b = i16s[i % i16s.length()]
  val c = i32s[i % i32s.length()]
  val d = i64s[i % i64s.length()]
  s = "${s}${a},${b},${c},${d};"
  val e = u8s[i % u8s.length()]
  val f = u16s[i % u16s.length()]
  val g = u32s[i % u32s.length()]
  val h = u64s[i % u64s.length()]
  val even = i % 2 == 0
  s = "${s}${e},${f},${g},${h},${even}."
  want = [...want, [a.toString(), b.toString(), c.toString(), d.toString()].join(",")]
  want = [...want, ";", [e.toString(), f.toString(), g.toString(), h.toString(), even.toString()].join(","), "."]
)
print(s == want.join(""))
print(s.length())
var t = ""
range(0, 3).for(i =>
  val d = i64s[i]
  val h = u64s[i + 1]
  t = "${t}${d} ${h} ${i == 1}|"
)
print(t)
"#;
    let out = run(src);
    assert_eq!(out[0], "true");
    assert_eq!(
        out[2],
        "-9223372036854775808 9999999999999999999 false|-1000 10000000000000000000 true|0 18446744073709551615 false|"
    );
    run_asan_case(src, true, true);
}

/// Empty and one-ASCII-character fields from `split` and `std/csv` `rows` are shared strings, which
/// must compare, hash, grow and travel as any other.
#[test]
fn test_shared_short_fields_behave_as_strings() {
    let file = TempProject::new("short_fields", &[("in.csv", "a,,\"\",é,1\n,b,\"q\",,xy\n")]);
    let source = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { split } from "std/string"
import { rows } from "std/csv"
import { readStream } from "std/stream"
import { for, map } from "std/iter"
import { push, length } from "std/array"
import { async, await } from "std/async"

var kept: String[][] = []
readStream("INPUT").rows().for(row => kept.push(row))
print(toString(kept))
val first = kept[0]
first[1] = "changed"
first.push("z")
print(toString(kept))

var text = kept[1][1]
text = "${text}c"
var empty = kept[1][0]
empty = "${empty}d"
print(toString([text, empty, kept[1][1], kept[1][0]]))

var seen: { String: Int32 } = {}
for(",a,,a".split(","), part => seen[part] = (seen[part] ?? 0) + 1)
print(toString(seen))
print(toString("abé".split("")))

val shout = (sent: String[]): Null =>
  val back = async(() => sent.map(field => "${field}!"))
  print(toString(await(back)))
  print(toString(sent))

shout(kept[1])
"#;
    assert_eq!(
        run(&source.replace("INPUT", &file.path("in.csv"))),
        vec![
            r#"[["a", "", "", "é", "1"], ["", "b", "q", "", "xy"]]"#,
            r#"[["a", "changed", "", "é", "1", "z"], ["", "b", "q", "", "xy"]]"#,
            r#"["bc", "d", "b", ""]"#,
            r#"{"": 2, "a": 2}"#,
            r#"["a", "b", "é"]"#,
            r#"["!", "b!", "q!", "!", "xy!"]"#,
            r#"["", "b", "q", "", "xy"]"#,
        ]
    );
}

/// An integer converted on its own reads the same as inside a longer interpolation, at every width.
#[test]
fn test_lone_integer_to_string_at_every_width() {
    let mut src = String::from("import { print } from \"std/io\"\nimport { toString } from \"std/string\"\n");
    let mut want = Vec::new();
    let cases = [
        ("Int8", &["-128", "0", "127"][..]),
        ("Int16", &["-32768", "32767"]),
        ("Int32", &["-2147483648", "-129", "-128", "65535", "65536", "2147483647"]),
        ("Int64", &["-9223372036854775808", "9223372036854775807"]),
        ("UInt8", &["0", "255"]),
        ("UInt16", &["65535"]),
        ("UInt32", &["4294967295"]),
        ("UInt64", &["0", "18446744073709551615"]),
    ];
    for (i, (ty, values)) in cases.iter().enumerate() {
        src.push_str(&format!("val show{i} = (n: {ty}): Null => print(\"${{n.toString()}} ${{n}} ${{toString(n)}}\")\n"));
        for value in values.iter() {
            src.push_str(&format!("show{i}({value})\n"));
            want.push(format!("{value} {value} {value}"));
        }
    }
    assert_eq!(run(&src), want);
}

#[test]
fn test_padding_with_one_byte_and_longer_fills_counts_code_points() {
    let out = run(r#"import { print } from "std/io"
import { padStart, padEnd } from "std/string"
print("[${padStart("42", 5, "0")}][${padEnd("hi", 5, ".")}][${padStart("x", 3)}]")
print("[${padStart("ü€", 5, "-")}][${padEnd("日本", 4, " ")}]")
print("[${padStart("x", 6, "ab")}][${padEnd("x", 6, "abc")}]")
print("[${padStart("x", 4, "é")}][${padEnd("x", 6, "€→")}][${padStart("ü", 4, "日本")}]")
print("[${padStart("abcdef", 3, ".")}][${padEnd("abc", 3, "é")}][${padStart("abc", -1, "0")}][${padEnd("", 0, "ab")}]")
print("[${padStart("", 3, "0")}][${padEnd("a", 4, "")}]")
"#);
    assert_eq!(
        out,
        vec![
            "[00042][hi...][  x]",
            "[---ü€][日本  ]",
            "[ababax][xabcab]",
            "[éééx][x€→€→€][日本日ü]",
            "[abcdef][abc][abc][]",
            "[000][a]",
        ]
    );
}

/// A pattern searched often enough gets a second form for ASCII text; its answers, and those for
/// the non-ASCII text that follows, are the first form's.
#[test]
fn test_regex_answers_do_not_change_as_a_pattern_is_searched() {
    let out = run(r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { compile, isMatch, find, findAll, replaceAll, split } from "std/regex"

val re = compile("(?i)(\\w+)\\s(k\\d)\\b")
if re is Error then print("bad")
else
  val show = (s: String): String =>
    val m = re.find(s)
    val first = if m == null then "none" else "${m["groups"]} ${m["start"]} ${m["end"]}"
    return "${re.isMatch(s)} ${first} ${re.replaceAll(s, "$2=$1é")} ${re.split(s)} ${re.findAll(s).for(x => x)}"
  val ascii = "- ab K1, cd k2x ef K3"
  val wide = "é héllo\u{00a0}k١ ab K1"
  val before = [show(ascii), show(wide)]
  range(0, 2000).for(i => re.isMatch(ascii))
  print("${before[0] == show(ascii)} ${before[1] == show(wide)}")
  print(before[0])
  print(before[1])
"#);
    assert_eq!(out[0], "true true");
    assert!(out[1].starts_with(r#"true ["ab K1", "ab", "K1"] 2 7 - K1=abé, cd k2x K3=efé"#), "{}", out[1]);
    assert!(out[2].starts_with(r#"true ["héllo k١", "héllo", "k١"]"#) || out[2].starts_with("true [\"héllo\u{a0}k١\""), "{}", out[2]);
}

#[test]
fn test_hex_encode_and_code_points() {
    let out = run(r#"import { print } from "std/io"
import { hexEncode } from "std/encoding"
import { fromCodePoints } from "std/string"

print(hexEncode([0, 15, 16, 127, 128, 255]))
print("[${hexEncode([])}]")
print(fromCodePoints([76, 105, 110, 0, 127]))
print("[${fromCodePoints([])}] ${fromCodePoints([104, 233, 128512, -1, 55296, 33])}")
"#);
    assert_eq!(out, ["000f107f80ff", "[]", "Lin\u{0}\u{7f}", "[] hé😀!"]);
}

/// A `trim`, `replace` or case change that leaves a string as it is gives the same string back. The
/// result still behaves as its own: appending to it or to its source does not change the other, it
/// stays when the source is overwritten, and it can be stored and sent to a thread.
#[test]
fn test_string_left_unchanged_by_a_transform_is_still_independent() {
    let out = run_rc_strict(r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { trim, trimStart, trimEnd, replace, replaceAll, toUpper, toLower, join } from "std/string"
import { async, await } from "std/async"

val kept: String[] = []
val byName: { String: String } = {}

val step = (i: Int32): String =>
  var source = "item ${i} of the list"
  var trimmed = source.trim()
  val swapped = source.replaceAll("#", "no")
  val lower = source.toLower()
  kept.push(source.trimStart())
  byName["k${i % 3}"] = source.trimEnd()
  trimmed = "${trimmed}, more"
  source = "${source}!"
  val again = source.replace("#", "no")
  source = "${source.trim()}?"
  var self = "row ${i}"
  self = self.trim()
  self = "${self.replaceAll("#", "")}."
  self = "${self}${self.trim()}"
  return "${source}|${trimmed}|${swapped}|${lower}|${again}|${self}"

val lines = range(0, 200).map(i => step(i))
print(lines[0])
print(lines[199])
print("${kept.length()} ${kept[0]} ${kept[199]}")
print("${byName["k0"] ?? ""} ${byName["k1"] ?? ""}")

var shared = "sent to a thread ${lines.length()}"
val same = shared.trim()
val p = async(() => "${same.replaceAll("#", "")} ${same.toLower()}")
shared = "${shared}!"
print(await(p))
print("${shared}|${same}")
print("[${"".trim()}${"abc".replaceAll("", "")}${"ABC".toUpper()}]")
"##);
    assert_eq!(
        out,
        [
            "item 0 of the list!?|item 0 of the list, more|item 0 of the list|item 0 of the list|item 0 of the list!|row 0.row 0.",
            "item 199 of the list!?|item 199 of the list, more|item 199 of the list|item 199 of the list|item 199 of the list!|row 199.row 199.",
            "200 item 0 of the list item 199 of the list",
            "item 198 of the list item 199 of the list",
            "sent to a thread 200 sent to a thread 200",
            "sent to a thread 200!|sent to a thread 200",
            "[abcABC]",
        ]
    );
}

// Interpolations of strings, integers and booleans are written by generated code; a float part, or
// too many parts, goes through the runtime. Both must give the same text.
#[test]
fn test_interpolation_written_in_place_matches_to_string() {
    let out = run(r#"import { print } from "std/io"
import { toString, substring, lengthBytes } from "std/string"
import { length } from "std/iter"

val a: Int8 = -128
val b: Int16 = -32768
val c: Int32 = -2147483647 - 1
val d: Int64 = -9223372036854775807 - 1
val e: UInt8 = 255
val f: UInt16 = 65535
val g: UInt32 = 4294967295
val h: UInt64 = 18446744073709551615
val empty = ""
val wide = "né€😀"
print("${a} ${b} ${c} ${d}")
print("${e} ${f} ${g} ${h}")
print("${0}${9}${10}${99}${100}${-1}${true}${false}")
print("${empty}${empty}".length().toString())
val mixed = "${wide}-${1}-${wide}"
print("${mixed} ${mixed.length()} ${mixed.lengthBytes()} ${mixed.substring(1, 2)}")
val half = 0.5
print("${wide}${half}${true}${d}")

var seen = "first"
val next = (): String =>
  seen = "${seen}+"
  return "later"
print("${seen} ${next()} ${seen}")

val n = 7
print("${n},${n},${n},${n},${n},${n},${n},${n},${n},${n},${n},${n},${n},${n},${n},${n},${n}")
"#);
    assert_eq!(
        out,
        [
            "-128 -32768 -2147483648 -9223372036854775808",
            "255 65535 4294967295 18446744073709551615",
            "091099100-1truefalse",
            "0",
            "né€😀-1-né€😀 11 23 é",
            "né€😀0.5true-9223372036854775808",
            "first later first+",
            "7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7,7",
        ]
    );
}

// An unsigned value taken from a list, record, map or iterator must behave as the same value held in a
// typed `val`, whatever consumes it. Each line is `name<tab>got<tab>want`.
const UNSIGNED_CONSUMERS: &str = r#"import { print } from "std/io"
import { map, filter, reduce, for, range } from "std/iter"
import { sort, sortBy, max, min, push } from "std/array"
import { values, keys } from "std/object"
import { toString, join } from "std/string"
import { toJson } from "std/json"

type R = { "v": T }
val a: T = MAX
val b: T = HIGH
val one: T = 1
val three: T = 3
val list: T[] = [a, b, one]
val recs: R[] = [{ "v": a }, { "v": b }, { "v": one }]
val held: { String: T } = { "a": a, "b": b, "c": one }
val want = "${a},${b},${one}"
val check = (name: String, got: String, expect: String): Null => print("${name}\t${got}\t${expect}")

check("map interpolation", list.map(x => "${x}").join(","), want)
check("map toString", list.map(toString).join(","), want)
check("map method", list.map(x => x.toString()).join(","), want)
check("map with text", list.map(x => "<${x}>").join(","), "<${a}>,<${b}>,<${one}>")
check("record field", recs.map(r => "${r["v"]}").join(","), want)
check("map values", held.values().map(x => "${x}").join(","), want)
check("indexed", range(0, 3).map(i => "${list[i]}").join(","), want)
check("filter", list.filter(x => x > one).map(toString).join(","), "${a},${b}")
check("reduce", list.reduce("", (s, x) => "${s}${x};"), "${a};${b};${one};")
var seen: String[] = []
list.for(x => seen.push("${x}"))
check("for", seen.join(","), want)
check("sortBy", list.sortBy(x => x).map(toString).join(","), "${one},${b},${a}")
check("sort", list.sort((p, q) => if p < q then -1 else if p > q then 1 else 0).map(toString).join(","), "${one},${b},${a}")
check("max and min", "${list.max()} ${list.min()}", "${a} ${one}")
check("comparisons", list.map(x => "${x > b} ${x == a} ${x < b}").join(","), "${a > b} ${a == a} ${a < b},${b > b} ${b == a} ${b < b},${one > b} ${one == a} ${one < b}")
check("division", list.map(x => "${x / three} ${x % three}").join(","), "${a / three} ${a % three},${b / three} ${b % three},${one / three} ${one % three}")
check("shift", list.map(x => "${x >> one}").join(","), "${a >> one},${b >> one},${one >> one}")
val float = (x: T): Float64 => x
check("to Float64", list.map(x => "${float(x)}").join(","), "${float(a)},${float(b)},${float(one)}")
val wide = (x: T): UInt64 => x
check("to wider", list.map(x => "${wide(x)}").join(","), want)
check("toJson", list.map(x => toJson(x)).join(","), want)
check("toJson of list", toJson(list), "[${a},${b},${one}]")
check("list text", toString(list), "[${a}, ${b}, ${one}]")
"#;

#[test]
fn test_unsigned_elements_behave_as_typed_values() {
    let widths = [("UInt8", "255", "128"), ("UInt16", "65535", "32768"), ("UInt32", "4294967295", "2147483648"), ("UInt64", "18446744073709551615", "9223372036854775808")];
    let mut wrong = Vec::new();
    for (width, top, high) in widths {
        let source = UNSIGNED_CONSUMERS.replace("MAX", top).replace("HIGH", high).replace(": T", &format!(": {width}")).replace("T[]", &format!("{width}[]")).replace("String: T ", &format!("String: {width} "));
        for line in run(&source) {
            let fields: Vec<&str> = line.split('\t').collect();
            if fields[1] != fields[2] {
                wrong.push(format!("{width} {line}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn test_large_uint64_interpolates_unsigned() {
    let got = run(
        r#"import { print } from "std/io"
import { map } from "std/iter"
import { join } from "std/string"

val x: UInt64 = 9223372036854775808
val list: UInt64[] = [x, 18446744073709551615]
print("${x}")
print("x=${x}, last=${list[1]};")
print(list.map(v => "${v}").join(","))
print(list.map(v => "<${v}>").join(","))
val wrapped = list.map(v => "[${v}]")
print(wrapped.join(","))
"#,
    );
    assert_eq!(
        got,
        vec![
            "9223372036854775808",
            "x=9223372036854775808, last=18446744073709551615;",
            "9223372036854775808,18446744073709551615",
            "<9223372036854775808>,<18446744073709551615>",
            "[9223372036854775808],[18446744073709551615]",
        ]
    );
}

#[test]
fn test_a_string_over_4_gb_faults_before_it_is_made() {
    for expr in [r#""abc".repeat(2000000000)"#, r#""x".padStart(2000000000, "€")"#, r#""x".padEnd(2000000000, "€")"#] {
        let err = run_expect_err(&format!(
            r#"import {{ print }} from "std/io"
import {{ repeat, padStart, padEnd }} from "std/string"
print({expr})
"#
        ));
        assert!(err.contains("combined length exceeds 4 GB"), "{expr}: {err}");
    }
}

#[test]
fn test_a_string_over_4_gb_is_an_error_at_an_async_boundary() {
    let out = run(r#"import { print } from "std/io"
import { repeat } from "std/string"
import { async, await } from "std/async"
val made = await(async(() => "abc".repeat(2000000000)))
if made is Error then print(made["message"]) else print("made")
"#);
    assert_eq!(out, vec!["Runtime error: string overflow: combined length exceeds 4 GB"]);
}

#[test]
fn test_indexing_short_non_ascii_strings() {
    let output = run(r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { length } from "std/array"
import { at, charCode, substring, indexOf, padStart } from "std/string"

val show = (s: String): Null =>
  var codes = ""
  range(0, s.length()).for(i => codes = "${codes}${s.charCode(i)},")
  print(codes)
  print("${s.at(1)}|${s.at(-1)}|${s.at(9)}|${s.charCode(-2)}|${s.charCode(-10)}|${s.charCode(9)}")
  print("${s.substring(1, 4)}|${s.substring(-3)}|${s.substring(3, 1)}|${s.indexOf("b")}|${s.indexOf("b", 4)}|${s.padStart(9, "é€")}")

show("£a€b😀b")
"#);
    assert_eq!(
        output,
        vec!["163,97,8364,98,128512,98,", "a|b||128512|-1|-1", "a€b|b😀b||3|5|é€é£a€b😀b"]
    );
}

#[test]
fn test_substring_bytes_offset_inside_a_character_is_an_error() {
    for (call, offset) in [
        ("substringBytes(\"é\", 0, 1)", "1"),
        ("substringBytes(\"é\", 1, 2)", "1"),
        ("substringBytes(\"a€b\", 2, 2)", "2"),
        ("substringBytes(\"a😀b\", -3, 6)", "3"),
    ] {
        let err = run_expect_err(&format!(
            "import {{ print }} from \"std/io\"\nimport {{ substringBytes }} from \"std/string\"\nprint({call})\n"
        ));
        assert!(
            err.contains(&format!("Runtime error: substringBytes: offset {offset} is inside a character")),
            "{call}: {err}"
        );
    }
}

#[test]
fn test_substring_bytes_error_is_caught_at_an_async_boundary_and_for_a_map_key() {
    let source = r#"import { print } from "std/io"
import { substringBytes } from "std/string"
import { async, await } from "std/async"
val whole = (s: String): Int32 =>
  var seen: { String: Int32 } = {}
  seen[s.substringBytes(0, 2)] = 1
  return seen[s.substringBytes(0, 2)] ?? 0
val split = (s: String): Int32 =>
  var seen: { String: Int32 } = {}
  seen[s.substringBytes(0, 1)] = 1
  return 1
print("${whole("é")}")
val made = await(async(() => split("é")))
if made is Error then print(made["message"]) else print("made")
val cut = await(async(() => substringBytes("é", 1, 2)))
if cut is Error then print(cut["message"]) else print("cut")
"#;
    let expected = vec![
        "1",
        "Runtime error: substringBytes: offset 1 is inside a character (start = 0, end = 1)",
        "Runtime error: substringBytes: offset 1 is inside a character (start = 1, end = 2)",
    ];
    assert_eq!(run(source), expected);
    assert_eq!(run_no_opt(source), expected);
}

#[test]
fn test_substring_bytes_as_a_map_key_counts_negative_offsets_from_the_end() {
    let source = r#"import { print } from "std/io"
import { substringBytes } from "std/string"
val probe = (s: String, start: Int32, end: Int32): Int32 =>
  var seen: { String: Int32 } = {}
  seen["llo"] = 1
  seen["he"] = 2
  seen[""] = 3
  return seen[s.substringBytes(start, end)] ?? 0
print("${probe("hello", -3, 5)} ${probe("hello", 0, -3)} ${probe("hello", -9, 2)} ${probe("hello", 4, -4)}")
"#;
    assert_eq!(run(source), vec!["1 2 2 3"]);
    assert_eq!(run_no_opt(source), vec!["1 2 2 3"]);
}

/// A fused map key is checked only when its lookup misses or the key is empty. Every offset pair, on
/// a hit, a miss and an empty slice, against the same operation on a slice made into a string.
#[test]
fn test_substring_bytes_as_a_map_key_agrees_with_the_string_for_every_offset_pair() {
    let source = r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { substringBytes } from "std/string"
import { async, await } from "std/async"

val filled = (): { String: Int32 } =>
  val m: { String: Int32 } = {}
  m["a"] = 1
  m["é"] = 2
  m["é€"] = 3
  m["b€"] = 4
  m[""] = 5
  return m
val made = (s: String, a: Int32, b: Int32): String =>
  val k = substringBytes(s, a, b)
  return "${k}"
val read = (s: String, a: Int32, b: Int32): String =>
  val m = filled()
  return "${m[made(s, a, b)]}"
val readFused = (s: String, a: Int32, b: Int32): String =>
  val m = filled()
  return "${m[substringBytes(s, a, b)]}"
val count = (s: String, a: Int32, b: Int32): String =>
  val m = filled()
  val k = made(s, a, b)
  m[k] = (m[k] ?? 0) + 10
  return "${m}"
val countFused = (s: String, a: Int32, b: Int32): String =>
  val m = filled()
  val k = substringBytes(s, a, b)
  m[k] = (m[k] ?? 0) + 10
  return "${m}"
val write = (s: String, a: Int32, b: Int32): String =>
  val m = filled()
  m[made(s, a, b)] = 9
  return "${m}"
val writeFused = (s: String, a: Int32, b: Int32): String =>
  val m = filled()
  m[substringBytes(s, a, b)] = 9
  return "${m}"

var bad = 0
var faults = 0
for(["aé€b€", "é", "", "a"], s =>
  range(-12, 13).for(a =>
    range(-12, 13).for(b =>
      val results = [
        await(async(() => read(s, a, b))), await(async(() => readFused(s, a, b))),
        await(async(() => count(s, a, b))), await(async(() => countFused(s, a, b))),
        await(async(() => write(s, a, b))), await(async(() => writeFused(s, a, b)))
      ]
      if results[0] is Error then faults = faults + 1
      range(0, 3).for(i =>
        if "${results[i * 2]}" != "${results[i * 2 + 1]}" then
          bad = bad + 1
          print("${s} ${a} ${b}: ${results[i * 2]} / ${results[i * 2 + 1]}")
      )
    )
  )
)
print("${faults > 0} ${bad}")
"#;
    assert_eq!(run(source), vec!["true 0"]);
    assert_eq!(run_no_opt(source), vec!["true 0"]);
}

/// The check of a fused key waits for its lookup only when nothing a program can see comes first.
#[test]
fn test_substring_bytes_as_a_map_key_raises_its_error_before_what_follows_it() {
    for body in [
        "val k = substringBytes(s, 0, 1)\n  print(\"after\")\n  return m[k] ?? 0",
        "m[substringBytes(s, 0, 1)] = loud()\n  return 0",
    ] {
        let source = format!(
            "import {{ print }} from \"std/io\"\nimport {{ substringBytes }} from \"std/string\"\n\
             val loud = (): Int32 =>\n  print(\"after\")\n  return 1\n\
             val probe = (s: String): Int32 =>\n  val m: {{ String: Int32 }} = {{}}\n  {body}\n\
             print(\"before\")\nprint(probe(\"é\"))\n"
        );
        let err = run_expect_err(&source);
        assert!(err.contains("offset 1 is inside a character"), "{body}: {err}");
        assert!(!err.contains("after"), "{body}: {err}");
    }
}

/// `indexOf` and `lastIndexOf` with a position, on texts long enough to keep a cursor, against a
/// search over the array of characters.
#[test]
fn test_searching_from_a_position_in_non_ascii_text_agrees_with_an_array_of_characters() {
    let source = r#"import { print } from "std/io"
import { for, range, map, reduce } from "std/iter"
import { length } from "std/array"
import { indexOf, lastIndexOf, fromCodePoints } from "std/string"
import { toInt32 } from "std/number"

var seed: Int64 = 12345
val random = (below: Int32): Int32 =>
  seed = (seed * 1103515245 + 12345) % 2147483648
  val bound: Int64 = below
  return ((seed / 65536) % bound).toInt32()

val alphabet: Int32[] = [97, 233, 8364, 128512]
val makeCodes = (n: Int32): Int32[] => range(0, n).map(i => alphabet[random(4)])

val matches = (codes: Int32[], at: Int32, wanted: Int32[]): Boolean =>
  if at + wanted.length() > codes.length() then
    return false
  return range(0, wanted.length()).reduce(true, (all, i) => all && codes[at + i] == wanted[i])

val first = (codes: Int32[], wanted: Int32[], asked: Int32): Int32 =>
  val from = if asked > codes.length() then codes.length() else asked
  return range(0, codes.length() + 1).reduce(-1, (found, at) =>
    if found < 0 && at >= from && matches(codes, at, wanted) then at else found
  )

val last = (codes: Int32[], wanted: Int32[], from: Int32): Int32 =>
  return range(0, codes.length() + 1).reduce(-1, (found, at) =>
    if at <= from && matches(codes, at, wanted) then at else found
  )

val one = makeCodes(150)
val two = makeCodes(230)
val texts = [fromCodePoints(one), fromCodePoints(two)]
val codes = [one, two]
var wrong = 0
var sum = 0
range(0, 900).for(step =>
  val which = random(2)
  val have = codes[which]
  val from = if step < 250 then step - 5 else if step < 500 then 500 - step else random(have.length() + 20) - 10
  val start = random(have.length())
  val size = if step % 11 == 0 then 0 else 1 + random(3)
  val wanted: Int32[] = range(start, if start + size > have.length() then have.length() else start + size).map(i => have[i])
  val needle = fromCodePoints(wanted)
  val a = texts[which].indexOf(needle, from)
  val b = texts[which].lastIndexOf(needle, from)
  if a != first(have, wanted, from) then wrong = wrong + 1
  if b != last(have, wanted, from) then wrong = wrong + 1
  sum = sum + a + b
)
print("${wrong} ${sum > 0}")

// A search loop.
var found = 0
var at = 0
range(0, 151).for(i =>
  val next = texts[0].indexOf("é", at)
  if next >= 0 then
    found = found + 1
    at = next + 1
  else
    at = 151
)
print("${found == one.reduce(0, (n, c) => if c == 233 then n + 1 else n)}")
"#;
    assert_eq!(run(source), vec!["0 true", "true"]);
    assert_eq!(run_no_opt(source), vec!["0 true", "true"]);
}

// A merge of string constants has no count to manage; a merge of a constant and a built string does.
const CONSTANT_STRING_PROG: &str = r#"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { join } from "std/string"

type S = { "kind": "idle" } | { "kind": "busy", "n": Int32 }

val changed = (a: S, b: S): Boolean => a["kind"] != b["kind"]

val name = (s: S): String => s["kind"]

val pick = (i: Int32): String => if i % 3 == 0 then "a" else if i % 3 == 1 then "bb" else "ccc"

val mixed = (i: Int32): String => if i % 2 == 0 then "even" else "odd ${i}"

val states: S[] = [{ "kind": "idle" }, { "kind": "busy", "n": 1 }]
val kept: String[] = []
val byName: { String: String } = {}
var last = "none"
var changes = 0
var size = 0
range(0, N).for(i =>
  val a = states[i % 2]
  val b = states[(i / 2) % 2]
  if changed(a, b) then changes = changes + 1
  val word = pick(i)
  val other = mixed(i)
  size = size + word.length() + other.length() + name(a).length()
  if i % 7 == 0 then
    kept.push(name(b))
    kept.push(word)
    kept.push(other)
  byName[word] = other
  last = if i % 5 == 0 then word else other
)
print("${changes} ${size} ${last}")
print(kept.join(","))
print("${byName}")
"#;

#[test]
fn test_merged_string_constants_keep_their_values() {
    let source = CONSTANT_STRING_PROG.replace('N', "30");
    let out = run(&source);
    assert_eq!(out, run_no_opt(&source));
    assert_eq!(out[0], "15 325 odd 29");
    assert!(out[1].starts_with("idle,a,even,busy,bb,odd 7,busy,ccc,even"), "{}", out[1]);
}

#[test]
fn test_merged_string_constants_are_not_released() {
    let ir = build_ir(
        r#"type S = { "kind": "idle" } | { "kind": "busy", "n": Int32 }
val changed = (a: S, b: S): Boolean => a["kind"] != b["kind"]
val x = changed({ "kind": "idle" }, { "kind": "busy", "n": 1 })
"#,
    );
    let body = ir_function(&ir, "changed");
    assert!(!body.contains("lin_string_release"), "{body}");
}

const PARSE_FAULT_SRC: &str = r##"import { print } from "std/io"
import { parseInt32, parseInt64, parseUInt8, parseUInt16, parseUInt32, parseUInt64, parseFloat32, parseFloat64 } from "std/number"
import { substring, split, toString, repeat, contains } from "std/string"
import { map } from "std/iter"
import { async, await } from "std/async"

val show = (p: Promise<String | Error>): Null =>
  val r = await(p)
  match r
    is Error =>
      val [path, message] = r["message"].split(": parse")
      print("${path.contains(".lin:")} parse${message}")
    else => print(r)
show(async(() => toString(parseInt32("abc"))))
show(async(() => toString(parseInt32(substring("<abc>", 1, 4)))))
show(async(() => toString(parseInt32(split("k,abc", ",")[1]))))
show(async(() => toString(parseInt32("12x4"))))
show(async(() => toString(parseInt32(substring("<12x4>", 1, 5)))))
show(async(() => toString(parseInt32(split("k,12x4", ",")[1]))))
show(async(() => toString(parseInt32(""))))
show(async(() => toString(parseInt32(substring("<>", 1, 1)))))
show(async(() => toString(parseInt32(split("k,", ",")[1]))))
show(async(() => toString(parseInt32("999999999999999999999"))))
show(async(() => toString(parseInt32(substring("<999999999999999999999>", 1, 22)))))
show(async(() => toString(parseInt32(split("k,999999999999999999999", ",")[1]))))
show(async(() => toString(parseInt64("abc"))))
show(async(() => toString(parseInt64(substring("<abc>", 1, 4)))))
show(async(() => toString(parseInt64(split("k,abc", ",")[1]))))
show(async(() => toString(parseInt64("12x4"))))
show(async(() => toString(parseInt64(substring("<12x4>", 1, 5)))))
show(async(() => toString(parseInt64(split("k,12x4", ",")[1]))))
show(async(() => toString(parseInt64(""))))
show(async(() => toString(parseInt64(substring("<>", 1, 1)))))
show(async(() => toString(parseInt64(split("k,", ",")[1]))))
show(async(() => toString(parseInt64("999999999999999999999"))))
show(async(() => toString(parseInt64(substring("<999999999999999999999>", 1, 22)))))
show(async(() => toString(parseInt64(split("k,999999999999999999999", ",")[1]))))
show(async(() => toString(parseUInt8("abc"))))
show(async(() => toString(parseUInt8(substring("<abc>", 1, 4)))))
show(async(() => toString(parseUInt8(split("k,abc", ",")[1]))))
show(async(() => toString(parseUInt8("12x4"))))
show(async(() => toString(parseUInt8(substring("<12x4>", 1, 5)))))
show(async(() => toString(parseUInt8(split("k,12x4", ",")[1]))))
show(async(() => toString(parseUInt8(""))))
show(async(() => toString(parseUInt8(substring("<>", 1, 1)))))
show(async(() => toString(parseUInt8(split("k,", ",")[1]))))
show(async(() => toString(parseUInt8("999999999999999999999"))))
show(async(() => toString(parseUInt8(substring("<999999999999999999999>", 1, 22)))))
show(async(() => toString(parseUInt8(split("k,999999999999999999999", ",")[1]))))
show(async(() => toString(parseUInt16("abc"))))
show(async(() => toString(parseUInt16(substring("<abc>", 1, 4)))))
show(async(() => toString(parseUInt16(split("k,abc", ",")[1]))))
show(async(() => toString(parseUInt16("12x4"))))
show(async(() => toString(parseUInt16(substring("<12x4>", 1, 5)))))
show(async(() => toString(parseUInt16(split("k,12x4", ",")[1]))))
show(async(() => toString(parseUInt16(""))))
show(async(() => toString(parseUInt16(substring("<>", 1, 1)))))
show(async(() => toString(parseUInt16(split("k,", ",")[1]))))
show(async(() => toString(parseUInt16("999999999999999999999"))))
show(async(() => toString(parseUInt16(substring("<999999999999999999999>", 1, 22)))))
show(async(() => toString(parseUInt16(split("k,999999999999999999999", ",")[1]))))
show(async(() => toString(parseUInt32("abc"))))
show(async(() => toString(parseUInt32(substring("<abc>", 1, 4)))))
show(async(() => toString(parseUInt32(split("k,abc", ",")[1]))))
show(async(() => toString(parseUInt32("12x4"))))
show(async(() => toString(parseUInt32(substring("<12x4>", 1, 5)))))
show(async(() => toString(parseUInt32(split("k,12x4", ",")[1]))))
show(async(() => toString(parseUInt32(""))))
show(async(() => toString(parseUInt32(substring("<>", 1, 1)))))
show(async(() => toString(parseUInt32(split("k,", ",")[1]))))
show(async(() => toString(parseUInt32("999999999999999999999"))))
show(async(() => toString(parseUInt32(substring("<999999999999999999999>", 1, 22)))))
show(async(() => toString(parseUInt32(split("k,999999999999999999999", ",")[1]))))
show(async(() => toString(parseUInt64("abc"))))
show(async(() => toString(parseUInt64(substring("<abc>", 1, 4)))))
show(async(() => toString(parseUInt64(split("k,abc", ",")[1]))))
show(async(() => toString(parseUInt64("12x4"))))
show(async(() => toString(parseUInt64(substring("<12x4>", 1, 5)))))
show(async(() => toString(parseUInt64(split("k,12x4", ",")[1]))))
show(async(() => toString(parseUInt64(""))))
show(async(() => toString(parseUInt64(substring("<>", 1, 1)))))
show(async(() => toString(parseUInt64(split("k,", ",")[1]))))
show(async(() => toString(parseUInt64("999999999999999999999"))))
show(async(() => toString(parseUInt64(substring("<999999999999999999999>", 1, 22)))))
show(async(() => toString(parseUInt64(split("k,999999999999999999999", ",")[1]))))
show(async(() => toString(parseFloat32("abc"))))
show(async(() => toString(parseFloat32(substring("<abc>", 1, 4)))))
show(async(() => toString(parseFloat32(split("k,abc", ",")[1]))))
show(async(() => toString(parseFloat32("12x4"))))
show(async(() => toString(parseFloat32(substring("<12x4>", 1, 5)))))
show(async(() => toString(parseFloat32(split("k,12x4", ",")[1]))))
show(async(() => toString(parseFloat32(""))))
show(async(() => toString(parseFloat32(substring("<>", 1, 1)))))
show(async(() => toString(parseFloat32(split("k,", ",")[1]))))
show(async(() => toString(parseFloat64("abc"))))
show(async(() => toString(parseFloat64(substring("<abc>", 1, 4)))))
show(async(() => toString(parseFloat64(split("k,abc", ",")[1]))))
show(async(() => toString(parseFloat64("12x4"))))
show(async(() => toString(parseFloat64(substring("<12x4>", 1, 5)))))
show(async(() => toString(parseFloat64(split("k,12x4", ",")[1]))))
show(async(() => toString(parseFloat64(""))))
show(async(() => toString(parseFloat64(substring("<>", 1, 1)))))
show(async(() => toString(parseFloat64(split("k,", ",")[1]))))
show(async(() => toString(["1", "x"].map(parseInt32))))
show(async(() => toString(parseFloat64("ab\n".repeat(30)))))
show(async(() => toString([parseInt32(" -7 "), parseInt32("+3"), parseInt32("\t007\n")])))
show(async(() => toString([parseFloat64(" 1e3 "), parseFloat64("1e999"), parseFloat64("-inf"), parseFloat64(".5"), parseFloat64("5.")])))
"##;

#[test]
fn test_parsing_text_that_is_not_a_number_is_a_fault_naming_the_text_and_the_call() {
    let want = vec![
        "true parseInt32: \"abc\" is not an Int32; tryParseInt32 returns null instead",
        "true parseInt32: \"abc\" is not an Int32; tryParseInt32 returns null instead",
        "true parseInt32: \"abc\" is not an Int32; tryParseInt32 returns null instead",
        "true parseInt32: \"12x4\" is not an Int32; tryParseInt32 returns null instead",
        "true parseInt32: \"12x4\" is not an Int32; tryParseInt32 returns null instead",
        "true parseInt32: \"12x4\" is not an Int32; tryParseInt32 returns null instead",
        "true parseInt32: \"\" is not an Int32; tryParseInt32 returns null instead",
        "true parseInt32: \"\" is not an Int32; tryParseInt32 returns null instead",
        "true parseInt32: \"\" is not an Int32; tryParseInt32 returns null instead",
        "true parseInt32: \"999999999999999999999\" is not an Int32; tryParseInt32 returns null instead",
        "true parseInt32: \"999999999999999999999\" is not an Int32; tryParseInt32 returns null instead",
        "true parseInt32: \"999999999999999999999\" is not an Int32; tryParseInt32 returns null instead",
        "true parseInt64: \"abc\" is not an Int64; tryParseInt64 returns null instead",
        "true parseInt64: \"abc\" is not an Int64; tryParseInt64 returns null instead",
        "true parseInt64: \"abc\" is not an Int64; tryParseInt64 returns null instead",
        "true parseInt64: \"12x4\" is not an Int64; tryParseInt64 returns null instead",
        "true parseInt64: \"12x4\" is not an Int64; tryParseInt64 returns null instead",
        "true parseInt64: \"12x4\" is not an Int64; tryParseInt64 returns null instead",
        "true parseInt64: \"\" is not an Int64; tryParseInt64 returns null instead",
        "true parseInt64: \"\" is not an Int64; tryParseInt64 returns null instead",
        "true parseInt64: \"\" is not an Int64; tryParseInt64 returns null instead",
        "true parseInt64: \"999999999999999999999\" is not an Int64; tryParseInt64 returns null instead",
        "true parseInt64: \"999999999999999999999\" is not an Int64; tryParseInt64 returns null instead",
        "true parseInt64: \"999999999999999999999\" is not an Int64; tryParseInt64 returns null instead",
        "true parseUInt8: \"abc\" is not a UInt8; tryParseUInt8 returns null instead",
        "true parseUInt8: \"abc\" is not a UInt8; tryParseUInt8 returns null instead",
        "true parseUInt8: \"abc\" is not a UInt8; tryParseUInt8 returns null instead",
        "true parseUInt8: \"12x4\" is not a UInt8; tryParseUInt8 returns null instead",
        "true parseUInt8: \"12x4\" is not a UInt8; tryParseUInt8 returns null instead",
        "true parseUInt8: \"12x4\" is not a UInt8; tryParseUInt8 returns null instead",
        "true parseUInt8: \"\" is not a UInt8; tryParseUInt8 returns null instead",
        "true parseUInt8: \"\" is not a UInt8; tryParseUInt8 returns null instead",
        "true parseUInt8: \"\" is not a UInt8; tryParseUInt8 returns null instead",
        "true parseUInt8: \"999999999999999999999\" is not a UInt8; tryParseUInt8 returns null instead",
        "true parseUInt8: \"999999999999999999999\" is not a UInt8; tryParseUInt8 returns null instead",
        "true parseUInt8: \"999999999999999999999\" is not a UInt8; tryParseUInt8 returns null instead",
        "true parseUInt16: \"abc\" is not a UInt16; tryParseUInt16 returns null instead",
        "true parseUInt16: \"abc\" is not a UInt16; tryParseUInt16 returns null instead",
        "true parseUInt16: \"abc\" is not a UInt16; tryParseUInt16 returns null instead",
        "true parseUInt16: \"12x4\" is not a UInt16; tryParseUInt16 returns null instead",
        "true parseUInt16: \"12x4\" is not a UInt16; tryParseUInt16 returns null instead",
        "true parseUInt16: \"12x4\" is not a UInt16; tryParseUInt16 returns null instead",
        "true parseUInt16: \"\" is not a UInt16; tryParseUInt16 returns null instead",
        "true parseUInt16: \"\" is not a UInt16; tryParseUInt16 returns null instead",
        "true parseUInt16: \"\" is not a UInt16; tryParseUInt16 returns null instead",
        "true parseUInt16: \"999999999999999999999\" is not a UInt16; tryParseUInt16 returns null instead",
        "true parseUInt16: \"999999999999999999999\" is not a UInt16; tryParseUInt16 returns null instead",
        "true parseUInt16: \"999999999999999999999\" is not a UInt16; tryParseUInt16 returns null instead",
        "true parseUInt32: \"abc\" is not a UInt32; tryParseUInt32 returns null instead",
        "true parseUInt32: \"abc\" is not a UInt32; tryParseUInt32 returns null instead",
        "true parseUInt32: \"abc\" is not a UInt32; tryParseUInt32 returns null instead",
        "true parseUInt32: \"12x4\" is not a UInt32; tryParseUInt32 returns null instead",
        "true parseUInt32: \"12x4\" is not a UInt32; tryParseUInt32 returns null instead",
        "true parseUInt32: \"12x4\" is not a UInt32; tryParseUInt32 returns null instead",
        "true parseUInt32: \"\" is not a UInt32; tryParseUInt32 returns null instead",
        "true parseUInt32: \"\" is not a UInt32; tryParseUInt32 returns null instead",
        "true parseUInt32: \"\" is not a UInt32; tryParseUInt32 returns null instead",
        "true parseUInt32: \"999999999999999999999\" is not a UInt32; tryParseUInt32 returns null instead",
        "true parseUInt32: \"999999999999999999999\" is not a UInt32; tryParseUInt32 returns null instead",
        "true parseUInt32: \"999999999999999999999\" is not a UInt32; tryParseUInt32 returns null instead",
        "true parseUInt64: \"abc\" is not a UInt64; tryParseUInt64 returns null instead",
        "true parseUInt64: \"abc\" is not a UInt64; tryParseUInt64 returns null instead",
        "true parseUInt64: \"abc\" is not a UInt64; tryParseUInt64 returns null instead",
        "true parseUInt64: \"12x4\" is not a UInt64; tryParseUInt64 returns null instead",
        "true parseUInt64: \"12x4\" is not a UInt64; tryParseUInt64 returns null instead",
        "true parseUInt64: \"12x4\" is not a UInt64; tryParseUInt64 returns null instead",
        "true parseUInt64: \"\" is not a UInt64; tryParseUInt64 returns null instead",
        "true parseUInt64: \"\" is not a UInt64; tryParseUInt64 returns null instead",
        "true parseUInt64: \"\" is not a UInt64; tryParseUInt64 returns null instead",
        "true parseUInt64: \"999999999999999999999\" is not a UInt64; tryParseUInt64 returns null instead",
        "true parseUInt64: \"999999999999999999999\" is not a UInt64; tryParseUInt64 returns null instead",
        "true parseUInt64: \"999999999999999999999\" is not a UInt64; tryParseUInt64 returns null instead",
        "true parseFloat32: \"abc\" is not a Float32; tryParseFloat32 returns null instead",
        "true parseFloat32: \"abc\" is not a Float32; tryParseFloat32 returns null instead",
        "true parseFloat32: \"abc\" is not a Float32; tryParseFloat32 returns null instead",
        "true parseFloat32: \"12x4\" is not a Float32; tryParseFloat32 returns null instead",
        "true parseFloat32: \"12x4\" is not a Float32; tryParseFloat32 returns null instead",
        "true parseFloat32: \"12x4\" is not a Float32; tryParseFloat32 returns null instead",
        "true parseFloat32: \"\" is not a Float32; tryParseFloat32 returns null instead",
        "true parseFloat32: \"\" is not a Float32; tryParseFloat32 returns null instead",
        "true parseFloat32: \"\" is not a Float32; tryParseFloat32 returns null instead",
        "true parseFloat64: \"abc\" is not a Float64; tryParseFloat64 returns null instead",
        "true parseFloat64: \"abc\" is not a Float64; tryParseFloat64 returns null instead",
        "true parseFloat64: \"abc\" is not a Float64; tryParseFloat64 returns null instead",
        "true parseFloat64: \"12x4\" is not a Float64; tryParseFloat64 returns null instead",
        "true parseFloat64: \"12x4\" is not a Float64; tryParseFloat64 returns null instead",
        "true parseFloat64: \"12x4\" is not a Float64; tryParseFloat64 returns null instead",
        "true parseFloat64: \"\" is not a Float64; tryParseFloat64 returns null instead",
        "true parseFloat64: \"\" is not a Float64; tryParseFloat64 returns null instead",
        "true parseFloat64: \"\" is not a Float64; tryParseFloat64 returns null instead",
        r#"true parseInt32: "x" is not an Int32; tryParseInt32 returns null instead"#,
        r#"true parseFloat64: "ab\nab\nab\nab\nab\nab\nab\nab\nab\nab\nab\nab\nab\na"... is not a Float64; tryParseFloat64 returns null instead"#,
        "[-7, 3, 7]",
        "[1000.0, inf, -inf, 0.5, 5.0]",
    ];
    assert_eq!(run(PARSE_FAULT_SRC), want);
    assert_eq!(run_env(PARSE_FAULT_SRC, &[("LIN_NO_PARSE_RANGE_FUSE", "1")]), want);
    if let Some(out) = run_asan_case(PARSE_FAULT_SRC, true, false) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_a_parse_fault_outside_async_ends_the_program() {
    let out = run_expecting_fault(
        "import { print } from \"std/io\"\nimport { parseInt32 } from \"std/number\"\nprint(parseInt32(\"12x4\"))\n",
    );
    assert!(out.contains(":3:17: parseInt32: \"12x4\" is not an Int32; tryParseInt32 returns null instead"), "{out}");
}
