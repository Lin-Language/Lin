//! Closures, captured vars, and function values.

#[allow(unused_imports)]
use super::*;

// A capturing closure held in a `frozen` record is sealed, so a worker calling it never frees it
// under the main thread (checked under ASan).
#[test]
fn test_frozen_capturing_closure_called_from_async_thunk() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await, frozen } from "std/async"

type R = { "name": String, "run": (Int32) => Int32 }
val mk = (name: String, k: Int32): R => { "name": name, "run": (x: Int32): Int32 => x + k }
val fz = frozen([mk("a", 1)])
val p = async(() => fz[0]["run"](10))
print(toString(await(p)))
print(toString(fz[0]["run"](30)))
print(toString(fz[0]["run"](40)))
"#);
    assert_eq!(output, vec!["11", "31", "41"]);
}

// Freezing a closure gives it a private copy of its captures: the owner's array stays mutable and
// the frozen closure keeps reading the snapshot.
#[test]
fn test_frozen_closure_captures_are_a_private_copy() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { frozen } from "std/async"

val run = (): Null =>
  val data = [1, 2, 3]
  val g = (): Int32 => data[0]
  val fg = frozen(g)
  data[0] = 99
  print(toString(data[0]))
  print(toString(fg()))
run()
"#;
    for asan in [false, true] {
        if let Some(out) = run_asan_case(src, asan, asan) {
            assert_eq!(out, vec!["99", "1"], "asan={asan}");
        }
    }
}

#[test]
fn test_frozen_closure_capturing_a_var_is_rejected() {
    let err = run_expect_err(
        r#"import { frozen } from "std/async"
var n = 0
val g = () => n
val bump = () => frozen(() => n)
bump()
"#,
    );
    assert!(err.contains("captures mutable variable 'n'"), "{err}");
}
