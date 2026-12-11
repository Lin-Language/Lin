//! Records, objects, and sealed or intersection types.

#[allow(unused_imports)]
use super::*;

const DEAD_RECORD_LOOP: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
type P = { "x": Int64, "y": Int64 }
val mk = (i: Int64): P | Null =>
  if i % 3 == 0 then
    null
  else
    { "x": i, "y": i * 2 }
val score = (p: P | Null): Int64 =>
  match p
    is P => p["x"] + p["y"]
    else => 1
var total: Int64 = 0
range(0, 3000).for(i =>
  total = total + score(mk(i))
)
print(toString(total))
"#;

#[test]
fn test_record_allocation_dead_after_inlining_is_deleted() {
    // Sanitizer instrumentation keeps every allocation call alive, so this optimisation check is meaningless there.
    if std::env::var_os("LIN_SANITIZE").is_some() {
        return;
    }
    let Some((live, total)) = leak_counts_with_leak_runtime_env(DEAD_RECORD_LOOP, "dead_rec_alloc", &[]) else {
        eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)");
        return;
    };
    let (live_big, _) = leak_counts_with_leak_runtime_env(&DEAD_RECORD_LOOP.replace("3000", "30000"), "dead_rec_alloc_big", &[]).unwrap();
    assert_eq!(live, live_big, "records leaked");
    // 2000 of the 3000 iterations build a record; with the allocator visible to LLVM none of them is
    // heap-allocated once `mk` and `score` are inlined.
    assert!(total < 500, "dead record allocations were not removed: total_allocs={total}");
    assert_eq!(run(DEAD_RECORD_LOOP), vec!["9001000"]);
}

#[test]
fn test_escaping_records_are_still_allocated_and_freed() {
    let src = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { push } from "std/array"
type P = { "x": Int64, "y": Int64 }
var keep: P[] = []
range(0, 1000).for(i =>
  keep.push({ "x": i, "y": i + 1 })
)
var sum: Int64 = 0
keep.for(p =>
  sum = sum + p["x"] + p["y"]
)
print(toString(sum))
keep = []
"#;
    let Some((live, total)) = leak_counts_with_leak_runtime_env(src, "escaping_rec_alloc", &[]) else {
        eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)");
        return;
    };
    assert!(live < 100, "escaping records were not freed: live_allocs={live}");
    assert!(total >= 1000, "an escaping record must stay heap-allocated: total_allocs={total}");
    assert_eq!(run(src), vec!["1000000"]);
}

#[test]
fn test_aliased_record_keeps_reference_semantics_with_visible_allocation() {
    let out = run(r#"
import { print } from "std/io"
val main = () =>
  val a = { "x": 1, "y": 2 }
  val b = a
  a["x"] = 10
  print(b["x"])
  print(a["y"])
main()
"#);
    assert_eq!(out, vec!["10", "2"]);
}
