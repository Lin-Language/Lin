//! Static numeric arrays (`lin_ir::static_array`) and the unrolled constant-trip tail loops
//! (`lin_ir::unroll_hint`).
//!
//! Each program is run as built and with the pass off (`LIN_NO_STATIC_ARRAY=1`, `LIN_NO_UNROLL_HINT=1`)
//! and both must print the same output; `LIN_STATIC_ARRAY_REPORT=1` then says which arrays became
//! static, so a case also fails when the representation silently stops applying.

#[allow(unused_imports)]
use super::*;

/// Build `source` with `envs` set and return stderr's `[static_array]` lines (without the prefix) and the
/// emitted LLVM IR (`LIN_EMIT_IR=1`, unoptimised when `no_opt`).
fn build_with(source: &str, envs: &[(&str, &str)], no_opt: bool) -> (Vec<String>, String) {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_static_{id}.lin"));
    let bin_path = ws.join(format!("target/lin_test_static_{id}"));
    let ll_path = ws.join(format!("target/lin_test_static_{id}.ll"));
    fs::write(&src_path, source).unwrap();
    let mut cmd = lin_cmd();
    cmd.args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_STATIC_ARRAY_REPORT", "1")
        .env("LIN_EMIT_IR", "1")
        .current_dir(&ws);
    if no_opt {
        cmd.env("LIN_NO_OPT", "1");
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("failed to invoke lin binary");
    let ll = fs::read_to_string(&ll_path).unwrap_or_default();
    let _ = fs::remove_file(&src_path);
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(&ll_path);
    assert!(out.status.success(), "build failed:\n{}", String::from_utf8_lossy(&out.stderr));
    let report = String::from_utf8_lossy(&out.stderr).lines().filter_map(|l| l.strip_prefix("[static_array] ")).map(str::to_string).collect();
    (report, ll)
}

fn report(source: &str) -> Vec<String> {
    build_with(source, &[], false).0
}

/// Run `source` with and without the passes; the output must match `want` both ways.
fn same_both_ways(source: &str, want: &[&str]) {
    assert_eq!(run(source), want, "as built");
    assert_eq!(run_env(source, &[("LIN_NO_STATIC_ARRAY", "1"), ("LIN_NO_UNROLL_HINT", "1")]), want, "with the passes off");
}

const HEAD: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { set, push, length } from "std/array"

val xs: Float64[] = [1.0, 2.0, 3.0]
"#;

fn with_tail(tail: &str) -> String {
    format!("{HEAD}{tail}")
}

fn assert_heap(source: &str, why: &str, want: &[&str]) {
    let r = report(source);
    assert!(r.iter().any(|l| l.contains("heap array") && l.contains(why)), "expected a heap array rejected for `{why}`:\n{}", r.join("\n"));
    same_both_ways(source, want);
}

#[test]
fn test_static_array_written_by_elements_across_functions() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { set, length } from "std/array"

val xs: Float64[] = [1.0, 2.0, 3.0]
val ys: Int32[] = [10, 20, 30, 40]

val bump = (a: Float64[], i: Int32): Null =>
  set(a, i, a[i] + 1.5)

val sumTo = (i: Int32, acc: Float64): Float64 =>
  return if i >= 3 then acc else sumTo(i + 1, acc + xs[i])

bump(xs, 1)
set(xs, 0, 5.0)
set(ys, 3, ys[3] + length(ys))
print("sum=${toString(sumTo(0, 0.0))} n=${toString(length(xs))} last=${toString(ys[3])}")
"#;
    let r = report(src);
    assert!(r.iter().any(|l| l.ends_with("static, Float64[3]")), "{}", r.join("\n"));
    assert!(r.iter().any(|l| l.ends_with("static, Int32[4]")), "{}", r.join("\n"));
    same_both_ways(src, &["sum=11.5 n=3 last=44"]);
}

