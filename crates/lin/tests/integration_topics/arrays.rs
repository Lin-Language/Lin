//! Arrays, iteration, and combinators over arrays.

#[allow(unused_imports)]
use super::*;

const CONST_EMPTY_DEFAULT_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
import { push, length } from "std/array"

type Row = { "id": Int64, "tags": String[] | Null }

val rows: Row[] = [{ "id": 1, "tags": null }, { "id": 2, "tags": ["a", "b"] }, { "id": 3, "tags": null }]
var sum: Int64 = 0
range(0, 200).for(i =>
  val r = rows[i % 3]
  val t: String[] = r["tags"] ?? []
  sum = sum + t.length()
)
print(toString(sum))
"#;

#[test]
fn test_empty_array_default_read_only_is_a_shared_constant() {
    assert_eq!(run(CONST_EMPTY_DEFAULT_SRC), vec!["134"]);
    let ws = workspace_root();
    let src = ws.join("target/lin_const_empty_default.lin");
    let bin = ws.join("target/lin_const_empty_default");
    let ll_path = ws.join("target/lin_const_empty_default.ll");
    fs::write(&src, CONST_EMPTY_DEFAULT_SRC).unwrap();
    let out = lin_cmd()
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ll = fs::read_to_string(&ll_path).unwrap();
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&bin);
    let _ = fs::remove_file(&ll_path);
    assert!(ll.contains("__imm_empty_arr_255"), "the read-only `?? []` default must use the immortal constant");
}

#[test]
fn test_empty_array_default_read_only_allocates_nothing_per_iteration() {
    let few = CONST_EMPTY_DEFAULT_SRC.replace("range(0, 200)", "range(0, 30)");
    let many = CONST_EMPTY_DEFAULT_SRC.replace("range(0, 200)", "range(0, 3000)");
    let (Some((_, t_few)), Some((_, t_many))) = (
        leak_counts_with_leak_runtime_env(&few, "const_empty_few", &[]),
        leak_counts_with_leak_runtime_env(&many, "const_empty_many", &[]),
    ) else {
        return;
    };
    assert_eq!(t_few, t_many, "iterations must not allocate: {t_few} vs {t_many}");
}

#[test]
fn test_empty_array_default_that_is_pushed_to_stays_a_fresh_array() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"

val grow = (xs: String[] | Null): Int32 =>
  val t: String[] = xs ?? []
  push(t, "x")
  push(t, "y")
  t.length()

val a = grow(null)
val b = grow(null)
val c = grow(["q"])
print(toString(a))
print(toString(b))
print(toString(c))
"#;
    assert_eq!(run(src), vec!["2", "2", "3"]);
}

#[test]
fn test_empty_array_default_copy_mutation_does_not_touch_the_constant() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"

val dflt = (xs: Int32[] | Null): Int32[] => xs ?? []
val a = dflt(null)
push(a, 5)
val b = dflt(null)
print(toString(a.length()))
print(toString(b.length()))
"#;
    assert_eq!(run(src), vec!["1", "0"]);
}

#[test]
fn test_empty_array_default_escaping_to_a_worker_stays_a_heap_array() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { worker, request, close } from "std/async"
import { length } from "std/array"

val sizer = worker((xs: String[]): Int32 => xs.length(), () => null)
val pick = (tags: String[] | Null): Int32 | Error =>
  val t: String[] = tags ?? []
  request(sizer, t)
print(toString(pick(null)))
print(toString(pick(["a", "b"])))
print(toString(pick(null)))
close(sizer)
"#;
    assert_eq!(run(src), vec!["0", "2", "0"]);
}
