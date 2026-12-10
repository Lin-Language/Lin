//! Closures, captured vars, and function values.

#[allow(unused_imports)]
use super::*;

// A capturing closure held in a `frozen` record and called from an async thunk was left mortal: the
// worker's release freed it and the main thread's later call read freed memory.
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