#[test]
fn test_static_array_out_of_range_access_still_faults() {
    let write = with_tail("val at = (i: Int32): Null => set(xs, i, 1.0)\nat(0 - 1)\nprint(\"unreachable\")\n");
    assert!(report(&write).iter().any(|l| l.ends_with("static, Float64[3]")));
    run_expecting_fault(&write);
    let read = with_tail("val at = (i: Int32): Float64 => xs[i]\nprint(toString(at(3)))\n");
    assert!(report(&read).iter().any(|l| l.ends_with("static, Float64[3]")));
    run_expecting_fault(&read);
}

#[test]
fn test_array_pushed_to_stays_a_heap_array() {
    assert_heap(&with_tail("push(xs, 4.0)\nprint(toString(length(xs)))\n"), "Call", &["4"]);
}

#[test]
fn test_array_returned_from_a_function_stays_a_heap_array() {
    assert_heap(&with_tail("val get = (): Float64[] => xs\nprint(toString(length(get())))\n"), "returned", &["3"]);
}

#[test]
fn test_array_passed_to_a_function_that_returns_it_stays_a_heap_array() {
    assert_heap(&with_tail("val id = (a: Float64[]): Float64[] => a\nprint(toString(id(xs)[1]))\n"), "Call", &["2.0"]);
}

#[test]
fn test_array_stored_in_a_record_stays_a_heap_array() {
    assert_heap(&with_tail("val holder = { \"a\": xs }\nprint(toString(holder[\"a\"][2]))\n"), "heap array", &["3.0"]);
}

#[test]
fn test_printed_array_stays_a_heap_array() {
    assert_heap(&with_tail("print(toString(xs))\n"), "heap array", &["[1.0, 2.0, 3.0]"]);
}

#[test]
fn test_reassigned_array_stays_a_heap_array() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

var ys: Float64[] = [1.0]
ys = [2.0, 3.0]
print(toString(length(ys)))
"#;
    assert_heap(src, "stored more than once", &["2"]);
}

#[test]
fn test_array_not_a_literal_or_not_scalar_stays_a_heap_array() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

val build = (): Float64[] => [1.0, 2.0]
val zs: Float64[] = build()
val ss: String[] = ["a", "b"]
print(toString(length(zs) + length(ss)))
"#;
    let r = report(src);
    assert!(r.iter().any(|l| l.contains("not an array literal")), "{}", r.join("\n"));
    assert!(r.iter().any(|l| l.contains("not flat scalars")), "{}", r.join("\n"));
    same_both_ways(src, &["4"]);
}

#[test]
fn test_array_spread_into_another_stays_a_heap_array() {
    assert_heap(&with_tail("val zs: Float64[] = [...xs, 9.0]\nprint(toString(length(zs)))\n"), "heap array", &["4"]);
}

#[test]
fn test_static_array_printed_length_and_closure_reads() {
    let src = with_tail("val mk = (): (() => Float64) => () => xs[2]\nval f = mk()\nset(xs, 2, 7.0)\nprint(toString(f()))\nprint(toString(length(xs)))\n");
    assert!(report(&src).iter().any(|l| l.ends_with("static, Float64[3]")), "{}", report(&src).join("\n"));
    same_both_ways(&src, &["7.0", "3"]);
}

/// Whether the LLVM function `name` is `alwaysinline` (its attribute group says so).
fn always_inline(ll: &str, name: &str) -> bool {
    let def = ll.lines().find(|l| l.starts_with("define") && l.contains(&format!("@{name}("))).unwrap_or_else(|| panic!("{name} is defined"));
    let group = def.rsplit('#').next().unwrap().trim_end_matches(" {").trim();
    ll.lines().any(|l| l.starts_with(&format!("attributes #{group} =")) && l.contains("alwaysinline"))
}

const LOOP_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { set } from "std/array"

val acc: Float64[] = [0.0, 0.0, 0.0]

val pairs = (i: Int32, j: Int32): Null =>
  return if i >= 2 then
    null
  else if j >= 3 then
    pairs(i + 1, i + 2)
  else
    set(acc, i, acc[i] + 1.0)
    set(acc, j, acc[j] + 2.0)
    pairs(i, j + 1)

val step = (): Null =>
  pairs(0, 1)

val run = (n: Int32): Null =>
  return if n >= 1000 then
    null
  else
    step()
    run(n + 1)

