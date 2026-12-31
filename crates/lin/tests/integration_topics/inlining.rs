use super::*;

/// The optimised IR of `source`.
fn optimised_ir(source: &str) -> String {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_inline_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_inline_{id}"));
    let ll = ws.join(format!("target/lin_test_inline_{id}.ll"));
    std::fs::write(&src, source).unwrap();
    let out = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_BUILD_CACHE", "0")
        .env_remove("LIN_SANITIZE")
        .env_remove("LIN_LAYOUT_FLAGS")
        .env_remove("LIN_NO_OPT")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ir = std::fs::read_to_string(&ll).unwrap();
    for file in [src, bin, ll] {
        let _ = std::fs::remove_file(file);
    }
    ir
}

/// `mix` costs more than the ordinary inline threshold and less than the hot call site one.
#[test]
fn test_call_in_nested_loops_is_inlined_and_the_same_call_outside_is_not() {
    let ir = optimised_ir(
        r#"
import { for, map, range } from "std/iter"
import { print } from "std/io"

val mix = (xs: Int32[], ys: Int32[], i: Int32): Int32 =>
  val a = xs[i] * 31 + ys[i]
  val b = xs[(a & 1023)] ^ ys[(a >> 3) & 1023]
  val c = xs[(b & 1023)] + ys[(b >> 5) & 1023]
  val d = xs[(c & 1023)] * ys[(c >> 7) & 1023]
  val e = xs[(d & 1023)] - ys[(d >> 2) & 1023]
  val f = xs[(e & 1023)] ^ ys[(e >> 4) & 1023]
  val g = xs[(f & 1023)] + ys[(f >> 6) & 1023]
  return a + b + c + d + e + f + g

val hotCaller = (xs: Int32[], ys: Int32[], rows: Int32): Int32 =>
  var total = 0
  range(0, rows).for(row => range(0, rows).for(column => total = total + mix(xs, ys, (row + column) & 1023)))
  return total

val coldCaller = (xs: Int32[], ys: Int32[], at: Int32): Int32 => mix(xs, ys, at) + mix(xs, ys, at + 1)

val xs = range(0, 1024).map(i => i * 7)
val ys = range(0, 1024).map(i => i * 13)
print(hotCaller(xs, ys, 200))
print(coldCaller(xs, ys, 5))
"#,
    );
    let calls: Vec<&str> = ir.lines().filter(|line| line.contains("call ") && line.contains(" @mix(")).collect();
    assert_eq!(calls.len(), 2, "{calls:#?}");
    assert!(calls[0].contains("i32 5)") && calls[1].contains("i32 6)"), "the calls left are the cold ones: {calls:#?}");
}
