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

const DPS_PRELUDE: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { push } from "std/array"
import { async, await } from "std/async"
type Cur = { "node": String, "pos": Int32 }
val mk = (s: String, p: Int32): Cur =>
  if p > 100 then
    { "node": s, "pos": p }
  else
    { "node": s, "pos": p + 1 }
"#;

fn dps_program(body: &str) -> String {
    format!("{DPS_PRELUDE}{body}")
}

#[test]
fn test_fresh_record_return_read_by_caller_uses_the_destination_entry() {
    let src = dps_program(
        r#"
val sumIt = (n: Int32): Int32 =>
  var total = 0
  range(0, n).for(i =>
    val c = mk("ab", i)
    total = total + c["pos"] + (if c["node"] == "ab" then 1 else 0)
  )
  total
print(toString(sumIt(10)))
"#,
    );
    let ir = build_ir(&src);
    assert!(ir_function(&ir, "sumIt").contains("mk$dps"), "a record only read by its caller must be built into caller storage:\n{ir}");
    assert_eq!(run(&src), vec!["65"]);
}

#[test]
fn test_fresh_record_returned_by_the_caller_is_forwarded_the_destination() {
    let src = dps_program(
        r#"
val relay = (i: Int32): Cur => mk("r", i)
val c = relay(4)
val d = relay(7)
print(toString(c["pos"] + d["pos"]))
print(c["node"])
"#,
    );
    assert_eq!(run(&src), vec!["13", "r"]);
}

#[test]
fn test_fresh_record_stored_into_an_array_stays_on_the_heap() {
    let src = dps_program(
        r#"
val collect = (n: Int32): Cur[] =>
  var out: Cur[] = []
  range(0, n).for(i =>
    val c = mk("k", i)
    out.push(c)
  )
  out
val items = collect(5)
var total = 0
items.for(c => total = total + c["pos"])
print(toString(total))
"#,
    );
    let ir = build_ir(&src);
    assert!(!ir_function(&ir, "collect").contains("mk$dps"), "a record pushed into an array must be heap-allocated:\n{ir}");
    assert_eq!(run(&src), vec!["15"]);
}

#[test]
fn test_fresh_record_captured_by_a_closure_stays_on_the_heap() {
    let src = dps_program(
        r#"
val capture = (i: Int32): () => Int32 =>
  val c = mk("c", i)
  () => c["pos"]
val f = capture(8)
print(toString(f()))
"#,
    );
    let ir = build_ir(&src);
    assert!(!ir_function(&ir, "capture").contains("mk$dps"), "a captured record must be heap-allocated:\n{ir}");
    assert_eq!(run(&src), vec!["9"]);
}

#[test]
fn test_fresh_record_stored_into_a_global_stays_on_the_heap() {
    let src = dps_program(
        r#"
var saved: Cur = mk("g", 0)
val remember = (i: Int32): Int32 =>
  val c = mk("g", i)
  saved = c
  c["pos"]
print(toString(remember(20)))
print(toString(saved["pos"]))
"#,
    );
    let ir = build_ir(&src);
    assert!(!ir_function(&ir, "remember").contains("mk$dps"), "a record stored into a global must be heap-allocated:\n{ir}");
    assert_eq!(run(&src), vec!["21", "21"]);
}

#[test]
fn test_fresh_record_sent_to_a_worker_stays_on_the_heap() {
    let src = dps_program(
        r#"
val c = mk("w", 30)
print(toString(await(async(() => c["pos"] + 1))))
"#,
    );
    let ir = build_ir(&src);
    assert!(!ir_function(&ir, "main").contains("mk$dps"), "a record a worker thunk captures must be heap-allocated:\n{ir}");
    assert_eq!(run(&src), vec!["32"]);
}

#[test]
fn test_fresh_record_passed_to_a_call_stays_on_the_heap() {
    let src = dps_program(
        r#"
val keep = (c: Cur): Cur => c
val viaCall = (i: Int32): Int32 =>
  val c = mk("p", i)
  keep(c)["pos"]
print(toString(viaCall(40)))
"#,
    );
    let ir = build_ir(&src);
    assert!(!ir_function(&ir, "viaCall").contains("mk$dps"), "a record passed to a call must be heap-allocated:\n{ir}");
    assert_eq!(run(&src), vec!["41"]);
}

#[test]
fn test_fresh_record_aliased_and_mutated_keeps_reference_semantics() {
    let src = dps_program(
        r#"
val aliased = (i: Int32): Int32 =>
  val c = mk("a", i)
  val d = c
  c["pos"] = 500
  d["pos"]
print(toString(aliased(3)))
"#,
    );
    assert_eq!(run(&src), vec!["500"]);
}

#[test]
fn test_fresh_record_destination_entry_does_not_leak() {
    let src = dps_program(
        r#"
val sumIt = (n: Int32): Int32 =>
  var total = 0
  range(0, n).for(i =>
    val c = mk("a longer string than the inline buffer holds", i)
    total = total + c["pos"]
  )
  total
print(toString(sumIt(50)))
"#,
    );
    let small = leak_counts_with_leak_runtime_env(&src, "dps_leak_small", &[]);
    let big = leak_counts_with_leak_runtime_env(&src.replace("sumIt(50)", "sumIt(5000)"), "dps_leak_big", &[]);
    let (Some((live_small, _)), Some((live_big, _))) = (small, big) else {
        eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)");
        return;
    };
    assert_eq!(live_small, live_big, "records built into caller storage leaked: {live_small} -> {live_big}");
}
