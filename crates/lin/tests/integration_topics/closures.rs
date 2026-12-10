//! Closures, captured vars, and function values.

#[allow(unused_imports)]
use super::*;

const STATIC_CLOSURE_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map } from "std/iter"
import { length } from "std/array"
import { async, await, frozen } from "std/async"
val inc = (x: Int64): Int64 => x + 1
val dbl = (x: Int64): Int64 => x * 2
type Op = { "name": String, "run": (Int64) => Int64 }
val ops: Op[] = [{ "name": "inc", "run": inc }, { "name": "dbl", "run": dbl }]
var total: Int64 = 0
range(0, 1000).for(i =>
  val f: (Int64) => Int64 = if i % 2 == 0 then inc else dbl
  total = total + f(i)
)
print(toString(total))
print(toString(inc == inc))
print(toString(inc == dbl))
print(toString(ops[0]["run"](5)))
val p = async(() => ops[1]["run"](21))
print(toString(await(p)))
val fz = frozen(ops)
print(toString(fz[0]["run"](1) + fz[1]["run"](1)))
print(toString([1, 2, 3].map(inc)))
print(toString(toString(inc).length() > 0))
"#;

#[test]
fn test_static_closure_survives_release_transfer_freeze_equality_and_to_string() {
    let out = run(STATIC_CLOSURE_SRC);
    assert_eq!(out, vec!["750000", "true", "false", "6", "42", "4", "[2, 3, 4]", "true"]);
}

#[test]
fn test_static_closure_is_a_constant_not_an_allocation() {
    let ir = build_ir(STATIC_CLOSURE_SRC);
    assert!(ir.contains("@__scls_"), "capture-less function values should be static closure constants");
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
val inc = (x: Int64): Int64 => x + 1
val dbl = (x: Int64): Int64 => x * 2
var total: Int64 = 0
range(0, 600).for(i =>
  val f: (Int64) => Int64 = if i % 2 == 0 then inc else dbl
  val g: (Int64) => Int64 = inc
  total = total + f(i) + g(i)
)
print(toString(total))
"#;
    let few = leak_counts_with_leak_runtime_env(src, "static_closure_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&src.replace("range(0, 600)", "range(0, 1200)"), "static_closure_b", &[]);
    {
        let ((live_a, total_a), (live_b, total_b)) = (few.expect("leak-count runtime missing"), many.expect("leak-count runtime missing"));
        assert_eq!(live_a, live_b, "function values leaked per use");
        assert!(total_b <= total_a + 100, "function values allocated per use: {total_a} vs {total_b}");
    }
}

#[test]
fn test_anonymous_closure_scalar_return_is_unboxed() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"
import { for, range } from "std/iter"
val mk = (k: Int64): (Int64) => Int64 => (x: Int64): Int64 =>
  if x > 100 then x - k else x + k
val mkf = (k: Float64): (Float64) => Float64 => (x: Float64): Float64 => x * k
val mkb = (k: Int32): (Int32) => Boolean => (x: Int32): Boolean => x > k
val mku = (k: UInt8): (UInt8) => UInt8 => (x: UInt8): UInt8 => x + k
val widen = (k: Int32): (Int32) => Int64 => (x: Int32): Int32 => x + k
val opaque = (g: Function, v: Int64): Int64 => g(v)
val a = mk(5)
print(toString(a(1)))
print(toString(a(200)))
print(toString(mkf(1.5)(4.0)))
print(toString(mkb(3)(4)))
print(toString(mkb(3)(2)))
print(toString(mku(250u8)(3u8)))
print(toString(widen(1)(41)))
print(toString(opaque(a, 7)))
print(toString(await(async(() => a(10)))))
var acc: Int64 = 0
range(0, 600).for(i => acc = acc + a(i))
print(toString(acc))
"#;
    assert_eq!(run(src), vec!["6", "195", "6.0", "true", "false", "253", "42", "12", "15", "177710"]);
    let few = leak_counts_with_leak_runtime_env(src, "unboxed_ret_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&src.replace("range(0, 600)", "range(0, 1200)"), "unboxed_ret_b", &[]);
    {
        let ((live_a, total_a), (live_b, total_b)) = (few.expect("leak-count runtime missing"), many.expect("leak-count runtime missing"));
        assert_eq!(live_a, live_b, "closure calls leaked per call");
        assert!(total_b <= total_a + 100, "closure calls allocated per call: {total_a} vs {total_b}");
    }
}

#[test]
fn test_anonymous_closure_scalar_return_has_no_result_box_in_ir() {
    let ir = build_ir(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
val mk = (k: Int64): (Int64) => Int64 => (x: Int64): Int64 => (x + k) % 1000003i64
val fs: ((Int64) => Int64)[] = [mk(1), mk(2)]
var total: Int64 = 0
range(0, 10).for(i => total = total + fs[i % 2](i))
print(toString(total))
"#);
    assert!(!ir.contains("__cls_typedu_"), "typed entry should be the body itself");
}
