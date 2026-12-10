//! Standard library module behaviour.

#[allow(unused_imports)]
use super::*;

#[test]
fn test_replace_of_an_overloaded_stdlib_function_is_rejected() {
    let (ok, out) = check_source(
        "import { sum } from \"std/array\"\nreplace sum = <T>(arr: T[]): T => arr[0]\nval xs: Int32[] = [1, 2]\nsum(xs)\n",
    );
    assert!(!ok, "replace of an overloaded function must not compile: {out}");
    assert!(out.contains("overloaded function"), "diagnostic should say why: {out}");
}