run(0)
print("${toString(acc[0])} ${toString(acc[1])} ${toString(acc[2])}")
"#;

#[test]
fn test_constant_trip_tail_loop_is_inlined_and_unrolled() {
    same_both_ways(LOOP_SRC, &["2000.0 3000.0 4000.0"]);
    let (_, ll) = build_with(LOOP_SRC, &[], true);
    assert!(always_inline(&ll, "pairs"));
    assert!(always_inline(&ll, "step"), "the thin driver is inlined with its loop");
    assert!(ll.contains("llvm.loop.unroll.full"));
    assert!(!always_inline(&ll, "run"), "a loop that counts to 1000 is not unrolled");
}

#[test]
fn test_tail_loop_started_from_a_runtime_value_is_not_hinted() {
    let src = LOOP_SRC.replace("val step = (): Null =>\n  pairs(0, 1)", "val step = (k: Int32): Null =>\n  pairs(k, k + 1)").replace("    step()\n", "    step(n - n)\n");
    same_both_ways(&src, &["2000.0 3000.0 4000.0"]);
    let (_, ll) = build_with(&src, &[], true);
    assert!(!always_inline(&ll, "pairs"));
    assert!(!ll.contains("llvm.loop.unroll.full"));
}

const NEST_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"

val twice = (n: Int32): Int32 => n + n

val inner = (i: Int32, acc: Int32): Int32 =>
  return if i >= 4 then acc else inner(i + 1, acc + twice(i))

val outer = (j: Int32, acc: Int32): Int32 =>
  return if j >= 4 then acc else outer(j + 1, acc + inner(0, 0))

print(toString(outer(0, 0)))
"#;

#[test]
fn test_hinted_loops_may_call_leaves_and_other_hinted_loops() {
    same_both_ways(NEST_SRC, &["48"]);
    let (_, ll) = build_with(NEST_SRC, &[], true);
    assert!(always_inline(&ll, "inner"));
    assert!(always_inline(&ll, "outer"));
}

#[test]
fn test_hinted_loop_calling_a_non_leaf_function_is_not_hinted() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"

val step = (i: Int32): Int32 => if i > 100 then i else step(i + 7)

val loop = (i: Int32, acc: Int32): Int32 =>
  return if i >= 4 then acc else loop(i + 1, acc + step(i))

print(toString(loop(0, 0)))
"#;
    same_both_ways(src, &["419"]);
    let (_, ll) = build_with(src, &[], true);
    assert!(!always_inline(&ll, "loop"), "a loop that calls a function with a loop of its own is not inlined");
}

#[test]
fn test_hinted_function_on_a_call_cycle_builds() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"

val ping = (i: Int32, acc: Int32): Int32 =>
  return if i >= 4 then acc else pong(i + 1, acc + 1)

val pong = (i: Int32, acc: Int32): Int32 =>
  return if i >= 4 then acc else ping(i + 1, acc + 2)

print(toString(ping(0, 0)))
"#;
    same_both_ways(src, &["6"]);
}

#[test]
fn test_counter_bound_far_from_the_start_does_not_overflow() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"

val f = (i: Int64, n: Int32): Int64 =>
  return if i >= 9223372036854775807 || n >= 3 then i else f(i + 1, n + 1)

print(toString(f(-5, 0)))
"#;
    same_both_ways(src, &["-2"]);
    let (_, ll) = build_with(src, &[], true);
    assert!(!always_inline(&ll, "f"), "a bound that far from the start is not a small trip count");
}

#[test]
fn test_unrolled_loop_started_at_runtime_builds_without_llvm_warnings() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src = ws.join(format!("target/lin_test_static_warn_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_static_warn_{id}"));
    fs::write(&src, LOOP_SRC).unwrap();
    let out = lin_cmd().args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()]).current_dir(&ws).output().unwrap();
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&bin);
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("loop not unrolled"), "{stderr}");
}

const ALIAS_HEAD: &str = r#"import { print } from "std/io"
import { push, length, set } from "std/array"
import { async, await } from "std/async"
"#;

/// An alias is another name for the same array: pushing through it must reach both names, and the
/// array must not have been made static.
fn assert_alias(tail: &str, want: &[&str]) {
    let src = format!("{ALIAS_HEAD}{tail}");
    let r = report(&src);
    assert!(!r.iter().any(|l| l.contains("static,")), "an aliased array must stay a heap array:\n{}", r.join("\n"));
    assert_eq!(run(&src), want, "as built");
    assert_eq!(run_env(&src, &[("LIN_NO_STATIC_ARRAY", "1")]), want, "with the pass off");
}

#[test]
fn test_aliased_array_pushed_through_the_alias() {
    for t in ["Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32", "UInt64"] {
        assert_alias(&format!("val xs: {t}[] = [1]\nval ys = xs\nys.push(7)\nprint(\"${{xs}} ${{ys}} ${{length(xs)}}\")\n"), &["[1, 7] [1, 7] 2"]);
    }
    assert_alias("val xs: Float32[] = [1.5]\nval ys = xs\nys.push(2.5)\nprint(\"${xs} ${ys}\")\n", &["[1.5, 2.5] [1.5, 2.5]"]);
    assert_alias("val xs: Float64[] = [1.5]\nval ys = xs\nys.push(2.5)\nprint(\"${xs} ${ys}\")\n", &["[1.5, 2.5] [1.5, 2.5]"]);
}

#[test]
fn test_aliased_array_alias_chain_function_closure_and_loop() {
    assert_alias("val xs: Int64[] = [1]\nval a = xs\nval b = a\nb.push(7)\na.push(8)\nprint(\"${xs} ${a} ${b}\")\n", &["[1, 7, 8] [1, 7, 8] [1, 7, 8]"]);
    assert_alias("val xs: Int64[] = [1]\nval ys = xs\nval f = (): Null =>\n  ys.push(7)\n  null\nf()\nprint(\"${xs} ${ys}\")\n", &["[1, 7] [1, 7]"]);
    assert_alias("val xs: Int64[] = [1]\nval ys = xs\nval f = (): Null =>\n  val g = (): Null =>\n    ys.push(7)\n    null\n  g()\n  null\nf()\nprint(\"${xs} ${ys}\")\n", &["[1, 7] [1, 7]"]);
    assert_alias("val xs: Int64[] = [1]\nval ys = xs\nval f = (k: Int32): Null =>\n  if k > 0 then\n    ys.push(k)\n    f(k - 1)\n  else\n    null\nf(3)\nprint(\"${xs} ${ys}\")\n", &["[1, 3, 2, 1] [1, 3, 2, 1]"]);
}

#[test]
fn test_aliased_array_element_writes_sizes_and_other_types() {
    assert_alias("val xs: Int64[] = [1, 2]\nval ys = xs\nys[0] = 9\nset(xs, 1, 8)\nprint(\"${xs} ${ys} ${length(xs)} ${length(ys)}\")\n", &["[9, 8] [9, 8] 2 2"]);
    assert_alias("type S = 1 | 2\nval xs: S[] = [1]\nval ys: Int32[] = xs\nys.push(7)\nprint(\"${xs} ${ys}\")\n", &["[1, 7] [1, 7]"]);
    assert_alias("val xs: Int32[] = [1]\nval ys: Int32[] = xs\nys.push(7)\nprint(\"${xs} ${ys}\")\n", &["[1, 7] [1, 7]"]);
    assert_alias("val xs: Int32[] = []\nval ys = xs\nys.push(7)\nprint(\"${xs} ${ys}\")\n", &["[7] [7]"]);
}

#[test]
fn test_aliased_array_through_async_and_a_record() {
    assert_alias("val xs: Int64[] = [1]\nval ys = xs\nval t = async(() => 1)\nprint(\"${await(t)}\")\nys.push(2)\nprint(\"${xs}\")\n", &["1", "[1, 2]"]);
    assert_alias("val xs: Int64[] = [1]\nval r = { \"a\": xs }\nr[\"a\"].push(7)\nprint(\"${xs} ${r[\"a\"]}\")\n", &["[1, 7] [1, 7]"]);
}
