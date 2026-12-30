//! Records, objects, and sealed or intersection types.

#[allow(unused_imports)]
use super::*;

/// A loopback port nothing is bound to right now, so concurrent test processes never share a fixed one.
fn free_tcp_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

const DEAD_RECORD_LOOP: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
type P = { "x": Int64, "y": Int64 }
val mk = (i: Int64): P | Null =>
  return if i % 3 == 0 then
    null
  else
    { "x": i, "y": i * 2 }
val score = (p: P | Null): Int64 =>
  return match p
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

const DPS_PRELUDE: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { push } from "std/array"
import { async, await } from "std/async"
type Cur = { "node": String, "pos": Int32 }
val mk = (s: String, p: Int32): Cur =>
  return if p > 100 then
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
  return total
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
    return out.push(c)
  )
  return out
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
  return () => c["pos"]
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
  return c["pos"]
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
val viaWorker = (i: Int32) =>
  val c = mk("w", i)
  return await(async(() => c["pos"] + 1))
print(toString(viaWorker(30)))
"#,
    );
    let ir = build_ir(&src);
    assert!(!ir_function(&ir, "viaWorker").contains("mk$dps"), "a record a worker thunk captures must be heap-allocated:\n{ir}");
    assert_eq!(run(&src), vec!["32"]);
}

#[test]
fn test_fresh_record_passed_to_a_call_stays_on_the_heap() {
    let src = dps_program(
        r#"
val keep = (c: Cur): Cur => c
val viaCall = (i: Int32): Int32 =>
  val c = mk("p", i)
  return keep(c)["pos"]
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
  return d["pos"]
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
  return total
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

const MOVE_INTO_LITERAL_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { length } from "std/array"
type Leaf = { "n": Int64, "label": String }
type Rec = { "name": String, "tags": String[], "leaf": Leaf, "next": Rec | Null }
val mkLeaf = (i: Int64): Leaf => { "n": i, "label": "L${toString(i)}" }
val mkTags = (i: Int64): String[] => ["t${toString(i)}", "u"]
val lastUse = (i: Int64): Rec => { "name": "n${toString(i)}", "tags": mkTags(i), "leaf": mkLeaf(i), "next": null }
val usedAgain = (i: Int64): Int64 =>
  val leaf = mkLeaf(i)
  val tags = mkTags(i)
  val r: Rec = { "name": leaf["label"], "tags": tags, "leaf": leaf, "next": null }
  return r["leaf"]["n"] + tags.length() + leaf["label"].length() + r["name"].length()
val twoFields = (i: Int64): Int64 =>
  val leaf = mkLeaf(i)
  val a: Rec = { "name": leaf["label"], "tags": [], "leaf": leaf, "next": null }
  val b: Rec = { "name": a["name"], "tags": a["tags"], "leaf": leaf, "next": a }
  return b["leaf"]["n"] + a["leaf"]["n"] + b["name"].length()
val branchOnly = (i: Int64, c: Boolean): Int64 =>
  val leaf = mkLeaf(i)
  return if c then
    val r: Rec = { "name": "x", "tags": [], "leaf": leaf, "next": null }
    r["leaf"]["n"]
  else
    leaf["n"] + 1
val dupKey = (i: Int64): Int64 =>
  val first = "a${toString(i)}"
  val second = "b${toString(i)}"
  val r: Rec = { "name": first, "tags": [], "leaf": mkLeaf(i), "name": second, "next": null }
  return r["name"].length() + r["leaf"]["n"]
val chain = (i: Int64): Int64 =>
  val inner = lastUse(i)
  val outer: Rec = { "name": "outer", "tags": [], "leaf": inner["leaf"], "next": inner }
  return outer["leaf"]["n"] + inner["leaf"]["n"] + outer["name"].length()
var total: Int64 = 0
range(0, 600).for(i =>
  val a = lastUse(i)
  total = total + a["leaf"]["n"] + a["tags"].length() + usedAgain(i) + twoFields(i) + branchOnly(i, i % 2 == 0) + chain(i) + dupKey(i)
)
print(toString(total))
print(lastUse(7)["name"])
print(lastUse(3)["leaf"]["label"])
"#;

#[test]
fn test_record_literal_takes_over_last_use_field_values() {
    let out = run(MOVE_INTO_LITERAL_SRC);
    assert_eq!(out.len(), 3);
    assert_eq!(out[0], "1452460");
    assert_eq!(out[1], "n7");
    assert_eq!(out[2], "L3");
    let few = leak_counts_with_leak_runtime_env(MOVE_INTO_LITERAL_SRC, "move_lit_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&MOVE_INTO_LITERAL_SRC.replace("range(0, 600)", "range(0, 1200)"), "move_lit_b", &[]);
    if let (Some((live_a, _)), Some((live_b, _))) = (few, many) {
        assert_eq!(live_a, live_b, "record literals leaked per iteration");
    }
}

#[test]
fn test_fresh_record_with_two_simultaneously_live_literals_is_not_destination_passed() {
    let src = dps_program(
        r#"
val pick = (i: Int32, s: String): Cur =>
  val a = { "node": "${s}-A", "pos": 1 }
  val b = { "node": "${s}-B", "pos": 2 }
  print("a=${a["node"]}/${a["pos"]} b=${b["node"]}/${b["pos"]}")
  return if i > 0 then a else b
val use = (i: Int32): Int32 =>
  val c = pick(i, "a long string to avoid small-string opts")
  return c["pos"]
print(toString(use(1)))
print(toString(use(0)))
"#,
    );
    let ir = build_ir(&src);
    assert!(!ir.contains("pick$dps"), "two literals live at once cannot share one destination:\n{ir}");
    let a = "a=a long string to avoid small-string opts-A/1 b=a long string to avoid small-string opts-B/2";
    assert_eq!(run(&src), vec![a, "1", a, "2"]);
}

#[test]
fn test_fresh_record_literals_on_disjoint_branches_share_the_destination() {
    let src = dps_program(
        r#"
val pick = (i: Int32, s: String): Cur =>
  return if i > 0 then
    { "node": "${s}-A", "pos": 1 }
  else
    { "node": "${s}-B", "pos": 2 }
val use = (i: Int32): String =>
  val c = pick(i, "a long string to avoid small-string opts")
  return "${c["node"]}/${c["pos"]}"
print(use(1))
print(use(0))
"#,
    );
    let ir = build_ir(&src);
    assert!(ir.contains("pick$dps"), "literals on disjoint branches are destination passed:\n{ir}");
    assert_eq!(
        run(&src),
        vec!["a long string to avoid small-string opts-A/1", "a long string to avoid small-string opts-B/2"]
    );
}

#[test]
fn test_fault_after_a_destination_passed_record_is_built_does_not_leak() {
    let src = dps_program(
        r#"
val mk3 = (s: String, i: Int32): Cur =>
  val r = mk(s, i)
  val a = [1, 2]
  val x = a[i + 10]
  return if x > 5 then r else mk("other", 1)
val use = (i: Int32): Int32 =>
  val c = mk3("a long string to avoid small-string opts", i)
  return c["pos"]
print(toString(await(async(() => use(3)))))
"#,
    );
    let on = leak_counts_with_leak_runtime_env(&src, "dps_fault_on", &[]);
    let off = leak_counts_with_leak_runtime_env(&src, "dps_fault_off", &[("LIN_NO_DPS", "1")]);
    let (Some((live_on, _)), Some((live_off, _))) = (on, off) else {
        eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)");
        return;
    };
    assert_eq!(live_on, live_off, "a fault after the destination record was built leaked its fields");
}

#[test]
fn test_anyval_record_equality_compares_packed_slots_in_place() {
    // Two `AnyVal` values holding packed records of one layout are compared slot by slot (no map or box per
    // field); equal, one-field-different, nested, NaN, nullable (tagged slot) and array (dynamic fallback)
    // cases all agree with the structural result.
    let src = r#"import { print } from "std/io"
type In = { "k": String, "n": Int32 }
type R = { "a": Int32, "b": Int64, "c": UInt8, "d": Boolean, "e": Float64, "f": Float32, "s": String, "in": In }
type Q = { "id": Int32, "nick": String | Null }
type W = { "id": Int32, "xs": Int32[] }
val r = (a: Int32, b: Int64, c: UInt8, d: Boolean, e: Float64, f: Float32, s: String, k: String, n: Int32): AnyVal =>
  val v: R = { "a": a, "b": b, "c": c, "d": d, "e": e, "f": f, "s": s, "in": { "k": k, "n": n } }
  return v
val q = (id: Int32, nick: String | Null): AnyVal =>
  val v: Q = { "id": id, "nick": nick }
  return v
val w = (id: Int32, xs: Int32[]): AnyVal =>
  val v: W = { "id": id, "xs": xs }
  return v
val show = (x: AnyVal, y: AnyVal): String => if x == y then "eq" else "ne"
val nan: Float64 = 0.0 / 0.0
val base = r(1, 2, 3, true, 1.5, 2.5, "s", "k", 4)
print(show(base, r(1, 2, 3, true, 1.5, 2.5, "s", "k", 4)))
print(show(base, r(9, 2, 3, true, 1.5, 2.5, "s", "k", 4)))
print(show(base, r(1, 9, 3, true, 1.5, 2.5, "s", "k", 4)))
print(show(base, r(1, 2, 9, true, 1.5, 2.5, "s", "k", 4)))
print(show(base, r(1, 2, 3, false, 1.5, 2.5, "s", "k", 4)))
print(show(base, r(1, 2, 3, true, 9.5, 2.5, "s", "k", 4)))
print(show(base, r(1, 2, 3, true, 1.5, 9.5, "s", "k", 4)))
print(show(base, r(1, 2, 3, true, 1.5, 2.5, "t", "k", 4)))
print(show(base, r(1, 2, 3, true, 1.5, 2.5, "s", "z", 4)))
print(show(base, r(1, 2, 3, true, 1.5, 2.5, "s", "k", 9)))
val withNan = r(1, 2, 3, true, nan, 2.5, "s", "k", 4)
print(show(withNan, withNan))
print(show(r(1, 2, 3, true, 1.5, 2.5, "s", "k", 4), r(1, 2, 3, true, 1.5, 2.5, "s", "k", 4)))
print(show(q(1, null), q(1, null)))
print(show(q(1, "a"), q(1, "a")))
print(show(q(1, "a"), q(1, null)))
print(show(q(1, null), q(1, "a")))
print(show(w(1, [1, 2]), w(1, [1, 2])))
print(show(w(1, [1, 2]), w(1, [1, 3])))
"#;
    let expected = vec![
        "eq", "ne", "ne", "ne", "ne", "ne", "ne", "ne", "ne", "ne", "ne", "eq", "eq", "eq", "ne", "ne", "eq", "ne",
    ];
    assert_eq!(run(src), expected);
}

#[test]
fn test_anyval_record_equality_allocates_nothing_per_comparison() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ for, range }} from "std/iter"
type In = {{ "k": String, "n": Int32 }}
type R = {{ "a": Int32, "e": Float64, "s": String, "in": In }}
val mk = (i: Int32): AnyVal =>
  val v: R = {{ "a": i, "e": 1.5, "s": "str${{i}}", "in": {{ "k": "k", "n": i }} }}
  return v
val a = mk(5)
val b = mk(5)
var hits = 0
range(0, {n}).for(r =>
  hits = hits + (if a == b then 1 else 0)
)
print(hits)
"#);
    let (Some((_, t30)), Some((_, t240))) = (
        leak_counts_with_leak_runtime_env(&prog(30), "anyval_rec_eq_a", &[]),
        leak_counts_with_leak_runtime_env(&prog(240), "anyval_rec_eq_b", &[]),
    ) else { return };
    assert!(t240 <= t30 + 8, "dynamic record equality allocates per comparison: total_allocs {t30} -> {t240}");
}

#[test]
fn test_object_pattern_string_discriminant_over_every_object_repr() {
    let src = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { error } from "std/object"
type Ok = { "kind": "ok", "n": Int64 }
type Bad = { "kind": "bad", "why": String }
type Res = Ok | Bad
val pick = (i: Int64): Int64 | Error =>
  return if i % 3 == 0 then error("zero") else i
val classify = (r: Int64 | Error): String =>
  return match r
    is Error => "err"
    else => "int"
val sealed = (r: Res): String =>
  return match r
    is { "kind": "ok", "n": n } => "ok${toString(n)}"
    is { "kind": "bad", "why": w } => "bad ${w}"
val loose = (m: { String: String } | Null): String =>
  return match m
    is { "type": "error" } => "e"
    else => "other"
val named = (v: AnyVal): String =>
  return match v
    is { "type": "error", "message": String } => "e"
    else => "other"
print(classify(pick(3)))
print(classify(pick(4)))
print(sealed({ "kind": "ok", "n": 7 }))
print(sealed({ "kind": "bad", "why": "x" }))
print(loose({ "type": "error" }))
print(loose({ "type": "warn" }))
print(loose(null))
print(named({ "type": "error", "message": "m" }))
print(named({ "type": "error", "message": 1 }))
print(named({ "type": 1, "message": "m" }))
print(named({ "message": "m" }))
print(named("error"))
print(named(null))
print(named(5))
print(named([1, 2]))
"#;
    assert_eq!(
        run(src),
        vec!["err", "int", "ok7", "bad x", "e", "other", "other", "e", "other", "other", "other", "other", "other", "other", "other"]
    );
}

const NARROW_REBOX: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { error } from "std/object"
import { for, range } from "std/iter"
val divide = (a: Int64, b: Int64): Int64 | Error =>
  return if b == 0 then error("division by zero") else a / b
val forward = (v: Int64 | Error): Int64 | Error =>
  return match v
    is Error => v
    else => v + 1
val widen = (r: Int64 | Error): AnyVal | Error =>
  return match r
    is Error => r
    else => r + 1
var errs: Int64 = 0
var sum: Int64 = 0
match widen(divide(1, 0))
  is Error => errs = errs + 100
  else => sum = sum + 100
match widen(divide(8, 2))
  is Error => errs = errs + 100
  else => sum = sum + 100
range(0, 3000).for(i =>
  match forward(divide(i, i % 7))
    is Error => errs = errs + 1
    else => sum = sum + 1
)
print("${toString(errs)} ${toString(sum)}")
"#;

#[test]
fn test_narrowed_union_member_reboxed_into_union_keeps_one_box() {
    let Some((live, total)) = leak_counts_with_leak_runtime_env(NARROW_REBOX, "narrow_rebox", &[]) else {
        eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)");
        return;
    };
    let (live_big, total_big) = leak_counts_with_leak_runtime_env(&NARROW_REBOX.replace("3000", "30000"), "narrow_rebox_big", &[]).unwrap();
    assert_eq!(live, live_big, "narrowing a union and re-boxing it leaked");
    assert!(total_big - total < 20000, "per-iteration allocations: {total} -> {total_big}");
    assert_eq!(run(NARROW_REBOX), vec!["529 2671"]);
}

#[test]
fn test_fresh_record_whose_borrowed_read_outlives_a_second_call_compiles_and_runs() {
    let src = dps_program(
        r#"
val nest = (i: Int32, s: String): Cur =>
  val x = mk(s, i)
  val y = mk(x["node"], i + 1)
  return if i > 0 then y else x
val u = (i: Int32): Int32 => nest(i, "a long string to avoid small-string opts")["pos"]
print(toString(u(0)))
print(toString(u(5)))
"#,
    );
    let ir = build_ir(&src);
    assert!(!ir.contains("nest$dps"), "two records alive across the second call cannot share one destination:\n{ir}");
    assert_eq!(run(&src), vec!["1", "7"]);
}

#[test]
fn test_a_destination_passing_mismatch_falls_back_to_the_heap_path() {
    let src = dps_program(
        r#"
val sumIt = (n: Int32): Int32 =>
  var total = 0
  range(0, n).for(i =>
    val c = mk("ab", i)
    total = total + c["pos"]
  )
  return total
print(toString(sumIt(10)))
"#,
    );
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_dps_fb_{id}.lin"));
    let bin_path = ws.join(format!("target/lin_test_dps_fb_{id}"));
    fs::write(&src_path, &src).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_DPS_FORCE_MISMATCH", "1")
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "a mismatch must not fail the build: {}", String::from_utf8_lossy(&compile.stderr));
    let ll = fs::read_to_string(ws.join(format!("target/lin_test_dps_fb_{id}.ll"))).unwrap_or_default();
    let out = Command::new(&bin_path).output().expect("run");
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(ws.join(format!("target/lin_test_dps_fb_{id}.ll")));
    assert!(!ll.contains("mk$dps"), "the fallback build must not use destination passing");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "55");
}

const PAIR_ABI_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { error } from "std/object"
import { for, range } from "std/iter"
val half = (x: Int64): Int64 | Error =>
  return if x % 4 == 0 then error("bad") else x / 2
val bump = (v: Int64 | Error): Int64 | Error =>
  return match v
    is Error => v
    else => v + 1
val walk = (v: Int64 | Error, n: Int64): Int64 | Error =>
  return if n == 0 then v else walk(bump(v), n - 1)
val viaClosure = (f: (Int64 | Error) => Int64 | Error, v: Int64 | Error): Int64 | Error => f(v)
var errs: Int64 = 0
var sum: Int64 = 0
range(0, 2000).for(i =>
  val a = walk(half(i), 3)
  val b = viaClosure(bump, half(i))
  val c = [a, b]
  match c[0]
    is Error => errs = errs + 1
    else => sum = sum + 1
  match b
    is Error => errs = errs + 1
    else => sum = sum + 1
)
print("${toString(errs)} ${toString(sum)}")
"#;

#[test]
fn test_scalar_or_error_pair_crosses_calls_tail_loops_closures_and_arrays() {
    assert_eq!(run(PAIR_ABI_SRC), vec!["1000 3000"]);
    let few = leak_counts_with_leak_runtime_env(PAIR_ABI_SRC, "pair_abi_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&PAIR_ABI_SRC.replace("range(0, 2000)", "range(0, 8000)"), "pair_abi_b", &[]);
    if let (Some((live_a, _)), Some((live_b, _))) = (few, many) {
        assert_eq!(live_a, live_b, "the Int64 | Error pair leaked per iteration");
    }
}

#[test]
fn test_integer_widened_into_a_float_or_error_pair_keeps_its_value() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { error } from "std/object"
val showf = (v: Float64 | Error): String =>
  return match v
    is Error => "E:${v["message"]}"
    else => "F:${toString(v)}"
val showi = (v: Int64 | Error): String =>
  return match v
    is Error => "E:${v["message"]}"
    else => "I:${toString(v)}"
val i64v: Int64 = 9
print(showf(i64v))
val i32v: Int32 = 7
print(showf(i32v))
val h = (x: Int64): Float64 | Error => x
print(showf(h(i64v)))
val h32 = (x: Int32): Float64 | Error => x
print(showf(h32(3)))
val hi = (x: Int32): Int64 | Error => x
print(showi(hi(5)))
print(showf(error("boom")))
val xs: Int64[] = [4, 5, 6]
print(showf(xs[1]))
val f: (Float64 | Error) => String = showf
print(f(i64v))
val g = (x: Int64): (Float64 | Error) => Float64 | Error => (y: Float64 | Error): Float64 | Error => y
print(showf(g(1)(i32v)))
val tl = (v: Float64 | Error, n: Int64): Float64 | Error =>
  return if n == 0 then v else tl(i64v, n - 1)
print(showf(tl(error("start"), 3)))
print(showf(tl(error("start"), 0)))
"#;
    assert_eq!(
        run(src),
        vec!["F:9.0", "F:7.0", "F:9.0", "F:3.0", "I:5", "E:boom", "F:5.0", "F:9.0", "F:7.0", "F:9.0", "E:start"]
    );
}

// #568: a runtime string key on a nullable sealed record reads the field (it read `null`), and `null` on a null receiver.
#[test]
fn test_runtime_key_read_on_a_nullable_sealed_record() {
    let src = r##"import { print } from "std/io"
type R = { "a": Int32, "b": String }
val rn = (i: Int32): R | Null => if i > 0 then { "a": i, "b": "x${i}" } else null
val r = rn(1)
val none = rn(0)
val kb = "b"
val ka = "a"
val kz = "zz"
print(r["b"])
print(r[kb])
print(r[ka])
print(r[kz])
print(none[kb])
type S = { "a": Int32, "b": Int32 }
val sn = (i: Int32): S | Null => if i > 0 then { "a": i, "b": 2 } else null
val s1 = sn(1)
val s0 = sn(0)
val kk = "b"
val d1: Int32 = s1[kk] ?? 9
val d0: Int32 = s0[kk] ?? 9
print(d1)
print(d0)
val again = s1[kk]
val again2: Int32 = s1[kk] ?? 0
print(again)
print(again2)
"##;
    let expected = vec!["x1", "x1", "1", "null", "null", "2", "9", "2", "2"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// #701: a recursive record array assigned to a structurally identical non-recursive alias is a conversion between a
// packed array and a boxed one, not a pointer copy.
#[test]
fn test_recursive_record_array_assigned_to_a_same_shape_alias() {
    let src = r##"import { print } from "std/io"
type Tree = { "v": Int32, "tag": String, "l": Tree | Null }
type Anon = { "v": Int32, "tag": String, "l": Tree | Null }
val ts: Tree[] = [{ "v": 0, "tag": "leaf", "l": null }, { "v": 1, "tag": "next", "l": { "v": 2, "tag": "child", "l": null } }]
val an: Anon[] = ts
print(an[0]["tag"])
print(an[1]["tag"])
print(an[1]["v"])
"##;
    let expected = vec!["leaf", "next", "1"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// #702: arrayAllocateFilled over a nullable sealed record fills every slot with the record (the raw record pointer
// was stored as if it were a box, printing [0, 0, 0]).
#[test]
fn test_array_allocate_filled_over_a_nullable_sealed_record() {
    let src = r##"import { print } from "std/io"
import { arrayAllocateFilled } from "std/array"
type R = { "v": Int32, "w": Float64, "s": String }
val mk = (b: Boolean): R | Null => if b then { "v": 1, "w": 2.5, "s": "a long enough string payload" } else null
val xs = arrayAllocateFilled(3, mk(true))
print(xs)
val ys = arrayAllocateFilled(2, mk(false))
print(ys)
"##;
    let expected = vec![
        r#"[{"v": 1, "w": 2.5, "s": "a long enough string payload"}, {"v": 1, "w": 2.5, "s": "a long enough string payload"}, {"v": 1, "w": 2.5, "s": "a long enough string payload"}]"#,
        "[null, null]",
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// #577 item 3: reading a `String | Null` field through an anonymous-record parameter, specialised to a caller whose field is
// narrower (`String`), leaked the box built for the union result.
#[test]
fn test_union_field_read_through_an_anon_param_specialisation_does_not_leak() {
    let src = r##"import { print } from "std/io"
val f = (o: { "s": String | Null }) => o["s"]
print(f({ "s": "hi", "a": 1 }))
print(f({ "s": null, "a": 1 }))
print(f({ "s": "yo" }))
"##;
    let expected = vec!["hi", "null", "yo"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// #917: a `var` captured by a closure, declared in a function that tail-calls itself, left the creator's reference to its cell
// behind on every iteration (the function-exit free is reached only by a `return`).
#[test]
fn test_captured_var_cell_in_a_self_tail_calling_function_does_not_leak_per_iteration() {
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"import {{ print }} from "std/io"
val inArm = (i: Int32, acc: Int32): Int32 =>
  return if i == 0 then
    acc
  else
    var n = i
    val g = () => n
    inArm(i - 1, acc + g())
val atTop = (i: Int32, acc: Int32): Int32 =>
  var n = i
  val g = () => n
  return if i == 0 then
    acc
  else
    atTop(i - 1, acc + g())
print("${{inArm({n}, 0)}} ${{atTop({n}, 0)}}")
"#
            )
        },
        "tail_call_captured_var_cell",
    );
}

// #917: a read of a field holding an anonymous record, out of a record that nests one, is unboxed into a fresh map the
// reader owns; the exact model took it for a borrow of the field and never released it.
#[test]
fn test_reading_a_nested_anonymous_record_field_does_not_leak_per_call() {
    assert_no_per_call_leak(
        |n| {
            format!(
                r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
type Box<T> = {{ "v": T, "tag": String }}
val mk = <T>(v: T, tag: String): Box<T> => {{ "v": v, "tag": tag }}
val body = (i: Int32): Null =>
  val bb = mk(mk("deep", "inner"), "outer")
  val inner = bb["v"]
  print(inner["tag"])
  null
range(0, {n}).for(i => body(i))
"#
            )
        },
        "nested_anon_record_field_read",
    );
}

#[test]
fn test_nullable_record_is_check_if() {
    let output = run(r#"import { print } from "std/io"
import { length } from "std/array"
import { range, for } from "std/iter"
type Trip = { "id": Int32, "dep": Int32 }
val findTrip = (trips: Trip[], target: Int32): Trip | Null =>
  var result: Trip | Null = null
  range(0, trips.length()).for(i =>
    val t = trips[i]
    if t["dep"] <= target then result = t
  )
  return result
val trips: Trip[] = [{"id": 1, "dep": 100}, {"id": 2, "dep": 150}]
val found = findTrip(trips, 160)
if found is Trip then print("found") else print("none")
val none = findTrip(trips, 50)
if none is Trip then print("ERROR") else print("notfound")
"#);
    assert_eq!(output, vec!["found", "notfound"]);
}

#[test]
fn test_nullable_record_is_check_match() {
    let output = run(r#"import { print } from "std/io"
import { length } from "std/array"
import { range, for } from "std/iter"
type Trip = { "id": Int32, "dep": Int32 }
val findTrip = (trips: Trip[], target: Int32): Trip | Null =>
  var result: Trip | Null = null
  range(0, trips.length()).for(i =>
    val t = trips[i]
    if t["dep"] <= target then result = t
  )
  return result
val trips: Trip[] = [{"id": 1, "dep": 100}, {"id": 2, "dep": 150}]
match findTrip(trips, 160)
  is Trip => print("found")
  is Null => print("none")
match findTrip(trips, 50)
  is Trip => print("ERROR")
  is Null => print("notfound")
"#);
    assert_eq!(output, vec!["found", "notfound"]);
}

// Sealed-record KIND_MAP heap field (PERFORMANCE.md § Representation is determined by the type): a NAMED record whose fields include a typed
// index-signature map `{ String: T }` now PACKS into a sealed struct — the Map lives inline as an
// owned `*LinMap` pointer slot (descriptor kind KIND_MAP=4 / NKIND_MAP=9), exactly like a String/
// Array heap field. This is the RAPTOR `Service { days, dates }` shape. The struct must construct
// (retain the map +1), read a dynamic map key off the packed field, and drop (release the map via
// the descriptor walk) with correct values. A standalone Service, a packed `Service[]` element, and
// a nested `Outer { s: Service }` all exercise the inline-map slot at construct/read/drop.
// (Storing a packed sealed record AS a `{String:Service}` map VALUE is a separate pre-existing
// keep-packed-into-map-value bug that crashes for scalar records too — not covered here.)
#[test]
fn test_sealed_record_with_map_field_kind_map() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"

type Service = { "startDate": Int32, "endDate": Int32, "days": { String: Boolean }, "dates": { String: Boolean } }
type Outer = { "s": Service }

// Standalone packed Service with two map fields; dynamic-key reads off the packed slots.
var days: { String: Boolean } = {}
days["mon"] = true
days["tue"] = false
var dates: { String: Boolean } = {}
dates["2026-01-01"] = true
val svc: Service = { "startDate": 20260101, "endDate": 20261231, "days": days, "dates": dates }
print(toString(svc["startDate"]))
print(toString(svc["days"]["mon"]))
print(toString(svc["days"]["tue"]))
print(toString(svc["dates"]["2026-01-01"]))

// Packed Service[] of map-field records; field read off contiguous elements.
var arr: Service[] = []
var d0: { String: Boolean } = {}
d0["x"] = true
push(arr, { "startDate": 1, "endDate": 2, "days": d0, "dates": d0 })
var d1: { String: Boolean } = {}
d1["x"] = false
push(arr, { "startDate": 3, "endDate": 4, "days": d1, "dates": d1 })
print(toString(length(arr)))
print(toString(arr[0]["days"]["x"]))
print(toString(arr[1]["days"]["x"]))

// Nested: a map field inside a nested sealed record.
val o: Outer = { "s": svc }
print(toString(o["s"]["days"]["mon"]))
"#);
    assert_eq!(
        output,
        vec![
            "20260101", "true", "false", "true", // standalone Service reads
            "2", "true", "false",                // Service[] length + element map reads
            "true",                              // nested Outer.s.days["mon"]
        ]
    );
}

// SEAL-FIELD correctness regression: `m[k]["field"]` where `m: { String: SealedRecord }` returned
// null instead of the field value. The root cause: `compile_ir_index` dispatched on a NullableRecord
// value (`Pt | Null`) via the union tag-dispatch path, which called `lin_get_tag(obj)` where `obj`
// is a raw sealed struct pointer — first byte = refcount, NOT a TaggedVal tag → always fell to the
// "null" branch. Fix: IR lowering emits a null-guarded FieldGet (null check → phi) for NullableRecord
// string-key index instead of materialising to a TaggedVal and calling lin_map_get. Also verifies
// the bound-element case: `val e = arr[i]; e["field"]` where arr is a HeapFieldRecord array uses the
// same offset-FieldGet path (e is already a NullableRecord).
#[test]
fn test_nullable_record_map_value_field_read() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"

type Pt = { "n": Int32, "x": Int32 }

// Case 1: { String: SealedRecord } map — m[k]["field"] must return the field, not null.
val m: { String: Pt } = { "a": { "n": 2, "x": 10 }, "b": { "n": 5, "x": 20 } }
print(toString(m["a"]["n"]))
print(toString(m["b"]["n"]))
// Absent key returns null gracefully.
val absent = m["z"]
print(toString(absent == null))

// Case 2: bound element — val e = arr[i]; e["field"] uses offset FieldGet.
var arr: Pt[] = []
push(arr, { "n": 7, "x": 30 })
push(arr, { "n": 9, "x": 40 })
val e0 = arr[0]
val e1 = arr[1]
print(toString(e0["n"]))
print(toString(e1["n"]))
"#);
    assert_eq!(output, vec!["2", "5", "true", "7", "9"]);
}

// Regression (object/record holding a typed-map FIELD is fully released): `lin_object_release`'s
// value-release loop was a hand-rolled copy that omitted TAG_MAP — so a `{ String: T }` map stored
// as a record/object FIELD (e.g. `ScanResults.bestArrivals`) was never released when the record
// dropped, leaking the whole map + nested contents on every discard. The release loop now routes
// through the canonical `release_tagged_payload` (which handles every tag). The record build/read
// must still produce correct values; an over-eager release would be a use-after-free.
#[test]
fn test_record_with_map_field_released_and_correct() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { keys } from "std/object"
import { length } from "std/array"

type Rec = { "m": { String: Int64 }, "n": { String: { String: Int64 } } }
val make = (): Rec =>
  var m: { String: Int64 } = {}
  var n: { String: { String: Int64 } } = {}
  range(0, 20).for(i =>
    m["S${i}"] = 5i64
    n["S${i}"] = {}
    n["S${i}"]["0"] = 7i64
  )
  return { "m": m, "n": n }

var total = 0
range(0, 50).for(i =>
  val r = make()
  total = total + length(keys(r["m"]))
)
print(toString(total))
"#);
    // 20 keys × 50 iterations = 1000.
    assert_eq!(output, vec!["1000"]);
}

// Regression (escaping-var object-literal field, Bug 1): a `var` captured by closures stored as
// FIELDS of an object literal that ESCAPES (returned / pushed to a collection). The cell must
// outlive the creating scope; the escape analysis marks it escaping and the function-exit FreeCell
// correctly skips it. Covers: (a) makeCounter-style factory that returns an object with `inc` /
// `get` methods sharing a var cell; (b) the same pattern inside a range-for inline loop body
// (where the loop creates N independent counter objects and pushes them into an outer array).
// Verifies values are correct — a UAF (premature FreeCell) would corrupt the read.
#[test]
fn test_var_cell_escaping_via_object_literal_field() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val makeCounter = () =>
  var count = 0
  return {
    "inc": () => count = count + 1,
    "get": () => count
  }

val c = makeCounter()
c["inc"]()
c["inc"]()
c["inc"]()
print(toString(c["get"]()))
"#);
    assert_eq!(output, vec!["3"]);
}

// Regression (escaping-var object-literal field in loop, Bug 1 variant): same pattern but the
// object factory is called inside a range-for inline body. The cell is created per-iteration in
// the loop-body block (non-entry), captured by two closures stored as object fields, and the
// object escapes into an outer array. The inline-body FreeCell must NOT fire for escaping cells.
#[test]
fn test_var_cell_escaping_via_object_in_loop_body() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { range, for } from "std/iter"

var counters: {}[] = []
range(0, 5).for(i =>
  var count = i * 10
  push(counters, {
    "inc": () => count = count + 1,
    "get": () => count
  })
)

counters[0]["inc"]()
counters[1]["inc"]()
counters[1]["inc"]()
print(toString(counters[0]["get"]()))
print(toString(counters[1]["get"]()))
print(toString(counters[2]["get"]()))
print(toString(counters[3]["get"]()))
print(toString(counters[4]["get"]()))
"#);
    assert_eq!(output, vec!["1", "12", "20", "30", "40"]);
}

// Regression (call-arg-box leak): a concrete Object passed to an AnyVal-typed param (`keys`)
// repeatedly under churn. Each call boxes the object into a fresh shell; the shell free must
// not touch the object's inner payload (which the object's own scope-exit release owns).
#[test]
fn test_object_to_json_param_under_churn() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { range, for } from "std/iter"
import { keys } from "std/object"

val o = {"a": 1, "b": 2}
var n = 0
range(0, 5000).for(j => n = n + length(keys(o)))
print(toString(n))
"#);
    // keys(o) has 2 entries; summed 5000 times = 10000.
    assert_eq!(output, vec!["10000"]);
}

// Path-8 Step 8.1: the for-terminal over a record chain (side-effecting) accumulating through a
// global var — the survivor reclaim must not double-free the materialized record nor leak it.
// dur>5 keeps all four → dist sum 1000.
#[test]
fn test_fused_record_chain_for_terminal() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter, for } from "std/iter"

type Trip = { "id": Int32, "dur": Int32, "dist": Int32 }
val trips: Trip[] = [
  { "id": 1, "dur": 10, "dist": 100 },
  { "id": 2, "dur": 20, "dist": 200 },
  { "id": 3, "dur": 30, "dist": 300 },
  { "id": 4, "dur": 40, "dist": 400 }
]
var sum = 0
trips.filter(t => t["dur"] > 5).map(t => t["dist"]).for(x => sum = sum + x)
print(toString(sum))
"#);
    assert_eq!(output, vec!["1000"]);
}

#[test]
fn test_values_entries_sealed_record_values_and_nulls() {
    // ADR-026: a sealed-record value type yields a PACKED `Point[]` (built by typed `push`, so the
    // layout matches what the repr pass assumes), and a null-valued entry is kept, not dropped.
    let output = run(r#"import { print } from "std/io"
import { values, entries } from "std/object"
import { toString } from "std/string"
import { length } from "std/array"

type Point = { "x": Int32, "y": Int32 }
var pm: { String: Point } = {}
pm["a"] = { "x": 1, "y": 2 }
pm["b"] = { "x": 3, "y": 4 }
val ps: Point[] = pm.values()
print(toString(ps[1]["x"] + ps[0]["y"]))
print(toString(pm.entries()[0][1]["y"]))
pm.entries(([k, p]) => print("${ k } ${ toString(p["x"] + p["y"]) }"))

var nm: { String: Int32 | Null } = {}
nm["a"] = 1
nm["b"] = null
print(toString(length(nm.values())))
print(toString(nm.entries()))
"#);
    assert_eq!(output, vec!["5", "2", "a 3", "b 7", "2", "[[\"a\", 1], [\"b\", null]]"]);
}

#[test]
fn test_values_entries_record_and_anyval_default_to_string_anyval() {
    // ADR-026: a record / `AnyVal` object gives `K = String`, `V = AnyVal` (sound: its values reach
    // the generic body boxed). Non-object arguments are still rejected.
    let output = run(r#"import { print } from "std/io"
import { values, entries } from "std/object"
import { toString } from "std/string"

val r = { "a": 1, "b": "x" }
val rv: AnyVal[] = r.values()
val re: [String, AnyVal][] = r.entries()
print(toString(rv))
print(re[1][0])
r.entries(([k, v]) => print("${ k }=${ toString(v) }"))
val j: AnyVal = { "q": [1, 2] }
print(toString(j.entries()))
val five: AnyVal = 5
print(toString(five.values()))
"#);
    assert_eq!(output, vec!["[1, \"x\"]", "b", "a=1", "b=x", "[[\"q\", [1, 2]]]", "[]"]);

    for bad in ["values(5)", "values([1, 2])", "entries(\"s\")", "entries(5, x => x)"] {
        let err = run_expect_err(&format!(
            "import {{ values, entries }} from \"std/object\"\nval x = {bad}\n"
        ));
        assert!(
            err.contains("Argument 1 has type") || err.contains("no matching overload"),
            "expected arg-type rejection for {bad}, got: {err}"
        );
    }
    // A record must not leak a `?T` result type: the element type is AnyVal, so assigning to a
    // concrete scalar array is an error naming `AnyVal[]`.
    let err = run_expect_err(
        "import { values } from \"std/object\"\nval r = { \"a\": 1 }\nval x: Boolean = r.values()\n",
    );
    assert!(err.contains("AnyVal[]"), "expected AnyVal[] result type, got: {err}");
}

#[test]
fn test_record_gate_resolves_the_import_binding_not_the_name() {
    // ADR-026 review regression: the record admission is keyed on the callee's BINDING, not its
    // name. A nested generic named `values` that shadows the std/object import must not admit a
    // record (it would read the `String` field as the `Int32` `V` bound from `d`).
    let err = run_expect_err(r#"import { print } from "std/io"
import { values } from "std/object"
val f = (): Int32 =>
  val values = <K, V>(m: { K: V }, d: V): V => d
  val r = { "a": "str" }
  val x: Int32 = values(r, 5)
  return x
print(f())
"#);
    assert!(err.contains("expected a map (an index-signature map value)"), "expected record rejection, got: {err}");
    assert!(!err.contains("?T"), "diagnostic must not leak raw TypeVar ids: {err}");

    // Only a DIRECT call of the import admits a record; an alias does not (documented).
    let err = run_expect_err(r#"import { keys } from "std/object"
val ks = keys
val x = ks({ "a": 1 })
"#);
    assert!(err.contains("expected a map"), "expected alias rejection, got: {err}");

    // A bare `{}` literal into a user generic `{ K: V }` keeps compiling (an empty map).
    let out = run(r#"import { print } from "std/io"
import { keys } from "std/object"
import { length } from "std/array"
val size = <K, V>(m: { K: V }): Int32 => keys(m).length()
print(size({}))
"#);
    assert_eq!(out, vec!["0"]);
}

#[test]
fn test_assign_narrowing_different_key_still_nullable() {
    // Soundness: only the ASSIGNED key narrows. A read of a DIFFERENT key `m[other]` is still
    // `String[] | Null`, so `m[other].push(...)` is rejected.
    let err = run_expect_err(r#"import { push } from "std/array"
val f = (m: { String: String[] }, k: String, other: String) =>
  m[k] = m[k] ?? []
  return m[other].push("x")
"#);
    assert!(
        err.contains("String[] | Null"),
        "expected `String[] | Null` for a different (unassigned) key, got:\n{err}"
    );
}

/// #230 / ADR-020: record fields are invariant in their numeric type.
#[test]
fn test_record_fields_invariant_in_numeric_type() {
    let err = run_expect_err(r#"val f = (w: { "x": Int32 }): Int32 => w["x"]
val r: { "x": UInt8 } = { "x": 1 }
f(r)
"#);
    assert!(err.contains("record fields are mutable"), "{err}");
    // nested, and through a union member
    let err = run_expect_err(r#"val f = (w: { "a": { "x": Int32 } }): Int32 => 1
val r: { "a": { "x": UInt8 } } = { "a": { "x": 1 } }
f(r)
"#);
    assert!(err.contains("record fields are mutable"), "{err}");
    let err = run_expect_err(r#"val f = (w: { "x": Int32 | Null }): Int32 => 1
val r: { "x": UInt8 | Null } = { "x": 1 }
f(r)
"#);
    assert!(err.contains("record fields are mutable"), "{err}");
    // extra-field width subtyping and fresh literals still work
    let out = run(r#"import { print } from "std/io"
val f = (w: { "x": Int64 }): Int64 => w["x"]
val wide: { "x": Int64, "y": String } = { "x": 4, "y": "s" }
val lit: { "x": Int64 } = { "x": 5 }
print(f(wide))
print(f(lit))
print(f({ "x": 6 }))
"#);
    assert_eq!(out, vec!["4", "5", "6"]);
}

#[test]
fn test_empty_object_literal_arg_map_param() {
    // Regression (sibling of the array case above): an EMPTY object literal `{}` passed as an
    // argument to a typed index-signature map param `{ String: T }` (`Type::Map`) was REJECTED at
    // type-check time. infer_call's first pass typed the arg bottom-up via `infer_expr`, so `{}`
    // inferred to an empty structural `Object`, which then failed to match the concrete `Map(T)`
    // param (`Argument 1 has type {  }, expected { String: Int32 }`). A LOCAL annotated `val m:
    // { String: T } = {}` already worked, so the runtime/Map type are fine — only the empty `{}`
    // in argument position was broken. The fix routes object-literal args through expected-type-
    // directed `check_expr` against a concrete (TypeVar-free) `Map` param, so the literal adopts
    // the param's `Map(T)` representation. Insert two keys and read them back; cover String->Int32
    // and String->String value types.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val di = (m: { String: Int32 }): Null =>
  m["a"] = 3
  m["b"] = 4
  print("a=${toString(m["a"])} b=${toString(m["b"])}")
di({})

val ds = (m: { String: String }): Null =>
  m["x"] = "hi"
  m["y"] = "bye"
  print("x=${m["x"]} y=${m["y"]}")
ds({})
"#);
    assert_eq!(output, vec!["a=3 b=4", "x=hi y=bye"]);
}

#[test]
fn test_default_args_cross_module_nullable_record() {
    // Regression: an imported function with a `T | Null = null` default on a sealed-record param
    // failed to link — `$defaultN` wrapper was not emitted because `is_union_ty` returns false for
    // NullableRecord (a raw nullable ptr repr), causing `default_cannot_inhabit_param` to wrongly
    // bail. The fix adds `!is_nullable_sealed_record(param_ty)` to the gate so the wrapper IS emitted.
    let dir = std::env::temp_dir().join(format!("lin_da_nr_xmod_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("lib.lin"),
        "export type Foo = { \"x\": Int32 }\n\
         export val g = (a: Int32, b: Int32, c: Int32, d: Foo | Null = null): Int32 =>\n\
        \x20 return if d == null then a + b + c else d[\"x\"]\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ g }} from "{}/lib"
print(toString(g(1, 2, 3)))
print(toString(g(1, 2, 3, {{ "x": 99 }})))
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["6", "99"]);
}

#[test]
fn test_imported_type_with_forward_referenced_field_type() {
    // Regression: an exported type alias whose body references a SIBLING type declared LATER in
    // the same file must be importable WITHOUT also importing that sibling. The importer only uses
    // the alias; the field type is an internal detail of the alias's definition.
    //
    // Previously this failed with "Unknown type 'Trip'": type-decl bodies were resolved in
    // (hoisted) source order, so `TimetableLeg` (declared before `Trip`) collapsed its `Trip`
    // field to a bare `Named("Trip")` via the cycle guard — the sibling was still a placeholder.
    // That unexpanded forward reference leaked into the module signature and then failed to resolve
    // in the importer, where `Trip` is not in scope. The export-collection pass now re-resolves
    // bodies against the fully-populated env, expanding such forward references inline.
    let dir = std::env::temp_dir().join(format!("lin_imptype_fwd_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    // `TimetableLeg` references `Trip`, declared AFTER it — mirrors gtfs.lin's ordering.
    std::fs::write(dir.join("gtfs.lin"),
        "export type Leg = { \"origin\": String }\n\
         export type TimetableLeg = Leg & { \"trip\": Trip }\n\
         export type Trip = { \"tripId\": String }\n").unwrap();
    // The importer pulls in ONLY `TimetableLeg`, never `Trip`.
    let main = format!(r#"import {{ print }} from "std/io"
import {{ TimetableLeg }} from "{}/gtfs"
val leg: TimetableLeg = {{ "origin": "NRW", "trip": {{ "tripId": "t1" }} }}
print(leg["trip"]["tripId"])
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(output, vec!["t1"]);
}

#[test]
fn test_named_fn_as_function_arg_to_multiparam_user_fn() {
    // Regression: passing a top-level NAMED function as a `Function`-typed ARGUMENT to a
    // multi-param USER function (alongside other heap/scalar params) used to DROP the arg.
    // A bare `LocalGet` of a global-fn slot in value position fell through to a placeholder
    // null temp with no defining instruction, so codegen's arg collection (filter_map over
    // temp_map) silently dropped it — emitting 3 args for a 4-param call. A RECURSIVE callee
    // then failed to build ("Incorrect number of arguments passed to called function!"); a
    // NON-RECURSIVE callee built then SEGFAULTED when it invoked the missing Function arg.
    // Fix: materialize the named fn as a closure VALUE (MakeClosure, no captures) like a
    // lambda literal would. Covers recursive + non-recursive callees, AnyVal + Int args.

    // Recursive callee, AnyVal args.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val leaf = (t: AnyVal, p: Int32): AnyVal => { "v": p }
val combine = (t: AnyVal, l: AnyVal, p: Int32, f: Function): AnyVal =>
  return if p >= 2 then { "v": l }
  else
    val r = f(t, p + 1)
    combine(t, r, r["v"], f)
val go = (t: AnyVal): AnyVal => combine(t, { "v": 0 }, 0, leaf)
print(toString(go([])))
"#);
    assert_eq!(output, vec![r#"{"v": {"v": 2}}"#]);

    // Non-recursive callee, AnyVal args.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val leaf = (t: AnyVal, p: Int32): AnyVal => { "v": p }
val combine = (t: AnyVal, l: AnyVal, p: Int32, f: Function): AnyVal => f(t, p)
val go = (t: AnyVal): AnyVal => combine(t, { "v": 0 }, 0, leaf)
print(toString(go([])))
"#);
    assert_eq!(output, vec![r#"{"v": 0}"#]);

    // Non-recursive callee, all-Int args.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val leaf = (t: Int32, p: Int32): Int32 => t + p
val combine = (t: Int32, l: Int32, p: Int32, f: Function): Int32 => f(t, p)
val go = (t: Int32): Int32 => combine(t, 0, 0, leaf)
print(toString(go(9)))
"#);
    assert_eq!(output, vec!["9"]);
}

#[test]
fn test_tostring_objects_and_arrays() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

val obj = { "name": "Bob", "age": 25 }
print(toString(obj))
val arr = [1, "two", true, null]
print(toString(arr))
"#);
    // Phase 2: non-sealed objects are backed by LinMap (hash map). toString serializes keys
    // in alphabetical order for deterministic output (insertion order is not preserved).
    assert_eq!(output, vec![
        r#"{"name": "Bob", "age": 25}"#,
        r#"[1, "two", true, null]"#,
    ]);
}

#[test]
fn test_object_spread_behaviours() {
    // Consolidated object-spread behaviours (5 former one-build tests → one program; each case
    // keeps uniquely-named bindings and its assertions in order).
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { keys } from "std/object"

// basic: spread then add a new key.
val basicSrc = { "a": 1, "b": 2 }
val basic = { ...basicSrc, "c": 3 }
print(toString(basic["a"]))
print(toString(basic["b"]))
print(toString(basic["c"]))
print(toString(keys(basic)))

// override: an explicit key after a spread overrides the spread value.
val ovrSrc = { "a": 1, "b": 2 }
val ovr = { ...ovrSrc, "a": 99 }
print(toString(ovr["a"]))
print(toString(ovr["b"]))
print(toString(keys(ovr)))

// multiple: a later spread overrides an earlier one on overlapping keys.
val mulA = { "x": 1, "y": 2 }
val mulB = { "y": 20, "z": 30 }
val mul = { ...mulA, ...mulB }
print(toString(mul["x"]))
print(toString(mul["y"]))
print(toString(mul["z"]))
print(toString(keys(mul)))

// empty_source: spreading `{}` contributes no fields.
val emptySrc = { ...{}, "a": 1 }
print(toString(emptySrc["a"]))
print(toString(keys(emptySrc)))

// null_noop: spreading null contributes no fields (not a runtime error).
val nullSrc = { ...null, "a": 1 }
print(toString(nullSrc["a"]))
print(toString(keys(nullSrc)))
"#);
    assert_eq!(
        output,
        vec![
            "1", "2", "3", "[\"a\", \"b\", \"c\"]", // basic
            "99", "2", "[\"a\", \"b\"]",            // override
            "1", "20", "30", "[\"x\", \"y\", \"z\"]", // multiple
            "1", "[\"a\"]",                         // empty_source
            "1", "[\"a\"]",                         // null_noop
        ]
    );
}

#[test]
fn test_object_grow_past_inline_capacity() {
    // Single-allocation objects (header + entries in one block, FLAG_INLINE) must correctly
    // MIGRATE their entries to a separately-heap-allocated buffer when grown past the initial
    // capacity via dynamic `lin_object_set` — preserving every prior key/value through the
    // migration. A literal `{...}` is alloc'd at exactly its field count, and `{}` at cap 1, so
    // adding 30 fields forces several inline→heap migrations (cap 1→2→4→…→32). The full
    // set-then-sum round-trip confirms every migrated entry is intact and the value RC balances.
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { keys } from "std/object"
import { length } from "std/array"
import { for, range } from "std/iter"

var o: AnyVal = {}
range(0, 30).for(i => lin_object_set(o, "k${toString(i)}", i * 10))
var sum = 0i64
range(0, 30).for(i => sum = sum + o["k${toString(i)}"])
print(toString(length(keys(o))))
print(toString(sum))
"#);
    assert_eq!(output, vec!["30", "4350"]);
}

#[test]
fn test_typed_map_field_in_record() {
    // Regression (ADR-026 §5.1.1): a `{ String: T }` typed map living as a FIELD of an enclosing
    // record. Before the fix, the directed object-checking path in `check_object_against` only
    // engaged when an expected field was a `StrLit` singleton, so a record like `Resp` with a
    // `headers: { String: String }` field (no StrLit field) fell back to undirected inference —
    // the inner `headers` literal got its own fixed-record type `{ "Content-Type": String }` and
    // the whole-record structural check failed. The gate now also engages on a `Map` field, so the
    // inner literal key-widens to a real `LinMap` and the entry is retrievable at runtime.
    //
    // Case (a): a NON-EMPTY header literal; Case (b): an EMPTY `{}` header (the common http path).
    let output = run(r#"import { print } from "std/io"

type Resp = { "status": Int32, "headers": { String: String }, "body": String }

val mk = (): Resp => { "status": 200, "headers": { "Content-Type": "application/json" }, "body": "x" }
val mkEmpty = (): Resp => { "status": 204, "headers": {}, "body": "" }

val r = mk()
val h: { String: String } = r["headers"]
print(h["Content-Type"])

val e = mkEmpty()
val eh: { String: String } = e["headers"]
match eh["Content-Type"]
  is String => print("present")
  else => print("absent")
"#);
    // (a) non-empty header read back; (b) empty map → missing key narrows to the else branch.
    assert_eq!(output, vec!["application/json", "absent"]);
}

#[test]
fn test_stream_in_object_field_rejected() {
    let err = run_expect_err(r#"import { readStream } from "std/stream"
import { writeFile } from "std/fs"
writeFile("/tmp/lin_so.txt", "x")
val s = readStream("/tmp/lin_so.txt")
val o = { "s": s }
"#);
    assert!(
        err.contains("object field") || err.contains("Stream"),
        "expected an object-field placement error, got:\n{err}"
    );
}

// Two MUTUALLY-recursive functions that RETURN A RECORD used to segfault: the first-checked
// function's `if`-merge result inferred as a spurious `Union([{…}, Named("R")])` (boxed) because a
// call to the not-yet-checked sibling carried the UNRESOLVED `Named("R")` alias from the forward
// declaration, while the literal branch carried the structural sealed `{…}`. The function then
// returned that boxed-union repr, but the sibling actually returns the SEALED PACKED struct → the
// return-coerce read a packed-struct pointer as a boxed TaggedVal (`lin_unbox_ptr`) → garbage
// pointer → SIGSEGV. Fix: expand `Named` aliases in a call's resolved return type against the
// now-resolved env so both sides agree on the packed sealed representation. Self-recursion never
// hit this (it TCO's — the recursive call is a back-edge, never a record-returning `call`).
#[test]
fn test_mutual_recursion_returning_sealed_record() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

type R = { "v": Int32 }
val f = (n: Int32): R =>
  return if n <= 0 then { "v": 0 } else g(n - 1)
val g = (n: Int32): R =>
  return if n <= 0 then { "v": 1 } else f(n - 1)
print(toString(f(5)["v"]))
print(toString(g(5)["v"]))
"#);
    // f(5)→g(4)→f(3)→g(2)→f(1)→g(0)={v:1}; g(5)→f(4)→…→f(0)={v:0}.
    assert_eq!(output, vec!["1", "0"]);
}

// Regression: a combinator result whose lambda returns an UNSEALED object literal (so the runtime
// value is a BOXED `Object[]`) bound to an explicit PACKED sealed-scalar-array annotation (`Pt[]`),
// then read through a representation-dispatched op. The annotation made downstream index/`.for`/
// field-read emit PACKED const-offset reads, but the bound value was a boxed array → the boxed
// element pointers were mis-read as inline packed struct bytes → garbage (printed `7 7`, a value no
// field holds). Fix: `lower::type_repr_differs` now detects the packed-sealed-array-vs-boxed-array
// representation disagreement at the binding boundary and emits a `Coerce`, which codegen's
// `sealed_array_project_owned` materializes into a genuine packed buffer (matching the annotation).
#[test]
fn test_combinator_boxed_result_bound_to_packed_sealed_array() {
    // map → for/index/field. The lambda returns an UNSEALED literal, so map's runtime result is a
    // boxed Object[]; binding to `Pt[]` must materialize a packed buffer that reads back correctly.
    let mapped = run(r#"import { print } from "std/io"
import { map, filter, for } from "std/iter"
import { toString } from "std/string"
type Pt = { "x": Int32, "y": Int32 }
val pts: Pt[] = [{ "x": 1, "y": 2 }, { "x": 3, "y": 4 }, { "x": 5, "y": 6 }]
val shifted: Pt[] = pts.map(p => { "x": p["x"] + 10, "y": p["y"] })
shifted.for(p => print(toString(p["x"])))
print(toString(shifted[0]["x"]))
print(toString(shifted[1]["x"]))
print(toString(shifted[2]["y"]))
val kept: Pt[] = pts.filter(p => p["x"] > 2)
kept.for(p => print(toString(p["x"])))
print(toString(kept[0]["y"]))
"#);
    // shifted x's via for: 11,13,15 ; shifted[0].x=11, shifted[1].x=13, shifted[2].y=6.
    // filter x>2 keeps {3,4},{5,6}: x's via for 3,5 ; kept[0].y=4.
    assert_eq!(
        mapped,
        vec!["11", "13", "15", "11", "13", "6", "3", "5", "4"]
    );
}

// Regression: a LITERAL-KEY field WRITE into a PACKED SEALED RECORD (`rec["f"] = …`). Before the
// FieldSet fix, codegen routed every sealed-record `obj_ty` (Named alias or inline `{...}`) write
// through `lin_object_set`, which reads a packed sealed struct's bytes as a LinObject header and
// crashed (`index_cap` underflow in `index_probe`). The fix lowers a literal-key write of a present
// field into a constant-offset packed-struct store. This is the exact shape `std/random`'s `Rng`
// handle relies on (a mutable `{ state: UInt64, inc: UInt64 }` advanced in place through a helper).
#[test]
fn test_sealed_record_field_write_through_helper() {
    // Mutate a field of a NAMED sealed record through a function-arg reference (the mutation must be
    // visible at the call site — a sealed record is a mutable reference like an array).
    let scalar = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type Counter = { "state": Int32, "inc": Int32 }
val advance = (c: Counter): Null =>
  c["state"] = c["state"] + c["inc"]
  null
val c: Counter = { "state": 0, "inc": 7 }
advance(c)
advance(c)
print(toString(c["state"]))
"#);
    assert_eq!(scalar, vec!["14"]);

    // The wide-scalar case the PCG core uses: a two-field UInt64 sealed record, advanced in place.
    // (UInt64 + named-alias + 2 fields was the precise trigger; an inline `{...}` happened to box.)
    let u64 = run(r#"import { print } from "std/io"
import { toUInt64 } from "std/number"
type Rng = { "state": UInt64, "inc": UInt64 }
val advance = (rng: Rng): Null =>
  rng["state"] = rng["state"] * toUInt64(6364136223846793005) + rng["inc"]
  null
val rng: Rng = { "state": toUInt64(0), "inc": toUInt64(1442695040888963407) }
advance(rng)
advance(rng)
print("${rng["state"]}")
"#);
    // state0=0; s1 = 0*MUL + INC = INC; s2 = INC*MUL + INC (wrapping u64).
    // INC=1442695040888963407, MUL=6364136223846793005.
    // s2 = (1442695040888963407 * 6364136223846793005 + 1442695040888963407) mod 2^64.
    assert_eq!(u64, vec!["1876011003808476466"]);

    // A HEAP field (String) write into a sealed record: the old pointer is released and the new one
    // retained (one net +1 in the struct), so no leak / UAF and the value round-trips.
    let heapf = run(r#"import { print } from "std/io"
type Box = { "tag": Int32, "name": String }
val rename = (b: Box, n: String): Null =>
  b["name"] = n
  null
val b: Box = { "tag": 1, "name": "old" }
rename(b, "new")
print(b["name"])
"#);
    assert_eq!(heapf, vec!["new"]);
}

// Variants of the mutual-recursion-record-return fix: a multi-field sealed record, a boxed record
// (an `AnyVal` field forces the boxed `LinObject` repr), a `String` return, and a scalar return
// (the non-record case that always worked — a regression guard). All must round-trip correctly.
#[test]
fn test_mutual_recursion_record_return_variants() {
    // Multi-field sealed record (scalar fields of mixed width).
    let sealed2 = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type P = { "x": Int32, "y": Float64 }
val f = (n: Int32): P =>
  return if n <= 0 then { "x": 10, "y": 1.5 } else g(n - 1)
val g = (n: Int32): P =>
  return if n <= 0 then { "x": 20, "y": 2.5 } else f(n - 1)
val r = f(5)
print(toString(r["x"]))
print(toString(r["y"]))
"#);
    assert_eq!(sealed2, vec!["20", "2.5"]);

    // Boxed record: an `AnyVal`-typed field is not a sealed-scalar field, so the record is the
    // boxed `LinObject` repr — the cross-function return must stay boxed on both sides.
    let boxed = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type R = { "v": AnyVal }
val f = (n: Int32): R =>
  return if n <= 0 then { "v": 0 } else g(n - 1)
val g = (n: Int32): R =>
  return if n <= 0 then { "v": 1 } else f(n - 1)
print(toString(f(5)["v"]))
"#);
    assert_eq!(boxed, vec!["1"]);

    // String return (heap value, not a record).
    let s = run(r#"import { print } from "std/io"
val f = (n: Int32): String =>
  return if n <= 0 then "even" else g(n - 1)
val g = (n: Int32): String =>
  return if n <= 0 then "odd" else f(n - 1)
print(f(5))
"#);
    assert_eq!(s, vec!["odd"]);

    // Scalar return (the always-worked case — regression guard).
    let scalar = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val f = (n: Int32): Int32 =>
  return if n <= 0 then 0 else g(n - 1)
val g = (n: Int32): Int32 =>
  return if n <= 0 then 1 else f(n - 1)
print(toString(f(5)))
"#);
    assert_eq!(scalar, vec!["1"]);
}

#[test]
fn test_reduce_boxed_seed_returned_through_sealed_array_annotation() {
    // Regression: a function declared `: T[]` (T a sealed record) whose body returns
    // `arr.reduce(seed, fn)` where `seed` is a BOXED array from a generic combinator (e.g.
    // `flatMap`) and `reduce` runs over an EMPTY array (so it returns the boxed seed unchanged).
    // The function-return coercion (union box → sealed `T[]`) used a BORROWING projection of the
    // kept-packed buffer — but a function return TRANSFERS ownership to the caller, so the returned
    // array aliased a scope-owned value that was then double-released →
    // freed before `ret` → corrupt array header (garbage `.length()`, then a downstream
    // `lin_unbox_int64` null-deref when the caller read a field). Fix: use the OWNED projection
    // (retain in kp) and fully release the source box on the return path. This is the bug that
    // silently corrupted RAPTOR journeys once the parser `else`-attachment bug was fixed.
    let src = "\
import { print } from \"std/io\"
import { toString } from \"std/string\"
import { length } from \"std/array\"
import { flatMap, reduce } from \"std/iter\"
type Rec = { \"x\": Int32, \"y\": UInt32 }
type Other = { \"z\": Int32 }
val build = (xs: Rec[], empties: Other[]): Rec[] =>
  val seed = xs.flatMap(r => [r])
  return empties.reduce(seed, (acc, e) => acc)
val main = (): Null =>
  val xs: Rec[] = [{ \"x\": 1, \"y\": 1000u32 }, { \"x\": 2, \"y\": 2000u32 }]
  val js = build(xs, [])
  print(toString(js.length()))
  print(toString(js[0][\"y\"]))
main()
";
    assert_eq!(
        run(src),
        vec!["2", "1000"],
        "boxed reduce-seed returned through `: T[]` must keep a valid, owned array"
    );
}

// Regression (sealed-record combinator element leak): `map` over a sealed-record array whose
// callback returns a SCALAR FIELD (`x => x["a"]`) reads each element via the `Index` op, which
// materialises a FRESH +1 sealed struct per element (packed-array `sealed_array_materialize_elem`
// or boxed-array `sealed_project_from`, both retaining their heap fields). The body extracts a copy
// of one scalar field — the struct itself is NEVER moved into the (`Int32[]`) result — so the lowerer
// must release it each iteration (the new `free_combinator_sealed_elem`) or it leaks one struct per
// element, per `map` call (ASan-confirmed linear across all sealed field shapes; the same applies to
// `for`/`while`/`reduce` over a sealed array). cargo test can't see the leak; this guards that the
// per-element release is CORRECT — an over-eager release would free a still-referenced field and
// corrupt the result or crash. Run in a loop so a per-iteration double-free would surface as a wrong
// total / abort. The ASan stdlib+example leg + the sealed harness guard the no-double-free half.
#[test]
fn test_map_scalar_field_over_sealed_record_array_in_loop() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { map } from "std/iter"

type T = { "a": Int32, "b": Int32 }

val once = (i: Int32): Int32 =>
  var ts: T[] = []
  push(ts, { "a": i, "b": 0 })
  push(ts, { "a": i + 10, "b": 0 })
  val ds: Int32[] = map(ts, (x) => x["a"])
  return ds[0] + ds[1]

val loop = (i: Int32, n: Int32, acc: Int32): Int32 =>
  return if i >= n then acc
  else loop(i + 1, n, acc + once(i))

print(toString(loop(0, 1000, 0)))
"#);
    // sum over i in 0..1000 of (i + (i+10)) = 2*sum(0..999) + 10*1000 = 999000 + 10000 = 1009000
    assert_eq!(out, vec!["1009000"]);
}

// SILENT DATA-LOSS regression: `push(obj[k], rec)` into an array stored inside an AnyVal
// object/map field, where `rec`'s record type is packable. The packable element pinned the
// generic `push`'s `T` to a packed-sealed element, selecting the `push$Obj_…` specialization
// whose arg coercion MATERIALIZED a fresh detached packed buffer (`lin_sealed_array_alloc`) from
// the boxed array the container holds — the push mutated the copy, the stored array stayed empty,
// and `length(obj[k])` re-read it as 0 (silent drop). The fix routes an in-place-mutator receiver
// that is a container index-read through the boxed `$AnyVal` path (`lin_push_dyn`), mutating the
// REAL stored array. Asserts both the corrected length AND element read-back through the field.
#[test]
fn test_push_into_json_object_field_array_reads_back() {
    let out = run(r#"import { print } from "std/io"
import { length, push } from "std/array"
type Pt = { "x": Int32, "y": Int32 }
val mk = (x: Int32, y: Int32): Pt => { "x": x, "y": y }
val main = (): Null =>
  var obj: AnyVal = {}
  obj["k"] = []
  push(obj["k"], mk(3, 4))
  push(obj["k"], mk(5, 6))
  print("${length(obj["k"])}")
  print("${obj["k"][0]["x"]}")
  print("${obj["k"][1]["y"]}")
main()
"#);
    assert_eq!(out, vec!["2", "3", "6"]);
}

#[test]
fn test_concrete_object_into_json_var_loop() {
    // Regression companion to the String case: a fresh concrete Object boxed into an AnyVal var
    // each iteration. Exercises the same transient-coercion-box free path with an Object payload
    // and confirms the final stored value is correct.
    let out = run(r#"import { range, for } from "std/iter"
import { toString } from "std/string"
import { print } from "std/io"

var last: AnyVal = null
range(0, 5).for(i => last = { "n": i })
print(toString(last))
"#);
    assert_eq!(out, vec![r#"{"n": 4}"#]);
}

#[test]
fn test_index_assign_value_result_map_object_array() {
    // The assigned-value result across container kinds and value kinds, each consumed directly:
    //   - map scalar value (returned and printed),
    //   - object field STRING value (heap rc) returned from a block,
    //   - array index value used in an expression.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

// map, scalar value: the assignment IS the returned value
val m: { String: Int32 } = {}
print(toString(m["a"] = 42))

// object field, heap (String) value
type Rec = { "name": String }
val r: Rec = { "name": "" }
val n: String = r["name"] = "lin"
print(n)

// array slot, scalar value used in arithmetic
var xs: Int32[] = [0, 0, 0]
print(toString((xs[1] = 7) + 1))
print(toString(length(xs)))
"#);
    assert_eq!(out, vec!["42", "lin", "8", "3"]);
}

// ── `is <ObjectType>` deep type validation (ADR-029) ──────────────────────────

#[test]
fn test_is_objecttype_deep_validation() {
    // Consolidated `is <ObjectType>` deep type validation (ADR-029; 4 former one-build tests →
    // one program, uniquely-named types, assertions preserved in order). `is T` deep-validates
    // field TYPES (not just presence), recurses into nested objects, narrows soundly on a match,
    // and inherits fromJson's number policy.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type Person = { "name": String, "age": Int32 }
type Nested = { "addr": { "zip": Int32 } }
type NumBox = { "n": Int32 }
type DataBox = { "data": AnyVal }

val main = (): Null =>
  // rejects_wrong_field_type: age as a string (keys present, WRONG type) must NOT match.
  val badType: DataBox = { "data": { "name": "ok", "age": "not-an-int" } }
  val v1: AnyVal = badType["data"]
  print(if v1 is Person then "WRONG-MATCH" else "rejected")
  val goodType: DataBox = { "data": { "name": "ok", "age": 5 } }
  val w1: AnyVal = goodType["data"]
  print(if w1 is Person then "matched" else "WRONG-NO-MATCH")

  // deep_nested: validation recurses into NESTED object fields.
  val badNest: DataBox = { "data": { "addr": { "zip": "oops" } } }
  val v2: AnyVal = badNest["data"]
  print(if v2 is Nested then "WRONG" else "nested-rejected")
  val goodNest: DataBox = { "data": { "addr": { "zip": 90210 } } }
  val w2: AnyVal = goodNest["data"]
  print(if w2 is Nested then "nested-matched" else "WRONG")

  // accepts_valid_and_narrows: a well-typed value matches AND the narrowed field access is sound.
  val ok: DataBox = { "data": { "name": "Ada", "age": 36 } }
  val v3: AnyVal = ok["data"]
  if v3 is Person then print("age+1=${toString(v3["age"] + 1)}") else print("no")

  // number_policy: a non-integral number fails an Int target; `is` converts nothing (#207), so a
  // float-tagged value (even integral 5.0) also fails an Int target (it would be misread as an int).
  val frac: DataBox = { "data": { "n": 3.14 } }
  val v4: AnyVal = frac["data"]
  print(if v4 is NumBox then "WRONG-frac" else "frac-rejected")
  val whole: DataBox = { "data": { "n": 5.0 } }
  val w4: AnyVal = whole["data"]
  print(if w4 is NumBox then "WRONG-int" else "integral-float-rejected")
main()
"#);
    assert_eq!(
        out,
        vec![
            "rejected", "matched",                  // rejects_wrong_field_type
            "nested-rejected", "nested-matched",    // deep_nested
            "age+1=37",                             // accepts_valid_and_narrows
            "frac-rejected", "integral-float-rejected", // number_policy
        ]
    );
}

#[test]
fn test_json_reporter_structured_expected_actual() {
    let fixture = write_test_fixture(STRUCTURED_FIXTURE);
    let (success, lines) = run_test_json(&fixture, &[]);
    let _ = fs::remove_file(&fixture);

    assert!(!success, "fixture with failing tests should exit non-zero");

    let records: Vec<serde_json::Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("invalid JSON line {:?}: {}", l, e)))
        .collect();

    // The numeric `toBe` failure carries structured expected/actual as JSON NUMBERS.
    let eq = records
        .iter()
        .find(|r| r["event"] == "test" && r["name"] == "equality fail")
        .unwrap_or_else(|| panic!("missing 'equality fail' record; got:\n{:?}", records));
    assert_eq!(eq["status"], "fail");
    assert_eq!(eq["expected"], serde_json::json!(3), "expected should be the JSON number 3");
    assert_eq!(eq["actual"], serde_json::json!(2), "actual should be the JSON number 2");

    // A string containing quotes round-trips through toJson escaping as a proper JSON string.
    let q = records
        .iter()
        .find(|r| r["event"] == "test" && r["name"] == "string with quotes")
        .unwrap_or_else(|| panic!("missing 'string with quotes' record; got:\n{:?}", records));
    assert_eq!(q["expected"], serde_json::json!("bye"));
    assert_eq!(
        q["actual"],
        serde_json::json!("he said \"hi\""),
        "actual should be the JSON string with embedded quotes intact"
    );

    // A `toSatisfy` failure has NO structured pair — message only.
    let sat = records
        .iter()
        .find(|r| r["event"] == "test" && r["name"] == "satisfy fail")
        .unwrap_or_else(|| panic!("missing 'satisfy fail' record; got:\n{:?}", records));
    assert_eq!(sat["status"], "fail");
    assert!(sat.get("expected").is_none(), "toSatisfy must not carry 'expected'; got:\n{:?}", sat);
    assert!(sat.get("actual").is_none(), "toSatisfy must not carry 'actual'; got:\n{:?}", sat);
    assert!(sat["message"].as_str().unwrap_or("").contains("predicate"), "satisfy message preserved");
}

// Stage 0.5 sealed-records run-equivalence: a NAMED record type now carries an (inert) `sealed`
// marker through resolution, while anonymous object literals do not. This test proves the marker
// is BEHAVIOR-INERT: a named-typed value and a structurally-equal anonymous literal still
// inter-operate exactly as before — assign across in BOTH directions, pass into the named param
// position, read fields, and compare equal (including a WIDER literal with an extra field, which
// structural compatibility still permits). See ADR-026 (Stage 0.5: inert sealed marker).
#[test]
fn test_sealed_marker_is_inert_named_vs_anonymous_interop() {
    let out = run(r#"
import { print } from "std/io"
type Point = { "x": Int32, "y": Int32 }

val dist = (p: Point): Int32 => p["x"] + p["y"]

// A named-typed binding.
val named: Point = { "x": 1, "y": 2 }
// An anonymous literal whose inferred (unsealed) type still flows into a named Point slot.
val fromAnon: Point = { "x": 4, "y": 5 }
// A WIDER anonymous literal (extra field) is still structurally compatible at the param.
val wide = { "x": 10, "y": 20, "extra": 99 }

print("named=${dist(named)}")
print("fromAnon=${dist(fromAnon)}")
print("wide=${dist(wide)}")
// Equality holds across a named value and an anonymous literal of identical fields.
val anon = { "x": 1, "y": 2 }
print("eq=${named == anon}")
// The wider value keeps its extra field outside the call (source is untouched).
print("extra=${wide["extra"]}")
"#);
    assert_eq!(
        out,
        vec!["named=3", "fromAnon=9", "wide=30", "eq=true", "extra=99"]
    );
}

#[test]
fn test_intersection_field_conflict_is_error() {
    // Same key, different types → clear type error at the type declaration.
    let (ok, out) = check_source(r#"
type X = { "k": Int32 } & { "k": String }
"#);
    assert!(!ok, "conflict must fail type check");
    assert!(
        out.contains("conflicting field \"k\""),
        "expected conflict error, got: {}",
        out
    );
}

#[test]
fn test_intersection_non_record_operand_is_error() {
    // A non-record operand → clear record-only error at the type declaration.
    let (ok, out) = check_source(r#"
type X = Int32 & String
"#);
    assert!(!ok, "non-record intersection must fail type check");
    assert!(
        out.contains("only valid between record types"),
        "expected record-only error, got: {}",
        out
    );
}

#[test]
fn test_intersection_omission_rejected_named_sealed_inherited() {
    // Omitting a merged field from an `&`-defined named type is rejected (named=sealed inherited).
    let err = run_expect_err(r#"
type Person = { "age": UInt8, "name": String }
type OldPerson = Person & { "wisdom": Boolean }
val bad: OldPerson = { "age": 1u8, "name": "x" }
"#);
    // With named-type display (fix/lsp-named-type-display), the expected type shows as the
    // alias name "OldPerson" rather than the structural form listing all fields. The error still
    // correctly rejects the literal missing the "wisdom" field.
    assert!(
        err.contains("OldPerson"),
        "expected omission error mentioning OldPerson type, got: {}",
        err
    );
}

#[test]
fn test_boxed_record_array_fused_field_read() {
    // BoxedArrayFieldGet fusion (perf/token-alloc): `arr[i].field` / `arr[i]["field"]` over a BOXED
    // `Object[]` whose element is a sealed record WITH HEAP FIELDS (a `Token` = two Strings) — the
    // calc/interp tokenizer shape. Such an array is NOT a packed sealed-scalar array (the gate rejects
    // heap-field elements), so it stays a boxed `Object[]`. The lowerer fuses the index+field read to a
    // single borrowed `lin_array_get` + `lin_object_get` instead of MATERIALIZING the whole element
    // into a fresh sealed struct (alloc + read every field + per-field retain + reload + release) per
    // access. This asserts the fused read is behaviorally correct: every field reads back its true
    // value through both `["field"]` and the helper-typed path, push grows the array, length is right,
    // and an out-of-bounds guard still returns the sentinel. (RC soundness — no UAF/leak — is verified
    // separately under ASan; this is the behavioral gate.)
    let out = run(r#"
import { print } from "std/io"
import { push, length } from "std/array"
import { toString } from "std/string"
type Token = { "kind": String, "text": String }
val build = (): Token[] =>
  var t: Token[] = []
  push(t, { "kind": "num", "text": "42" })
  push(t, { "kind": "op", "text": "+" })
  push(t, { "kind": "num", "text": "7" })
  return t
val kindAt = (toks: Token[], pos: Int32): String =>
  return if pos >= length(toks) then "eof" else toks[pos]["kind"]
val toks = build()
print("${length(toks)}")
print("${kindAt(toks, 0)} ${toks[0]["text"]}")
print("${kindAt(toks, 1)} ${toks[1]["text"]}")
print("${kindAt(toks, 2)} ${toks[2]["text"]}")
print(kindAt(toks, 9))
"#);
    assert_eq!(out, vec!["3", "num 42", "op +", "num 7", "eof"]);
}

// ───────────────────── Stage 6a: TAG_RECORD (sealed ptr as tagged dynamic value) ─────────────────
// A typed sealed record placed in an AnyVal/dynamic slot must be observable as a TAG_RECORD value
// (Stage 6a). The runtime routes `lin_box_record` (O(1) pointer wrap, no field copy) instead of
// materializing to a LinObject. Consumer arms (eq, toString, json, field access via descriptor)
// must all dispatch correctly on TAG_RECORD. The test below is the directed proof.

#[test]
fn test_tag_record_anyval_round_trip() {
    // Stage 6a directed test: put a typed sealed record into an AnyVal binding, read fields back,
    // compare equality (TAG_RECORD == TAG_RECORD, TAG_RECORD == TAG_OBJECT same-shape), and
    // serialize to string. Proves TAG_RECORD boxing + all consumer arms are correct.
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
type P = { "x": Int32, "name": String }
val p: P = { "x": 7, "name": "ada" }
val j: AnyVal = p
print("${j["x"]}")
print("${j["name"]}")
print(toString(j))
val p2: P = { "x": 7, "name": "ada" }
val j2: AnyVal = p2
print("${j == j2}")
val plain = { "x": 7, "name": "ada" }
print("${j == plain}")
print("${plain == j}")
"#);
    assert_eq!(out, vec!["7", "ada", r#"{"x": 7, "name": "ada"}"#, "true", "true", "true"]);
}

#[test]
fn test_sealed_to_json_roundtrip_prints() {
    // (c) A sealed value flowing into an AnyVal slot materializes a boxed object that prints/serializes
    // correctly (sealed → AnyVal boundary).
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
type Pair = { "lo": Int32, "hi": Int32 }
val p: Pair = { "lo": 7, "hi": 42 }
val j: AnyVal = p
print(toString(j))
print("${j["lo"]} ${j["hi"]}")
"#);
    assert_eq!(out, vec![r#"{"lo": 7, "hi": 42}"#, "7 42"]);
}

#[test]
fn test_sealed_regression_string_field_stays_boxed() {
    // (f) RUN-EQUIVALENCE: a named record with a String field is now a SEALED record (Stage 2 —
    // String is an eligible heap field), so it uses the packed-struct layout with a pointer slot
    // for `name`. Its observable behaviour (field read, equality, toString) is IDENTICAL to the
    // former boxed path. An anonymous all-scalar literal (unsealed) still stays boxed (never
    // struct-laid-out). The test name is retained for history; the assertions are unchanged.
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
type Named = { "id": Int32, "name": String }
val n: Named = { "id": 1, "name": "ada" }
print("${n["id"]} ${n["name"]}")
val nn: Named = { "id": 1, "name": "ada" }
print("${n == nn}")
// An anonymous all-scalar literal: unsealed, stays boxed; field read + extra all still work.
val anon = { "p": 3, "q": 4, "r": 5 }
print("${anon["p"] + anon["q"] + anon["r"]}")
print(toString(n))
"#);
    assert_eq!(out, vec!["1 ada", "true", "12", r#"{"id": 1, "name": "ada"}"#]);
}

#[test]
fn test_sealed_spread_into_object_materializes() {
    // REGRESSION (boundary bug, found finishing Stage 1): spreading a sealed scalar record into a
    // boxed object literal must MATERIALIZE it first — the packed struct is NOT a LinObject, so
    // passing it raw to the spread/merge runtime walked it as object entries (null-ptr deref). The
    // spread source is converted to a boxed view (design §3.5 / §5 Stage 1).
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
type P = { "x": Int32, "y": Int32 }
val p: P = { "x": 1, "y": 2 }
val q = { ...p, "z": 3 }
print(toString(q))
val p2: P = { ...p }
print("${p2["x"]} ${p2["y"]}")
"#);
    assert_eq!(out, vec![r#"{"x": 1, "y": 2, "z": 3}"#, "1 2"]);
}

#[test]
fn test_sealed_as_array_element_and_object_field_value() {
    // REGRESSION (boundary bug, found finishing Stage 1): a sealed scalar record used as an ARRAY
    // ELEMENT or as a FIELD VALUE in a boxed object literal must be materialized to a boxed
    // LinObject (arrays of sealed records are Stage 3; a sealed field value is not a LinObject).
    // Storing the packed struct raw under TAG_OBJECT made later serialize/release mis-walk it.
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
type P = { "x": Int32, "y": Int32 }
val p: P = { "x": 1, "y": 2 }
val arr = [p, p, p]
print(toString(arr))
val wrap: AnyVal = { "pt": p, "n": 9 }
print(toString(wrap))
"#);
    assert_eq!(
        out,
        vec![
            r#"[{"x": 1, "y": 2}, {"x": 1, "y": 2}, {"x": 1, "y": 2}]"#,
            // Phase 2: open (AnyVal) objects use LinMap (hash-ordered → alphabetical).
            r#"{"pt": {"x": 1, "y": 2}, "n": 9}"#
        ]
    );
}

#[test]
fn test_sealed_var_reassign_releases_old() {
    // A `var` of sealed type reassigned multiple times: each old sealed struct must be released
    // via the sealed release path (not lin_object_release). ASan-gated in CI; functional here.
    let out = run(r#"
import { print } from "std/io"
type P = { "x": Int32, "y": Int32 }
var v: P = { "x": 0, "y": 0 }
v = { "x": 1, "y": 1 }
v = { "x": 2, "y": 3 }
print("${v["x"]} ${v["y"]}")
"#);
    assert_eq!(out, vec!["2 3"]);
}

#[test]
fn test_sealed_stack_tco_loop_high_n_no_overflow() {
    // The records.lin shape at a HIGH iteration count: a TCO loop that builds a FRESH all-scalar
    // sealed State each iteration and tail-recurses. The fresh State is stack-allocated in a REUSED
    // entry-block alloca, so 5,000,000 iterations must NOT grow the stack (a per-iteration alloca
    // would overflow). Correctness: the same bounded LCG-style mix as the benchmark, deterministic.
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
type State = { "a": Int64, "b": Int64, "c": Int64 }
val MOD = 2147483647i64
val step = (i: Int64, s: State): State =>
  return if i == 0i64 then
    s
  else
    val a = (s["a"] * 7i64 + s["c"] + 1i64) - (s["a"] * 7i64 + s["c"] + 1i64) / MOD * MOD
    val b = (s["b"] + s["a"] * 3i64) - (s["b"] + s["a"] * 3i64) / MOD * MOD
    val c = (s["c"] + s["b"] + 5i64) - (s["c"] + s["b"] + 5i64) / MOD * MOD
    step(i - 1i64, { "a": a, "b": b, "c": c })
val init: State = { "a": 1i64, "b": 2i64, "c": 3i64 }
val final = step(5000000i64, init)
val sum = final["a"] + final["b"] + final["c"]
print("${toString(sum - (sum / MOD) * MOD)}")
"#);
    // Deterministic (matches a reference run); the point is it RUNS at 5M iters with no stack growth.
    assert_eq!(out, vec!["839929631"]);
}

/// #881 (0a): a record literal in the base arm of a self-tail-recursive function returning a named
/// record is the returned allocation. It was boxed into the `Alias | { .. }` merge as a string-keyed
/// map and projected back out at the return (~750x slower than the same function without the tail call).
#[test]
fn test_tco_base_arm_record_literal_is_built_sealed() {
    let src = |body: &str| format!(r#"
import {{ print }} from "std/io"
import {{ toString }} from "std/string"
type P = {{ "x": Int64, "y": Int64 }}
{body}
val p = mk(3i64, 2)
print("${{toString(p["x"])}} ${{toString(p["y"])}}")
"#);
    let bodies = [
        r#"val mk = (k: Int64, d: Int32): P =>
  return if d > 0 then
    mk(k + 1i64, d - 1)
  else
    { "x": k, "y": k * 2i64 }"#,
        r#"val mk = (k: Int64, d: Int32): P =>
  return match d
    is 0 => { "x": k, "y": k * 2i64 }
    else => mk(k + 1i64, d - 1)"#,
        r#"val mk = (k: Int64, d: Int32): P =>
  return if d > 0 then
    mk(k + 1i64, d - 1)
  else
    val y = k * 2i64
    { "x": k, "y": y }"#,
    ];
    for body in bodies {
        let source = src(body);
        assert_eq!(run(&source), vec!["5 10"], "{body}");
        let mk = ir_function(&build_ir(&source), "mk");
        assert!(!mk.contains("@lin_map_"), "base-arm literal must not be built as a map:\n{mk}");
        assert!(!mk.contains("@lin_box_"), "base-arm literal must not be boxed:\n{mk}");
        assert_eq!(mk.matches("call ptr @lin_obj_alloc(").count(), 1, "one sealed allocation:\n{mk}");
    }
    // A self call that is not in tail position is typed by the record, so its merge with a literal
    // was never a union: no box or map there either.
    let source = src(r#"val mk = (k: Int64, d: Int32): P =>
  val q = if d > 0 then mk(k, d - 1) else { "x": k + 4i64, "y": 10i64 }
  return { "x": q["x"] + 0i64, "y": q["y"] }"#);
    assert_eq!(run(&source), vec!["7 10"]);
    let mk = ir_function(&build_ir(&source), "mk");
    assert!(!mk.contains("@lin_map_") && !mk.contains("@lin_box_"), "non-tail self call merge must stay a record:\n{mk}");
    // An arm that yields an existing record keeps its copy out of the loop-carried stack slot.
    assert_eq!(
        run(r#"
import { print } from "std/io"
import { toString } from "std/string"
type P = { "x": Int64, "y": Int64 }
val walk = (n: Int32, acc: P): P =>
  return if n == 0 then
    acc
  else if n == 100 then
    { "x": 0i64 - 1i64, "y": 0i64 }
  else
    walk(n - 1, { "x": acc["x"] + 1i64, "y": acc["y"] + acc["x"] })
val r = walk(5, { "x": 0i64, "y": 0i64 })
val s = walk(100, { "x": 7i64, "y": 7i64 })
print("${toString(r["x"])} ${toString(r["y"])} ${toString(s["x"])}")
"#),
        vec!["5 10 -1"]
    );
}

#[test]
fn test_sealed_stack_return_on_base_path_is_sound() {
    // The records.lin SUBTLETY: the SAME binding `s` is RETURNED on the base case but the
    // freshly-constructed intermediates are not. The base-case return materializes `s` and
    // re-projects a FRESH heap struct (so the param does not escape by pointer), while the
    // tail-call intermediates are stack-allocated. Returning on the base path must NOT be a
    // use-after-return. Run a few iterations and read the returned fields — they must be intact.
    let out = run(r#"
import { print } from "std/io"
type State = { "a": Int64, "b": Int64 }
val step = (i: Int64, s: State): State =>
  return if i == 0i64 then
    s
  else
    step(i - 1i64, { "a": s["a"] + 1i64, "b": s["b"] + s["a"] })
val r = step(5i64, { "a": 1i64, "b": 0i64 })
print("${r["a"]} ${r["b"]}")
"#);
    // a: 1 + 5 = 6; b accumulates a over 5 steps: 1+2+3+4+5 = 15.
    assert_eq!(out, vec!["6 15"]);
}

#[test]
fn test_sealed_array_to_json_tostring() {
    // A sealed array flowing to an AnyVal slot / toString MATERIALIZES a boxed Object[] (the fail-safe
    // boundary view) and serializes identically to a boxed array of objects.
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
type Point = { "x": Int32, "y": Int32 }
val pts: Point[] = [{ "x": 1, "y": 2 }, { "x": 3, "y": 4 }]
print(toString(pts))
val j: AnyVal = pts
print(toString(j))
"#);
    assert_eq!(
        out,
        vec![
            r#"[{"x": 1, "y": 2}, {"x": 3, "y": 4}]"#,
            r#"[{"x": 1, "y": 2}, {"x": 3, "y": 4}]"#,
        ]
    );
}

#[test]
fn test_nested_string_record_array_push_iter() {
    // REGRESSION (RAPTOR `Trip { stopTimes: StopTime[] }`): a packed record whose element has a
    // NESTED record-array field (`StopTime[]`) where the nested element carries a HEAP (String) field
    // — built via `push` of an AnyVal object literal, then iterated with the outer/inner `.for(...)`.
    // The push path projects the AnyVal object into the packed Trip layout; for the `stopTimes` array
    // field it must PROJECT the boxed `Object[]` into a packed `StopTime[]` buffer (not store the
    // boxed array verbatim). Storing it verbatim made the later materialize-on-read interpret the
    // boxed array's element pointers as inline packed bytes → a misaligned String deref crash
    // (string.rs `address must be a multiple of 0x4 but is 0x7`). Both the String-field and the
    // scalar-only nested element are exercised (the scalar push path was ALSO crashing on master).
    let out = run(r#"
import { print } from "std/io"
import { push } from "std/array"
import { for } from "std/iter"
type StopTime = { "stop": String, "arr": Int32, "dep": Int32 }
type Trip = { "id": Int32, "routeId": String, "stopTimes": StopTime[] }
val tripsByRoute: Trip[] = []
push(tripsByRoute, { "id": 1, "routeId": "R1", "stopTimes": [
  { "stop": "A", "arr": 0, "dep": 100 },
  { "stop": "B", "arr": 200, "dep": 250 },
  { "stop": "C", "arr": 400, "dep": 0 }
] })
push(tripsByRoute, { "id": 2, "routeId": "R2", "stopTimes": [
  { "stop": "A", "arr": 0, "dep": 500 },
  { "stop": "D", "arr": 700, "dep": 0 }
] })
var totalArr = 0
var totalDep = 0
var stopCount = 0
tripsByRoute.for((t) => t["stopTimes"].for((st) => totalArr = totalArr + st["arr"]))
tripsByRoute.for((t) => t["stopTimes"].for((st) => totalDep = totalDep + st["dep"]))
tripsByRoute.for((t) => t["stopTimes"].for((st) => stopCount = stopCount + 1))
print("arr=${totalArr} dep=${totalDep} stops=${stopCount}")
"#);
    // arr = 0+200+400+0+700 = 1300; dep = 100+250+0+500+0 = 850; stops = 5.
    assert_eq!(out, vec!["arr=1300 dep=850 stops=5"]);
}

// Regression: a SEALED-record array returned through a `[T[], Int32]` FixedArray TUPLE, then
// destructured and read with the fused field-get `arr[i]["field"]`. The tuple element type is a
// union/AnyVal slot, so the `T[]` was coerced into it via `compile_ir_coerce`. That coerce used to
// O(n)-MATERIALIZE the sealed array into a 0xFF dynamic-tagged `Object[]` (each element a boxed
// LinMap) — which (a) the typed fused field-get `arr[i].field` could not read (it only handled
// 0xFE/0xFD), so it SEGFAULTED, and (b) deep-copied every element into a LinMap and re-copied on
// each access (the RAPTOR `create()` PREP-phase memory blowup). Fix: box the sealed array pointer
// directly (keep-packed 0xFD/0xFE) into the union slot; generic consumers materialize-on-read via
// `lin_array_get_tagged`, and a coerce back to `T[]` is an O(1) keep-packed retain. `run()` asserts
// a clean exit, so this guards correct values AND RC balance (ASan-verified leak/UAF-free). Exercises
// BOTH the rebuild path (`.map()` source) and a heap field (`"n"`), plus the sibling scalar element.
// Kept UN-batched (RC-correctness isolation test).
#[test]
fn test_sealed_record_array_through_tuple_fused_field_get() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, range, for } from "std/iter"
type R = { "a": Int32, "n": { "x": Int32 } }
val mk = (): [R[], Int32] =>
  val arr: R[] = range(0, 5).map(i => { "a": i, "n": { "x": i * 10 } })
  return [arr, 7]
val main = () =>
  val [arr, z] = mk()
  var sum = 0
  range(0, 5).for(i => sum = sum + arr[i]["a"] + arr[i]["n"]["x"])
  print(toString(sum))
  print(toString(z))
main()
"#);
    // sum = Σ_{i=0..4} (i + i*10) = 11 * (0+1+2+3+4) = 110 ; z = 7.
    assert_eq!(out, vec!["110", "7"]);
}

#[test]
fn test_sealed_array_push_past_grow_boundary() {
    // Push enough scalar records to force several `lin_sealed_array_push_slot` realloc grows (cap
    // doubles from 4). Each grow reallocs the packed-scalar buffer; a tagged push would overflow it.
    let out = run(r#"
import { print } from "std/io"
import { push, length } from "std/array"
type Pt = { "x": Int32, "y": Int32 }
val pts: Pt[] = []
val build = (i: Int32): Int32 =>
  return if i == 50 then 0 else
    val _ = push(pts, { "x": i, "y": i * 10 })
    build(i + 1)
val _ = build(0)
print("${length(pts)} ${pts[0]["x"]} ${pts[49]["y"]} ${pts[25]["x"]}")
"#);
    // length 50; pts[0].x = 0; pts[49].y = 490; pts[25].x = 25.
    assert_eq!(out, vec!["50 0 490 25"]);
}

#[test]
fn test_nested_sealed_array_as_outer_array_element_read() {
    // REGRESSION: indexing into a `P[][]` (outer array whose elements are pointer-backed sealed
    // arrays) panicked the repr oracle with a `SealedArrayFieldGet(array packed)` disagreement.
    // The `Index` seed in `repr.rs` was missing the `sealed_array_elem(result_ty)` arm: when the
    // result of `nest[0]` is `P[]`, the dst temp folded to `Boxed(Opaque)` while the old gate
    // predicate read it `Packed(sealed array)` — a debug panic and a release UAF.
    // Fixed by seeding `Packed(PackedSealedArray)` when `result_ty` is a sealed array.
    let out = run(r#"
import { print } from "std/io"
import { push } from "std/array"
type P = { "x": Int32, "y": Int32 }
val main = () =>
  var arr: P[] = [{ "x": 1, "y": 2 }]
  push(arr, { "x": 9, "y": 9 })
  var nest: P[][] = []
  push(nest, arr)
  print("n=${nest[0][1]["x"]}")
main()
"#);
    assert_eq!(out, vec!["n=9"]);
}

#[test]
fn test_nested_sealed_array_outer_element_share_on_push() {
    // REGRESSION + share-on-push (D5): when a `P[]` is pushed into a `P[][]`, the outer slot holds
    // the SHARED pointer to the inner array. Mutations through the inner binding are visible through
    // the outer slot (D5 share-always for pointer-backed sealed arrays).
    let out = run(r#"
import { print } from "std/io"
import { push } from "std/array"
type P = { "x": Int32, "y": Int32 }
val main = () =>
  var arr: P[] = [{ "x": 1, "y": 2 }]
  push(arr, { "x": 3, "y": 4 })
  var nest: P[][] = []
  push(nest, arr)
  // arr and nest[0] share the same P[]; bind a local alias out of the outer slot
  val inner: P[] = nest[0]
  push(inner, { "x": 5, "y": 6 })
  // all three aliases see the push: arr, nest[0], and inner are the same array
  print("arr_len=${arr[2]["x"]}")
  print("nest_len=${nest[0][2]["x"]}")
  print("inner_len=${inner[2]["x"]}")
main()
"#);
    // All three aliases share the same backing P[]; the push through `inner` is visible to all.
    assert_eq!(out, vec!["arr_len=5", "nest_len=5", "inner_len=5"]);
}

#[test]
fn test_json_object_field_used_as_typed_map() {
    // Regression: a `{}` that is a FIELD of an AnyVal object literal is physically a `LinObject`, but
    // reading it back and using it where a `{ String: T }` map is expected (e.g. passing it to
    // `std/object.get`, or to a `{ String: Int32 }` parameter) used to call the map accessors
    // (`lin_map_get`/`_set`) on a `LinObject*` — `find_slot` probed its bytes as a hash table and
    // INFINITE-LOOPED on an absent key (and corrupted the heap on a present one). The fix: the
    // AnyVal/Object → Map coercion materializes a real `LinMap` (tag-dispatched: an already-map value
    // is retained as-is, an object is rebuilt), plus a defensive probe bound in `find_slot`.
    let src = r#"import { print } from "std/io"
import { get } from "std/object"
import { toString } from "std/string"

val mk = (): AnyVal => { "listeners": {  }, "n": 0 }

val readVia = (m: { String: Int32 }, k: String): Int32 =>
  return get(m, k, -1)

type Listeners = { String: Int32 }

val main = (): Null =>
  val b = mk()
  b["listeners"]["tick"] = 1
  // ADR-009: an `AnyVal` field is narrowed to the typed map (object → map materialize) first.
  val l = b["listeners"]
  match l
    is Listeners =>
      // present key via the typed-map parameter
      print("present=${toString(readVia(l, "tick"))}")
      // ABSENT key — this is the call that used to hang forever
      print("absent=${toString(readVia(l, "zzz"))}")
    else => print("not a map")

main()
"#;
    let out = run(src);
    assert_eq!(out, vec!["present=1".to_string(), "absent=-1".to_string()]);
}

#[test]
fn test_keeppacked_sumfield_cross_fn_cursor() {
    // KEEP-PACKED-THROUGH-RECORD-FIELDS (the interp-cursor optimization): a sum value stored into a
    // record FIELD is kept packed by-pointer (`TaggedVal(TAG_SUMNODE)` — no `lin_summat`/`lin_box_object`
    // materialize) and read back via a runtime-tag-dispatched unwrap. Mirrors the interp `{ node, pos }`
    // cursor: the record is BUILT in one function and the field READ in another (the keep-packed slot
    // crosses a function/return boundary). Result must equal the materialize path. ((3+4)*(10-6)) = 28.
    let src = format!(
        r#"{ST3_AST_PRELUDE}
type Cursor = {{ "node": Expr, "pos": Int32 }}
val mkCursor = (e: Expr, p: Int32): Cursor => {{ "node": e, "pos": p }}
val readNode = (c: Cursor): Int32 => eval(c["node"])
val main = () =>
  val tree: Expr = {{
    "kind": "op", "op": 2,
    "left": {{ "kind": "op", "op": 0, "left": {{ "kind": "num", "value": 3 }}, "right": {{ "kind": "num", "value": 4 }} }},
    "right": {{ "kind": "op", "op": 1, "left": {{ "kind": "num", "value": 10 }}, "right": {{ "kind": "num", "value": 6 }} }}
  }}
  val cur = mkCursor(tree, 7)
  return print(readNode(cur).toString())
main()
"#
    );
    let out = run(&src);
    assert_eq!(out, vec!["28"]);
}

#[test]
fn test_keeppacked_sumfield_tostring_field_materializes() {
    // SAFETY (keep-packed boundary correctness): a kept-packed sum FIELD fed to a genuinely-dynamic
    // consumer (`toString`) must MATERIALIZE the real tree. The kept-packed `TAG_SUMNODE` that escapes
    // the field into the type-erased `toString` boundary is materialized by the runtime walker
    // (`lin_tagged_to_string` via the per-type materializer fn-ptr in the SumNode descriptor) — NOT
    // printed as `[object]` / a raw SumNode pointer.
    let src = format!(
        r#"{ST3_AST_PRELUDE}
type Cursor = {{ "node": Expr, "pos": Int32 }}
val main = () =>
  val tree: Expr = {{ "kind": "op", "op": 0, "left": {{ "kind": "num", "value": 3 }}, "right": {{ "kind": "num", "value": 4 }} }}
  val cur: Cursor = {{ "node": tree, "pos": 7 }}
  return print(cur["node"].toString())
main()
"#
    );
    let out = run(&src);
    // Phase 2: open objects (BinOp has Expr union fields → unsealed → LinMap → alphabetical keys).
    assert_eq!(
        out,
        vec![r#"{"kind": "op", "op": 0, "left": {"kind": "num", "value": 3}, "right": {"kind": "num", "value": 4}}"#]
    );
}

// Stage 6a directed test: TAG_RECORD (sealed struct by pointer in a dynamic TaggedVal slot).
// Exercises the new TAG_RECORD boxing: field read, equality (record ↔ record, record ↔ AnyVal
// object literal), toString, and fromJson round-trip. Proves the repr is correct end-to-end.
#[test]
fn test_tag_record_directed() {
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
import { fromJson } from "std/json"
type P = { "x": Int32, "y": Int32 }
val p: P = { "x": 10, "y": 20 }
// Widen sealed record to AnyVal (TAG_RECORD O(1) wrap)
val j: AnyVal = p
// Field read through the AnyVal alias
print(toString(j["x"]))
print(toString(j["y"]))
// Equality: TAG_RECORD vs identical TAG_OBJECT literal
val lit: AnyVal = { "x": 10, "y": 20 }
print(if j == lit then "eq_object" else "ne_object")
// Equality: TAG_RECORD vs itself
print(if j == j then "eq_self" else "ne_self")
// toString
print(toString(j))
// fromJson round-trip: decode the TAG_RECORD box back into a typed P
val decoded = fromJson(P, j)
print(if decoded is P then "fromJson_ok" else "fromJson_fail")
"#);
    // Field reads return the original values.
    // Equality: j == lit (same shape/values, order-independent) = true; j == j = true.
    // toString: object form (key order may vary, but both keys present).
    // fromJson successfully decodes the TAG_RECORD box as P.
    assert_eq!(out[0], "10");
    assert_eq!(out[1], "20");
    assert_eq!(out[2], "eq_object");
    assert_eq!(out[3], "eq_self");
    // toString is an object literal — just check it contains both keys+values.
    assert!(out[4].contains("\"x\"") && out[4].contains("10"), "toString(j) missing x: {}", out[4]);
    assert!(out[4].contains("\"y\"") && out[4].contains("20"), "toString(j) missing y: {}", out[4]);
    assert_eq!(out[5], "fromJson_ok");
}

// D3b: boxed wide source stored as a narrower-typed map value → extras dropped, mutation severed.
#[test]
fn test_d3b_map_value_anon_slot_projects() {
    let out = run(r#"import { print } from "std/io"
val main = () =>
  val jx: AnyVal = 0
  val wide = { "type": "orig", "extra": 99, "blob": jx }
  var m: { String: { "type": String } } = {}
  m["key"] = wide
  wide["type"] = "changed"
  print("val=${m["key"]["type"]} extras_dropped=${m["key"]["extra"] ?? "null"}")
main()
"#);
    // D3b: projection severs sharing (val stays "orig") and drops "extra" field.
    assert_eq!(out, vec!["val=orig extras_dropped=null"]);
}

// D3b: return type annotation — wide body type narrowed at return boundary → projection copy.
#[test]
fn test_d3b_return_type_anon_slot_projects() {
    let out = run(r#"import { print } from "std/io"
val narrow = (w: { "type": String, "extra": Int32 }) : { "type": String } =>
  return w
val main = () =>
  val wide = { "type": "orig", "extra": 42 }
  val r = narrow(wide)
  wide["type"] = "changed"
  print("ret=${r["type"]} extra=${r["extra"] ?? "null"}")
main()
"#);
    // D3b: return type annotation projects a fresh copy — mutation of wide is severed,
    // extra field is dropped from the returned object.
    assert_eq!(out, vec!["ret=orig extra=null"]);
}

// ── Stage 6a Leg-3: lin_parse_json(object) → TAG_RECORD ─────────────────────

#[test]
fn test_stage6a_leg3_fromjson_builds_tag_record() {
    // Verify that readJson over an object payload produces a TAG_RECORD (sealed struct),
    // not a TAG_OBJECT (LinObject). Field reads, string interpolation, structural equality
    // with a code-constructed record, nested objects, and array-of-objects all exercise the
    // new descriptor-driven sealed-struct path.
    let tmp = std::env::temp_dir()
        .join(format!("lin_ctest_stage6a_leg3_{}.json", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let path = tmp.display().to_string();
    fs::write(&tmp, r#"{"x":1,"name":"a"}"#).unwrap();

    let out = run(&format!(r#"import {{ print }} from "std/io"
import {{ readJson }} from "std/fs"

val j1 = readJson("{path}")
// field reads
print("${{j1["x"]}}")
print("${{j1["name"]}}")
// structural equality with a code-constructed record (§5.8)
val rec = {{ "x": 1, "name": "a" }}
print("${{j1 == rec}}")
"#));
    let _ = fs::remove_file(&tmp);
    assert_eq!(out, vec!["1", "a", "true"]);
}

#[test]
fn test_stage6a_leg3_fromjson_nested_object() {
    // Nested object: j["p"]["q"] traversal.
    let tmp = std::env::temp_dir()
        .join(format!("lin_ctest_stage6a_leg3_nested_{}.json", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let path = tmp.display().to_string();
    fs::write(&tmp, r#"{"p":{"q":2}}"#).unwrap();

    let out = run(&format!(r#"import {{ print }} from "std/io"
import {{ readJson }} from "std/fs"

val j2 = readJson("{path}")
print("${{j2["p"]["q"]}}")
"#));
    let _ = fs::remove_file(&tmp);
    assert_eq!(out, vec!["2"]);
}

#[test]
fn test_stage6a_leg3_fromjson_array_of_objects() {
    // Array of objects: j[0]["v"] and j[1]["v"].
    let tmp = std::env::temp_dir()
        .join(format!("lin_ctest_stage6a_leg3_arr_{}.json", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let path = tmp.display().to_string();
    fs::write(&tmp, r#"[{"v":10},{"v":20}]"#).unwrap();

    let out = run(&format!(r#"import {{ print }} from "std/io"
import {{ readJson }} from "std/fs"

val j3 = readJson("{path}")
print("${{j3[0]["v"]}}")
print("${{j3[1]["v"]}}")
"#));
    let _ = fs::remove_file(&tmp);
    assert_eq!(out, vec!["10", "20"]);
}

// ── Regression: named-record `toBe` (sealed-record materialize-to-map alignment) ───────────────
//
// `toBe` deep-compares values by materializing sealed records into maps. Before the fix, named
// records whose fields included UInt8/UInt16/UInt32 (mapped to NKIND_INT64 → 8-byte read) would
// misalign reads for fields at 4-aligned offsets (e.g. the second UInt32 after a String field is
// at struct-offset 36, which is 4-aligned but not 8-aligned). This caused a misaligned-pointer
// panic at `lin_runtime::sealed::materialize_named_payload_to_map`. Fixed by adding distinct
// NKIND_UINT32/UINT16/UINT8 codes that use the correct 4/2/1-byte slot sizes.

#[test]
fn test_named_record_tobe_with_uint32_fields() {
    // { "a": String, "b": UInt32, "c": UInt32 } — "c" is at offset 36 (4-aligned, not 8-aligned).
    // The second UInt32 used to be read as i64 (8 bytes) → misaligned panic.
    let fixture = write_test_fixture(r#"import { expect, toBe, test, suite, run } from "std/test"
type R = { "a": String, "b": UInt32, "c": UInt32 }
val s = suite("sealed-tobe", [
  test("named record toBe passes (basic)", () =>
    val x: R = { "a": "A", "b": 9, "c": 5 }
    return [ expect(x).toBe(x) ]
  )
])
run(s)
"#);
    let (success, lines) = run_test_json(&fixture, &[]);
    let _ = fs::remove_file(&fixture);
    let records: Vec<serde_json::Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("invalid JSON: {l}: {e}")))
        .collect();
    assert!(success, "named-record toBe must not panic; records:\n{records:?}");
    let pass = records.iter().any(|r| r["event"] == "test" && r["status"] == "pass");
    assert!(pass, "expected a passing test record; got:\n{records:?}");
}

#[test]
fn test_named_record_tobe_with_uint16_field() {
    // { "a": String, "u16": UInt16, "b": UInt32 } — UInt16 at offset 32, UInt32 at offset 36
    // (4-aligned). Both must be read at their natural slot widths (2 and 4 bytes respectively).
    let fixture = write_test_fixture(r#"import { expect, toBe, test, suite, run } from "std/test"
type R2 = { "a": String, "u16": UInt16, "b": UInt32 }
val s = suite("sealed-tobe-u16", [
  test("named record with UInt16 field", () =>
    val x: R2 = { "a": "hello", "u16": 42, "b": 100 }
    return [ expect(x).toBe(x) ]
  )
])
run(s)
"#);
    let (success, lines) = run_test_json(&fixture, &[]);
    let _ = fs::remove_file(&fixture);
    let records: Vec<serde_json::Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("invalid JSON: {l}: {e}")))
        .collect();
    assert!(success, "UInt16-field named-record toBe must not panic; records:\n{records:?}");
    let pass = records.iter().any(|r| r["event"] == "test" && r["status"] == "pass");
    assert!(pass, "expected a passing test record; got:\n{records:?}");
}

#[test]
fn test_named_record_tobe_nested() {
    // { "outer": String, "svc": { "x": UInt32 } } — nested named record inside a named record.
    let fixture = write_test_fixture(r#"import { expect, toBe, test, suite, run } from "std/test"
type Inner = { "x": UInt32 }
type Outer = { "outer": String, "svc": Inner }
val s = suite("sealed-tobe-nested", [
  test("nested named record toBe", () =>
    val x: Outer = { "outer": "hello", "svc": { "x": 7 } }
    return [ expect(x).toBe(x) ]
  )
])
run(s)
"#);
    let (success, lines) = run_test_json(&fixture, &[]);
    let _ = fs::remove_file(&fixture);
    let records: Vec<serde_json::Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("invalid JSON: {l}: {e}")))
        .collect();
    assert!(success, "nested named-record toBe must not panic; records:\n{records:?}");
    let pass = records.iter().any(|r| r["event"] == "test" && r["status"] == "pass");
    assert!(pass, "expected a passing test record; got:\n{records:?}");
}

// ADR-012 amendment: when the call settles a generic param to a map, an empty `{}` adopts it, so a
// genuinely incompatible SIBLING is what gets reported — a record (records are never maps,
// PERFORMANCE.md § Records are never string-keyed maps) or an `AnyVal` (no implicit `AnyVal → { String: T }` coercion, spec §5.1.1) — rather
// than a misleading "add a type annotation" at the annotated `{}`.
#[test]
fn test_empty_object_arg_reports_real_sibling_mismatch() {
    let err = run_expect_err(r#"import { print } from "std/io"
val f = <T>(a: T, b: T, g: (T) => Boolean): Boolean => g(b)
val rec = { "k": 1 }
print(f({}, rec, (x: { String: Int32 }) => true))
"#);
    assert!(err.contains("Argument 2 has type"), "expected the sibling mismatch, got: {err}");
    assert!(!err.contains("cannot infer the value type"), "got: {err}");
    let err = run_expect_err(r#"import { print } from "std/io"
val f = <T>(a: T, b: T, g: (T) => Boolean): Boolean => g(b)
val j: AnyVal = { "k": 1 }
print(f({}, j, (x: { String: Int32 }) => true))
"#);
    assert!(err.contains("Argument 2 has type AnyVal"), "expected the sibling mismatch, got: {err}");
    assert!(!err.contains("cannot infer the value type"), "got: {err}");
}

// ADR-012 amendment: a type parameter resolved to a UNION (`U = { String: Int32 } | Null`) still
// gives an empty `{}` seed its map arm.
#[test]
fn test_empty_object_seed_into_nullable_map_accumulator() {
    let output = run(r#"import { print } from "std/io"
import { reduce } from "std/iter"
val m = ["a", "b"].reduce({}, (acc: { String: Int32 } | Null, w) =>
  if acc == null then null else
    acc[w] = 1
    acc
)
print(m)
"#);
    assert_eq!(output, vec![r#"{"a": 1, "b": 1}"#]);
}

/// Bug C: a tail-recursive function returning an owned array PARAM on one branch and an OBJECT on
/// another used to corrupt its output. Both branches must now return correct values.
#[test]
fn test_tco_mixed_array_object_return_regression() {
    let output = run(r#"import { print } from "std/io"
import { push, length } from "std/array"
import { toString } from "std/string"
val f = (acc: String[], n: Int32, bare: Boolean): AnyVal =>
  return if bare then acc
  else if n <= 0 then { "rows": acc, "ok": true }
  else
    push(acc, "r${n}")
    f(acc, n - 1, bare)
val a: String[] = []
val obj = f(a, 3, false)
val rows: String[] = obj["rows"]
val b: String[] = ["x", "y"]
val barr: String[] = f(b, 0, true)
print(toString(length(rows)))
print(rows[0])
print(toString(length(barr)))
"#);
    assert_eq!(output, vec!["3", "r3", "2"]);
}

/// Array spread: spreading a non-array is a type error.
#[test]
fn test_array_spread_non_array_type_error() {
    let (ok, msg) = check_source(r#"import { print } from "std/io"
val x = 5
val y = [...x]
"#);
    assert!(!ok, "expected type error but check passed");
    assert!(msg.contains("spread element must be an array"), "expected spread error, got: {msg}");
}

#[test]
fn test_map_spread_nullable_sealed_record() {
    // Issue #31: spreading a `P | Null` (sealed named record) into a map must materialize the
    // packed struct (not read it as a LinMap) and treat null as a no-op.
    let output = run_rc_strict(r#"import { print } from "std/io"
type P = { "x": Int32, "y": Int32 }
val p: P = { "x": 1, "y": 2 }
val pn: P | Null = p
val nn: P | Null = null
val k = "a"
print({ ...pn, [k]: 9 })
print({ ...nn, [k]: 9 })
val viaIf: { String: Int32 } = { ...(if true then p else null), "b": 9 }
print(viaIf)
val viaIfNull: { String: Int32 } = { ...(if false then p else null), "b": 9 }
print(viaIfNull)
"#);
    assert_eq!(
        output,
        vec![
            r#"{"x": 1, "y": 2, "a": 9}"#,
            r#"{"a": 9}"#,
            r#"{"x": 1, "y": 2, "b": 9}"#,
            r#"{"b": 9}"#,
        ]
    );
}

#[test]
fn test_array_of_nullable_records() {
    // Issue #64: `[tn, nn]` stored garbage and crashed at exit (recursive AND plain records).
    let output = run_rc_strict(r#"import { print } from "std/io"
type Tree = { "v": Int32, "l": Tree | Null }
type P = { "v": Int32, "s": String }
val l3: Tree = { "v": 3, "l": null }
val t1: Tree = { "v": 1, "l": { "v": 2, "l": l3 } }
val tn: Tree | Null = t1
val nn: Tree | Null = null
val a = [tn, nn, tn]
print(a)
print(a[2])
val p: P = { "v": 7, "s": "x" }
val pn: P | Null = p
val pnn: P | Null = null
print([pn, pnn])
"#);
    assert_eq!(
        output,
        vec![
            r#"[{"v": 1, "l": {"v": 2, "l": {"v": 3, "l": null}}}, null, {"v": 1, "l": {"v": 2, "l": {"v": 3, "l": null}}}]"#,
            r#"{"v": 1, "l": {"v": 2, "l": {"v": 3, "l": null}}}"#,
            r#"[{"v": 7, "s": "x"}, null]"#,
        ]
    );
}

#[test]
fn test_nullable_record_field_chain_read() {
    // `obj["level1"]["level2"]` over a sealed record whose field is `R | Null` (raw slot pointer).
    let output = run_rc_strict(r#"import { print } from "std/io"
type MyType = { "level1": { "level2": String } | Null }
val obj1: MyType = { "level1": { "level2": "str" } }
val obj2: MyType = { }
print(obj1)
print(obj1["level1"]["level2"])
print(obj2["level1"]["level2"])
"#);
    assert_eq!(output, vec![r#"{"level1": {"level2": "str"}}"#, "str", "null"]);
}

#[test]
fn test_nullable_record_width_subtyping_reprojects_layout() {
    // `{v,s} | Null` into `{s} | Null` (binding and call arg): field offsets differ, so the raw
    // pointer must be re-projected, not reinterpreted.
    let output = run_rc_strict(r#"import { print } from "std/io"
type P = { "v": Int32, "s": String }
type Q = { "s": String }
val p: P = { "v": 1, "s": "q" }
val pn: P | Null = p
val take = (q: Q | Null): String => if q == null then "none" else q["s"]
print(take(pn))
print(take(null))
val qn: Q | Null = pn
print(qn)
print(qn["s"])
"#);
    assert_eq!(output, vec!["q", "none", r#"{"s": "q"}"#, "q"]);
}

#[test]
fn test_computed_key_reduce_string_frequency() {
    // `{ ...acc, [id]: … }` in a reduce callback with a `{ String: Int32 }` seed.
    let output = run(r#"import { print } from "std/io"
import { reduce } from "std/iter"
val ids = ["a", "b", "b"]
val empty: { String: Int32 } = {}
val freq = ids.reduce(empty, (acc, id) => { ...acc, [id]: (acc[id] ?? 0) + 1 })
print(freq)
"#);
    assert_eq!(output, vec![r#"{"a": 1, "b": 2}"#]);
}

#[test]
fn test_computed_key_rejects_float_key() {
    let err = run_expect_err(r#"val f = 1.5
val m = { [f]: 1 }
"#);
    assert!(err.contains("computed object key must be a String or an integer type"), "got: {err}");
    assert!(err.contains("Float"), "got: {err}");
}

#[test]
fn test_computed_key_rejects_bool_key() {
    let err = run_expect_err(r#"val b = true
val m = { [b]: 1 }
"#);
    assert!(err.contains("computed object key must be a String or an integer type"), "got: {err}");
}

#[test]
fn test_computed_key_rejects_mixed_string_and_int_keys() {
    let err = run_expect_err(r#"val k: Int32 = 1
val m = { [k]: 1, "a": 2 }
"#);
    assert!(err.contains("mixed key types"), "got: {err}");
}

#[test]
fn test_computed_key_checked_against_map_key_type() {
    // A String computed key into an annotated `{ Int32: V }` (and vice versa) is a type error.
    let err = run_expect_err(r#"val k = "x"
val m: { Int32: Int32 } = { [k]: 1 }
"#);
    assert!(err.contains("Expected type Int32, got String"), "got: {err}");
    let err = run_expect_err(r#"val k: Int32 = 2
val m: { String: Int32 } = { [k]: 1 }
"#);
    assert!(err.contains("Expected type String, got Int32"), "got: {err}");
    let err = run_expect_err(r#"val m: { Int32: Int32 } = { "a": 1 }
"#);
    assert!(err.contains("integer-keyed map"), "got: {err}");
}

#[test]
fn test_computed_key_against_record_type_is_error() {
    // A computed key can never satisfy a fixed record type — reported, not silently dropped.
    let err = run_expect_err(r#"type P = { "x": Int32 }
val k = "x"
val p: P = { [k]: 1 }
"#);
    assert!(err.contains("computed key `[expr]:` builds a map"), "got: {err}");
    let err = run_expect_err(r#"val k = "x"
val p: { "x": Int32, "y": Int32 } = { [k]: 1, "y": 2 }
"#);
    assert!(err.contains("computed key `[expr]:` builds a map"), "got: {err}");
}

#[test]
fn test_computed_key_unsigned_keys_zero_extend() {
    // Unsigned map keys are widened to the runtime's i64 key slot by ZERO-extension in every
    // path (computed-key insert, `m[k] = v`, `m[k]`, `keys`) — a `UInt8` 200 was `-56`.
    // Also covers printing a dense (`UInt*`-keyed) map, which used to read keys as strings.
    let output = run(r#"import { print } from "std/io"
import { keys } from "std/object"
val b: UInt8 = 200
print({ [b]: "x" })
val u: { UInt8: String } = {}
u[b] = "set"
print(u[b])
print(u[200])
print(u.keys())
val w: UInt32 = 4000000000
val wm = { [w]: 1 }
print(wm[w])
print(wm)
val small: { UInt8: Int32 } = {}
small[5] = 7
print(small)
"#);
    assert_eq!(output, vec![
        r#"{"200": "x"}"#, "set", "set", "[200]", "1", r#"{"4000000000": 1}"#, r#"{"5": 7}"#,
    ]);
}

#[test]
fn test_object_literal_entries_apply_in_source_order() {
    // Spec §3.3: fields, computed keys and spreads apply left-to-right; a later entry replaces
    // an earlier one and the key keeps its first position. Maps and records alike.
    let output = run(r#"import { print } from "std/io"
val m: { Int32: String } = { 3: "old" }
print({ 3: "new", ...m })
print({ ...m, 3: "new" })
val i: Int32 = 3
print({ [i]: 1, 3: 2 })
print({ 3: 2, [i]: 1 })
val o = { "a": 2, "b": 3 }
print({ "a": 1, ...o })
print({ ...o, "a": 1 })
val sk = "k"
print({ "z": 0, [sk]: 1, "a": 2 })
val sm: { String: Int32 } = { "k": 9 }
print({ [sk]: 1, ...sm })
"#);
    assert_eq!(output, vec![
        r#"{"3": "old"}"#,
        r#"{"3": "new"}"#,
        r#"{"3": 2}"#,
        r#"{"3": 1}"#,
        r#"{"a": 2, "b": 3}"#,
        r#"{"a": 1, "b": 3}"#,
        r#"{"z": 0, "k": 1, "a": 2}"#,
        r#"{"k": 9}"#,
    ]);
}

#[test]
fn test_computed_key_spread_key_kinds_must_agree() {
    // An AnyVal (string-keyed) spread can't be mixed with integer computed keys.
    let err = run_expect_err(r#"val j: AnyVal = { "a": 1 }
val i: Int32 = 4
val x = { ...j, [i]: 2 }
"#);
    assert!(err.contains("mixed key types"), "got: {err}");
    // …but with a String key it is fine.
    let output = run(r#"import { print } from "std/io"
val j: AnyVal = { "a": 1 }
val s = "b"
print({ ...j, [s]: 2 })
"#);
    assert_eq!(output, vec![r#"{"a": 1, "b": 2}"#]);
    // A key wider than the spread map's key type is rejected (was silently `{ Int32: V }`).
    let err = run_expect_err(r#"val a: { Int32: String } = { 1: "a" }
val k: Int64 = 5000000000
val x = { ...a, [k]: "big" }
"#);
    assert!(err.contains("does not fit this map's key type `Int32`"), "got: {err}");
    // Spreads of maps with different integer key types are rejected (was a runtime abort).
    let err = run_expect_err(r#"val a: { Int32: String } = { 1: "a" }
val b2: { Int64: String } = { 2: "b" }
val x = { ...a, ...b2 }
"#);
    assert!(err.contains("spread maps have different key types"), "got: {err}");
    // Mixed integer widths without a spread widen consistently (Int32 + Int64 → Int64)…
    let output = run(r#"import { print } from "std/io"
val p: Int32 = 1
val q: Int64 = 5000000000
val x = { [p]: "p", [q]: "q" }
val y: { Int64: String } = x
print(y[5000000000] ?? "none")
print(y[1] ?? "none")
"#);
    assert_eq!(output, vec!["q", "p"]);
    // …and widths with no common integer type are rejected.
    let err = run_expect_err(r#"val u: UInt64 = 1
val q: Int64 = 2
val z = { [u]: 1, [q]: 2 }
"#);
    assert!(err.contains("does not fit") || err.contains("no common integer key type"), "got: {err}");
}

#[test]
fn test_computed_key_unresolved_key_type_is_error() {
    // An unannotated key parameter used to default to `{ String: V }` and insert garbage.
    let err = run_expect_err(r#"import { print } from "std/io"
val f = (x) => { [x]: 1 }
"#);
    assert!(err.contains("cannot infer the type of this computed key"), "got: {err}");
    // A use types the parameter, and the body is checked with that type.
    assert_eq!(
        run("import { print } from \"std/io\"\nval f = (x) => { [x]: 1 }\nval n: Int32 = 5\nprint(f(n))\n"),
        vec!["{\"5\": 1}"]
    );
}

#[test]
fn test_map_literal_spread_value_types_are_sound() {
    // A spread of a UNION of records contributes every member's field types to V (it used to
    // contribute none, so `m["n"]` — a String — was read back as an Int32).
    let err = run_expect_err(r#"val c = true
val k = "x"
val m = { ...(if c then { "kind": "a", "n": "str" } else { "kind": "b", "z": false }), [k]: 1 }
val v: Int32 = m["n"] ?? 0
"#);
    assert!(err.contains("not assignable to `Int32`"), "got: {err}");
    // Through a variable the (anonymous) record union is open: V is AnyVal, never a wrong Int32.
    let err = run_expect_err(r#"val c = true
val p = if c then { "kind": "a", "n": "str" } else { "kind": "b", "z": false }
val k = "x"
val m = { ...p, [k]: 1 }
val s: Boolean = m
"#);
    // An un-annotated record union is a union of two packed records (not an open object), so the
    // merged value type is the precise union of every member's field types.
    assert!(err.contains("{ String: String | Boolean | Int32 }"), "got: {err}");
    let output = run(r#"import { print } from "std/io"
val c = true
val p = if c then { "kind": "a", "n": "str" } else { "kind": "b", "z": false }
val k = "x"
val m = { ...p, [k]: 1 }
print(m)
print(m["n"] ?? "none")
"#);
    assert_eq!(output, vec![r#"{"kind": "a", "n": "str", "x": 1}"#, "str"]);
    // A named-record spread joins its field types too.
    let err = run_expect_err(r#"type P = { "name": String, "age": Int32 }
val p: P = { "name": "bob", "age": 3 }
val k = "x"
val m = { ...p, [k]: 1 }
val n: Int32 = m["name"] ?? 0
"#);
    assert!(err.contains("not assignable to `Int32`"), "got: {err}");
    // A generic `T` spread has unknown fields: values widen to AnyVal (still runs).
    let output = run(r#"import { print } from "std/io"
val f = <T>(t: T, k: String) => { ...t, [k]: 1 }
print(f({ "a": "s" }, "x"))
"#);
    assert_eq!(output, vec![r#"{"a": "s", "x": 1}"#]);
}

#[test]
fn test_computed_key_reduce_unannotated_and_annotated_accumulator() {
    // An unannotated `{}`-seeded accumulator has the empty record type — its key kind is unknown,
    // so integer computed keys ask for an annotation (not a confusing "mixed key types").
    let err = run_expect_err(r#"import { reduce } from "std/iter"
val xs: Int32[] = [1, 2, 1]
val c = xs.reduce({}, (acc, w) => { ...acc, [w]: 1 })
"#);
    assert!(err.contains("empty record type `{}`") && err.contains("annotate"), "got: {err}");
    // An unresolved accumulator type is an annotation error too.
    let err = run_expect_err(r#"val f = (acc, w: Int32) => { ...acc, [w]: 1 }
"#);
    assert!(err.contains("cannot infer the type of this spread source"), "got: {err}");
    // Annotating the accumulator types the `{}` seed (seed-from-callback-annotation) and works.
    let output = run(r#"import { print } from "std/io"
import { reduce } from "std/iter"
val nums: Int32[] = [1, 2, 2, 3, 3, 3]
val freq = nums.reduce({}, (acc: { Int32: UInt8 }, id) => { ...acc, [id]: (acc[id] ?? 0) + 1 })
print(freq)
val words = ["a", "b", "a"]
val wc = words.reduce({}, (acc: { String: Int32 }, w) => { ...acc, [w]: (acc[w] ?? 0) + 1 })
print(wc)
"#);
    assert_eq!(output, vec![r#"{"1": 1, "2": 2, "3": 3}"#, r#"{"a": 2, "b": 1}"#]);
}

#[test]
fn test_nullable_map_spread_under_expected_map_type() {
    // A `{ K: V } | Null` spread source is a no-op when null (§3.3), also when the literal is
    // checked against an annotated map type (integer and string keyed).
    let output = run(r#"import { print } from "std/io"
val mm: { Int32: String } | Null = null
val m: { Int32: String } = { ...mm, 3: "x" }
print(m)
val sm: { String: Int32 } | Null = null
val s: { String: Int32 } = { ...sm, "b": 2 }
print(s)
val k = "c"
val s2: { String: Int32 } = { ...sm, [k]: 2 }
print(s2)
val full: { Int32: String } | Null = { 1: "one" }
val m2: { Int32: String } = { ...full, 3: "x" }
print(m2)
"#);
    assert_eq!(output, vec![r#"{"3": "x"}"#, r#"{"b": 2}"#, r#"{"c": 2}"#, r#"{"1": "one", "3": "x"}"#]);
}

#[test]
fn test_computed_key_against_open_record_uses_compat() {
    // A computed-key literal against `{}` (or an all-optional record) is no longer a hard
    // "computed key builds a map" error: it defers to inference + structural compatibility —
    // and a map is not assignable to a record type at all (same as passing a map variable).
    let err = run_expect_err(r#"val take = (o: {}) => o
val k = "x"
val r = take({ [k]: 1 })
"#);
    assert!(err.contains("{ String: Int32 }") && err.contains("{}") && !err.contains("builds a map"), "got: {err}");
    let err = run_expect_err(r#"val take = (o: {}) => o
val m: { String: Int32 } = { "a": 1 }
val r = take(m)
"#);
    assert!(err.contains("{ String: Int32 }") && err.contains("expected {}"), "got: {err}");
}

#[test]
fn test_computed_key_sealed_record_value_is_boxed() {
    // A sealed (packed) record stored under a computed key is materialized like a static field
    // value (was stored as raw packed bytes → crash on read/print).
    let output = run(r#"import { print } from "std/io"
type P = { "x": Int32, "y": Int32 }
val p: P = { "x": 1, "y": 2 }
val k = "a"
val m = { [k]: p }
print(m)
val q = m["a"]
if q != null then print(q["y"])
"#);
    assert_eq!(output, vec![r#"{"a": {"x": 1, "y": 2}}"#, "2"]);
}

#[test]
fn test_record_spreads_under_expected_string_map() {
    // Under an annotated `{ String: V }`, a spread may be an inline record literal (checked
    // against the map itself), a record value or named record whose fields fit `V`, or a
    // nullable map — the same sources the unannotated form accepts (ADR-027).
    let output = run(r#"import { print } from "std/io"
val k = "b"
val s: { String: Int32 } = { ...{ "a": 1 }, [k]: 2 }
print(s)
type AC = { "a": Int32, "c": Int32 }
val rec: AC = { "a": 1, "c": 3 }
val s2: { String: Int32 } = { ...rec, [k]: 2 }
print(s2["c"] ?? 0)
type P = { "x": Int32, "y": Int32 }
val p: P = { "x": 1, "y": 2 }
val sp: { String: Int32 } = { ...p, [k]: 9 }
print(sp)
val mm: { Int32: String } | Null = null
val m: { Int32: String } = { ...mm, 3: "x" }
print(m)
"#);
    assert_eq!(output, vec![
        r#"{"a": 1, "b": 2}"#,
        "3",
        r#"{"x": 1, "y": 2, "b": 9}"#,
        r#"{"3": "x"}"#,
    ]);
    // A record whose fields don't fit V is still rejected.
    let err = run_expect_err(r#"type A = { "a": String }
val rec: A = { "a": "str" }
val k = "b"
val s: { String: Int32 } = { ...rec, [k]: 2 }
"#);
    assert!(err.contains("cannot spread"), "got: {err}");
}

#[test]
fn test_map_spread_values_are_never_silently_widened() {
    // Spread values are merged VERBATIM (no per-value conversion), so a source whose value
    // representation differs from V is rejected rather than read back as a wrong number
    // (`-1` as Int32 read as Int64 was 4294967295; fractional/negative floats were garbage).
    for (src, needle) in [
        // annotated: record field Int32 into Int64
        ("type A = { \"a\": Int32 }\nval rec: A = { \"a\": -1 }\nval k = \"b\"\nval s: { String: Int64 } = { ...rec, [k]: 2 }\n", "not exactly `Int64`"),
        // annotated: map Int32 into Int64
        ("val m: { String: Int32 } = { \"a\": -1 }\nval s: { String: Int64 } = { ...m, \"b\": 2 }\n", "not exactly `Int64`"),
        // annotated: Int32 into Float64
        ("val m: { String: Int32 } = { \"a\": -3 }\nval s: { String: Float64 } = { ...m, \"b\": -0.5 }\n", "not exactly `Float64`"),
        // unannotated: the join of the values widens past the spread's value type
        ("type A = { \"a\": Int32 }\nval rec: A = { \"a\": -1 }\nval k = \"b\"\nval i: Int64 = 5\nval s = { ...rec, [k]: i }\n", "copied without conversion"),
        ("val m: { String: Int32 } = { \"a\": -1 }\nval s = { ...m, \"b\": -2.5 }\n", "copied without conversion"),
    ] {
        let err = run_expect_err(src);
        assert!(err.contains(needle), "for:\n{src}\ngot: {err}");
    }
    // Exact representations still work, with negative and fractional values intact.
    let output = run(r#"import { print } from "std/io"
type AC = { "a": Int32, "c": Int32 }
val rec: AC = { "a": -1, "c": -7 }
val k = "b"
val s: { String: Int32 } = { ...rec, [k]: 2 }
print(s)
val m: { String: Float64 } = { "x": -1.5 }
val f: { String: Float64 } = { ...m, "y": 0.25 }
print((f["x"] ?? 0.0) + (f["y"] ?? 0.0))
val big: { String: Int64 } = { "n": -5000000000 }
val g = { ...big, [k]: -1 }
print(g)
"#);
    assert_eq!(output, vec![r#"{"a": -1, "c": -7, "b": 2}"#, "-1.25", r#"{"n": -5000000000, "b": -1}"#]);
}

#[test]
fn test_map_spread_source_gets_expected_type() {
    // A non-literal spread source (here an `if … else null`) is checked against the map type
    // first, so its object literal's values are stored as V (Float64), not Int32 bits.
    let output = run(r#"import { print } from "std/io"
val c = true
val s: { String: Float64 } = { ...(if c then { "a": -1 } else null), "b": 2.5 }
print((s["a"] ?? 0.0) + 0.25)
val n: { String: Float64 } = { ...(if !c then { "a": 1 } else null), "b": -2.5 }
print(n)
val u: { String: Float64 } | Null = if c then { "a": -3 } else null
print(u)
"#);
    assert_eq!(output, vec!["-0.75", r#"{"b": -2.5}"#, r#"{"a": -3.0}"#]);
}

#[test]
fn test_anonymous_record_spread_is_open() {
    // An anonymous (unsealed) record type may carry extra runtime fields via width subtyping,
    // and a spread copies them verbatim: it fits only `{ String: AnyVal }` (annotated) / makes V
    // AnyVal (inferred) — the extra String field was read back as an Int32.
    let err = run_expect_err(r#"val f = (r: { "a": Int32 }) =>
  val m: { String: Int32 } = { ...r, "b": 1 }
  return m
"#);
    assert!(err.contains("anonymous record type can carry extra fields"), "got: {err}");
    let output = run(r#"import { print } from "std/io"
val f = (r: { "a": Int32 }, k: String) => { ...r, [k]: 1 }
val m = f({ "a": 1, "s": "hello" }, "b")
print(m)
print(m["s"])
"#);
    assert_eq!(output, vec![r#"{"a": 1, "s": "hello", "b": 1}"#, "hello"]);
    // Named (sealed) records, object literals and map accumulators keep working.
    let output = run(r#"import { print } from "std/io"
import { reduce } from "std/iter"
type P = { "x": Int32, "y": Int32 }
val p: P = { "x": 1, "y": -2 }
val k = "b"
val sp: { String: Int32 } = { ...p, [k]: 9 }
print(sp)
val lit: { String: Int32 } = { ...{ "a": -1 }, [k]: 2 }
print(lit)
val nums: Int32[] = [1, 2, 2]
val freq = nums.reduce({}, (acc: { Int32: Int32 }, id) => { ...acc, [id]: (acc[id] ?? 0) + 1 })
print(freq)
"#);
    assert_eq!(output, vec![r#"{"x": 1, "y": -2, "b": 9}"#, r#"{"a": -1, "b": 2}"#, r#"{"1": 1, "2": 2}"#]);
}

#[test]
fn test_rest_destructuring_of_int_keyed_map() {
    // `lin_map_copy_except` over an int-keyed source copies keys by their decimal string
    // (it reinterpreted int key bits as string pointers).
    let output = run(r#"import { print } from "std/io"
val m: { Int32: String } = { 1: "one", 2: "two", 3: "three" }
val g = (o: AnyVal) =>
  val { "zzz": z, ...rest } = o
  print(rest)
g(m)
"#);
    assert_eq!(output, vec![r#"{"1": "one", "2": "two", "3": "three"}"#]);
}

#[test]
fn test_map_spreads_without_computed_keys_build_a_map() {
    // `{ ...a, ...b }` over typed maps is a map literal (key kinds checked), not a `{}` record.
    let output = run(r#"import { print } from "std/io"
val a: { Int32: String } = { 1: "a" }
val b: { Int32: String } = { 2: "b", 1: "z" }
val c = { ...a, ...b }
print(c[1] ?? "none")
print(c[2] ?? "none")
val s: { String: Int32 } = { "q": 1 }
val r = { "x": 1, ...s }
print(r["q"] ?? 0)
"#);
    assert_eq!(output, vec!["z", "b", "1"]);
}

#[test]
fn test_unsupported_object_keys_are_errors_not_dropped() {
    // Keys that are neither quoted strings, integer literals, nor `[expr]` used to be silently
    // dropped from the literal (yielding `{}`); they are now reported.
    let err = run_expect_err(r#"val c = { ["p", "q"]: 3 }
"#);
    assert!(err.contains("exactly one expression in brackets"), "got: {err}");
    let err = run_expect_err(r#"val k = "x"
val a = { "${k}y": 1 }
"#);
    assert!(err.contains("interpolated string cannot be an object key"), "got: {err}");
}

// Regression: `sealed_array_materialize_elem` had a two-way dispatch (0xFE vs else) that
// routed 0xFF dynamic arrays down the 0xFD pointer-backed path. A 0xFF slot is 16-byte
// LinArrayElem{tag, payload}; reading it as an 8-byte pointer produced address 0x14
// (TAG_MAP=20) → lin_rc_retain(0x14) → SIGSEGV. Fix: three-way dispatch adds a 0xFF
// branch that calls lin_array_get_tagged + sealed_project_from + lin_tagged_free_box.
// Also: lin_sealed_any_to_tagged had the same two-way dispatch; calling it on a 0xFF
// input (e.g. after filter round-trips a sealed-record array through a tagged store)
// crashed identically. Fix: add a 0xFF passthrough arm that retains and returns as-is.
// Kept UN-batched: RC/repr regression tests.
#[test]
fn test_sealed_array_0xff_materialize_elem_roundtrip() {
    // Build a sealed-record array, box it (which triggers sealed_any_to_tagged → 0xFF),
    // then iterate it with for — exercises sealed_array_materialize_elem 0xFF branch.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, filter } from "std/iter"
import { push, length } from "std/array"
type Pt = { "x": Int32, "y": Int32 }
val mkPt = (i: Int32): Pt => { "x": i, "y": i * 10 }
val run = (): Null =>
  val pts: Pt[] = [mkPt(1), mkPt(2), mkPt(3)]
  var sum = 0
  pts.for(p => sum = sum + p["x"])
  print(toString(sum))
  val big: Pt[] = pts.filter(p => p["y"] >= 20)
  print(toString(length(big)))
  print(toString(big[0]["y"]))
run()
"#);
    assert_eq!(out, vec!["6", "2", "20"]);
}

// Regression: packing a nested SEALED-RECORD field from a BOXED element faulted with
// "not supported" when a `map`-built array of records (each holding a nested sealed
// record) was stored into a `{ String: Outer[] }` map and fetched back through the
// generic seam (which strips the `sealed` bit, routing writes through the TAGGED sink).
// Root fix: `pack_named_payload_impl` now handles `NKIND_SEALED` by allocating a fresh
// nested sealed struct from TAG_MAP (materialized round-trip) or retaining a TAG_RECORD.
// Kept UN-batched: heap-layout regression test.
#[test]
fn test_nested_sealed_record_field_packed_from_boxed_element() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { map, range } from "std/iter"
import { push, length } from "std/array"
import { get } from "std/object"
type Inner = { "x": Int32, "y": Int32 }
type Outer = { "id": Int32, "inner": Inner }
val mkOuter = (i: Int32): Outer =>
  return { "id": i, "inner": { "x": i * 10, "y": i * 100 } }
val run = (): Null =>
  var byKey: { String: Outer[] } = {}
  byKey["k"] = []
  val items: Outer[] = range(0, 3).map(mkOuter)
  val stored = get(byKey, "k", [])
  push(stored, items[0])
  push(stored, items[1])
  push(stored, items[2])
  val got = get(byKey, "k", [])
  print("len=${toString(length(got))}")
  print(toString(got[0]["inner"]["x"]))
  print(toString(got[1]["inner"]["y"]))
  print(toString(got[2]["id"]))
run()
"#);
    assert_eq!(out, vec!["len=3", "0", "100", "2"]);
}

// ── Nullable array index: compile-time rejection ──────────────────────────────
//
// Indexing an Array or FixedArray with an index whose static type includes Null must be a
// compile-time type error. Previously the checker let it through and codegen produced an
// unchecked lin_unbox_int64 on a null TaggedVal → SEGFAULT at runtime.

#[test]
fn test_nullable_array_index_is_type_error() {
    // The canonical repro: map lookup returns `Int32 | Null`, then used as array index.
    let (ok, output) = check_source(
        r#"import { print } from "std/io"
val f = (xs: Int32[], m: { String: Int32 }, k: String) =>
  val j = m[k]
  return xs[j]
print(f([10, 20, 30], {}, "missing"))
"#,
    );
    assert!(
        !ok,
        "expected `lin check` to reject a nullable array index, but it passed:\n{}",
        output
    );
    assert!(
        output.contains("array index may be `Null`"),
        "expected the error to mention `array index may be `Null``, got:\n{}",
        output
    );
}

#[test]
fn test_nullable_array_index_narrowed_with_coalesce_ok() {
    // Narrowing the index with `?? 0` makes it `Int32` — must type-check and run.
    let output = run(
        r#"import { print } from "std/io"
val f = (xs: Int32[], m: { String: Int32 }, k: String): Int32 =>
  val j = m[k]
  return xs[j ?? 0]
print(f([10, 20, 30], {}, "missing"))
"#,
    );
    assert_eq!(output, vec!["10"]);
}

#[test]
fn test_nullable_array_index_narrowed_with_if_guard_ok() {
    // Guarding with `if j != null then arr[j]` narrows j to Int32 — must type-check and run.
    let output = run(
        r#"import { print } from "std/io"
val f = (xs: Int32[], m: { String: Int32 }, k: String): Int32 =>
  val j = m[k]
  return if j != null then xs[j] else 99
print(f([10, 20, 30], {}, "missing"))
print(f([10, 20, 30], { "x": 2 }, "x"))
"#,
    );
    assert_eq!(output, vec!["99", "30"]);
}

#[test]
fn test_sealed_seq_int_key_direct_load() {
    // Regression: `{ IntLitUnion: V }` records indexed by a runtime integer-literal-union
    // value must be a direct byte-offset GEP load, NOT a map-materialise + int_to_string + map_get.
    // This shape arises in RAPTOR's `service["days"][dow]` (ServiceDays = { DayOfWeek: Boolean }).
    let output = run(
        r#"import { print } from "std/io"
import { toString } from "std/string"

type Day = 0 | 1 | 2 | 3 | 4 | 5 | 6
type Schedule = { Day: Boolean }

val isOpen = (s: Schedule, d: Day): Boolean => s[d]

val sched: Schedule = { 0: false, 1: true, 2: true, 3: true, 4: true, 5: false, 6: false }
val d0: Day = 0
val d1: Day = 1
val d5: Day = 5
val d6: Day = 6
print(toString(isOpen(sched, d0)))
print(toString(isOpen(sched, d1)))
print(toString(isOpen(sched, d5)))
print(toString(isOpen(sched, d6)))
"#,
    );
    assert_eq!(output, vec!["false", "true", "false", "false"]);
}

#[test]
fn test_flat_nullable_mapset() {
    // A flat nullable call result stored into a map slot.
    let out = run(r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null => if i % 3 == 0 then null else i * 100000

val f = (n: Int32): { String: Int32 | Null } =>
  var m: { String: Int32 | Null } = {}
  m["a"] = pick(n)
  m["b"] = pick(n + 1)
  return m
print(toString(f(3)))
"##);
    assert_eq!(out, vec!["{\"a\": null, \"b\": 400000}"]);
}

#[test]
fn test_flat_nullable_objfield() {
    // A flat nullable call result stored in a record field.
    let out = run(r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null => if i % 3 == 0 then null else i * 100000

type R = { "a": Int32 | Null, "b": Int32 }
val f = (n: Int32): R => { "a": pick(n), "b": n }
val r = f(4)
val r2 = f(3)
print(toString(r["a"]))
print(toString(r2["a"]))
"##);
    assert_eq!(out, vec!["400000", "null"]);
}

#[test]
fn test_flat_nullable_objfield_ctl() {
    // The three-member-union control for the record field and closure capture cases.
    let out = run(r##"import { print } from "std/io"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null | String => if i % 3 == 0 then null else i * 100000
type R = { "a": Int32 | Null | String, "b": Int32 }
val f = (n: Int32): R => { "a": pick(n), "b": n }
val r = f(4)
val r2 = f(3)
print(toString(r["a"]))
print(toString(r2["a"]))
val g = (n: Int32): () => Int32 =>
  val x = pick(n)
  return () => if x is Int32 then x else -1
print(toString(g(4)()))
print(toString(g(3)()))
"##);
    assert_eq!(out, vec!["400000", "null", "400000", "-1"]);
}

#[test]
fn test_flat_nullable_pushel() {
    // A flat nullable call result pushed onto an array.
    let out = run(r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null => if i % 3 == 0 then null else i * 100000

val f = (n: Int32): Int32 =>
  var acc: (Int32 | Null)[] = []
  range(0, n).for(i => acc.push(pick(i)))
  return length(acc)
print(toString(f(10)))
"##);
    assert_eq!(out, vec!["10"]);
}

#[test]
fn test_flat_nullable_varassign() {
    // A flat nullable call result narrowed and assigned to a var.
    let out = run(r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null => if i % 3 == 0 then null else i * 100000

val f = (n: Int32): Int32 =>
  var best: Int32 | Null = null
  range(0, n).for(i =>
    val r = pick(i)
    if r is Int32 then best = r)
  return if best is Int32 then best else -1
print(toString(f(20000000)))
"##);
    assert_eq!(out, vec!["-1454859936"]);
}

#[test]
fn test_signed_narrow_int_record_field_keeps_sign() {
    // An `Int8`/`Int16` stored into a record field was ZERO-extended into the TAG_INT32 payload,
    // so -100 read back as 156 (and as 65436 for Int16).
    let output = run(r#"import { print } from "std/io"
val s: Int8 = -100
val w: Int16 = -100
val o = { "b": s, "c": w }
print(o)
print(o["b"])
val o64: { "b": Int64 } = { "b": s }
print(o64["b"])
"#);
    assert_eq!(output, vec![r#"{"b": -100, "c": -100}"#, "-100", "-100"]);
}

// ── Safe bracket access on typed maps: `m[k]` is `V | Null` for every key type (§6.1) ───────────

#[test]
fn test_map_index_is_nullable_for_every_key_type() {
    for key_ty in ["Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32", "UInt64"] {
        let src = format!(
            r#"import {{ print }} from "std/io"
val m: {{ {key_ty}: Int32 }} = {{ 1: 10, 2: 20 }}
val hit: {key_ty} = 1
val miss: {key_ty} = 3
print(m[miss])
print(m[hit])
print(m[miss] ?? -1)
print(m[miss] == null)
val x = m[hit]
if x != null then print(x + 1) else print("none")
val bytes: {{ {key_ty}: UInt8 }} = {{ 1: 0 }}
print(bytes[hit])
print(bytes[hit] == null)
print(bytes[miss] == null)
"#
        );
        let output = run(&src);
        assert_eq!(
            output,
            vec!["null", "10", "-1", "true", "11", "0", "false", "true"],
            "key type {key_ty}"
        );
        let err = run_expect_err(&format!(
            "val m: {{ {key_ty}: Int32 }} = {{ 1: 10 }}\nval k: {key_ty} = 1\nval v: Int32 = m[k]\n"
        ));
        assert!(err.contains("Int32 | Null"), "key type {key_ty}: {err}");
    }
    let output = run(r#"import { print } from "std/io"
val m: { String: Int32 } = { "a": 1 }
val k = "zz"
print(m[k])
print(m[k] ?? -1)
"#);
    assert_eq!(output, vec!["null", "-1"]);
    let err = run_expect_err("val m: { String: Int32 } = {}\nval k = \"a\"\nval v: Int32 = m[k]\n");
    assert!(err.contains("Int32 | Null"), "{err}");
}

#[test]
fn test_destructure_int_keyed_map_with_string_pattern_is_error() {
    let (ok, msg) = check_source("\
import { print } from \"std/io\"
val m: { Int32: String } = { 1: \"one\" }
val { \"zzz\": z, ...rest } = m
print(z)
");
    assert!(!ok);
    assert!(msg.contains("cannot destructure an integer-keyed map"), "got: {msg}");
}

#[test]
fn test_rest_only_destructure_of_int_keyed_map_is_allowed() {
    let source = "\
import { print } from \"std/io\"
val m: { Int32: String } = { 1: \"one\" }
val { ...copy } = m
print(\"${ copy[1] }\")
";
    assert_eq!(run(source), vec!["one"]);
}

#[test]
fn test_int_keyed_map_object_pattern_rejected_in_params_and_match_and_aliases() {
    let cases = [
        // function parameter
        "type M = { Int32: String }\nval f = ({ \"a\": a }: M) => a\n",
        // alias chain
        "type A = { Int32: String }\ntype B = A\nval m: B = { 1: \"one\" }\nval { \"a\": a } = m\n",
        // `| Null` union through an alias
        "type A = { Int32: String }\nval m: A | Null = { 1: \"one\" }\nval { \"a\": a } = m\n",
        // match arm
        "val m: { Int32: String } = { 1: \"one\" }\nval r = match m\n  is { \"a\": a } => a\n  else => \"none\"\n",
    ];
    for src in cases {
        let (ok, msg) = check_source(src);
        assert!(!ok, "expected a type error for:\n{src}\ngot ok: {msg}");
        assert!(msg.contains("cannot destructure an integer-keyed map"), "src:\n{src}\ngot: {msg}");
    }
}

#[test]
fn test_map_spread_if_of_differently_typed_maps_is_rejected() {
    // `if c then a else b` over `{String: Int32}` / `{String: Int64}` must not be accepted into a
    // `{String: Int64}` map: spreads copy values unconverted, so the Int32 values would be misread.
    let err = run_expect_err(r#"val f = (c: Boolean, a: { String: Int32 }, b: { String: Int64 }) =>
  val m: { String: Int64 } = { ...(if c then a else b) }
  return m
"#);
    assert!(err.contains("not exactly"), "got: {err}");
}

// Regression (#71): scalar literal sub-patterns in object patterns (`null`, ints, floats,
// bools) were silently dropped by the parser (only string literals became value constraints),
// so `is { "c": null }` matched any record that merely had a `c` field.
#[test]
fn test_object_pattern_literal_subpatterns() {
    let out = run(r#"import { print } from "std/io"
type R = { "c": Int32 | Null }
type S = { "k": String, "n": Int32 }
type B = { "c": Int32 | Null, "xs": Int32[] }
type Fl = { "ok": Boolean, "f": Float64 }

val isNull = (r: R): String =>
  return match r
    is { "c": null } => "none"
    else => "some"
val lit = (s: S): String =>
  return match s
    is { "n": 0 } => "zero"
    is { "k": "a" } => "a"
    else => "other"
val boxed = (b: B): String =>
  return match b
    is { "c": null } => "none"
    else => "some"
val flags = (x: Fl): String =>
  return match x
    is { "ok": true, "f": 1.5 } => "t1.5"
    is { "ok": false } => "f"
    else => "other"
val anyv = (r: AnyVal): String =>
  return match r
    is { "c": null } => "none"
    is { "c": 7 } => "seven"
    else => "some"
val hasNull = (r: AnyVal): String =>
  return match r
    has { "c": null } => "none"
    else => "some"
val mp = (m: { String: Int32 | Null }): String =>
  return match m
    is { "c": null } => "none"
    else => "some"

print(isNull({ "c": 1 }))
print(isNull({ "c": null }))
print(lit({ "k": "a", "n": 0 }))
print(lit({ "k": "a", "n": 1 }))
print(lit({ "k": "b", "n": 1 }))
print(boxed({ "c": 1, "xs": [1, 2] }))
print(boxed({ "c": null, "xs": [1] }))
print(flags({ "ok": true, "f": 1.5 }))
print(flags({ "ok": true, "f": 2.5 }))
print(flags({ "ok": false, "f": 2.5 }))
print(anyv({ "c": 1 }))
print(anyv({ "c": null }))
print(anyv({ "c": 7 }))
print(anyv({ "d": 1 }))
print(hasNull({ "c": 1 }))
print(hasNull({ "c": null }))
val m: { String: Int32 | Null } = {}
m["c"] = 3
print(mp(m))
m["c"] = null
print(mp(m))
"#);
    assert_eq!(
        out,
        vec![
            "some", "none", "zero", "a", "other", "some", "none", "t1.5", "other", "f",
            "some", "none", "seven", "some", "some", "none", "some", "none",
        ]
    );
}

// Regression (#74): type-name sub-patterns in object patterns (`is { "c": Int32 }`) were
// silently ignored, so the first arm matched whenever the field was present. They are now a
// per-field `is T` test.
#[test]
fn test_object_pattern_type_subpatterns() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type R = { "c": Int32 | String }
type N = { "c": Int32 | Null }
type P = { "name": String }
type W = { "p": P | Int32 }

val kind = (r: R): String =>
  return match r
    is { "c": Int32 } => "int"
    is { "c": String } => "str"
val anyKind = (r: AnyVal): String =>
  return match r
    is { "c": Int32 } => "int"
    is { "c": String } => "str"
    else => "other"
val nul = (r: N): String =>
  return match r
    is { "c": Null } => "null"
    else => "val"
val nested = (w: W): String =>
  return match w
    is { "p": P } => "rec"
    else => "int"
val bind = (r: R): String =>
  return match r
    is { "c": c } => "bound ${ toString(c) }"

print(kind({ "c": 1 }))
print(kind({ "c": "x" }))
print(anyKind({ "c": 1 }))
print(anyKind({ "c": "x" }))
print(anyKind({ "c": true }))
print(anyKind({ "d": 1 }))
print(nul({ "c": null }))
print(nul({ "c": 4 }))
print(nested({ "p": { "name": "n" } }))
print(nested({ "p": 3 }))
print(bind({ "c": 5 }))
print(bind({ "c": "s" }))
"#);
    assert_eq!(
        out,
        vec![
            "int", "str", "int", "str", "other", "other", "null", "val", "rec", "int", "bound 5",
            "bound s",
        ]
    );
}

#[test]
fn test_object_pattern_literal_rejected_in_destructuring() {
    let err = run_expect_err(r#"val obj = { "n": 0 }
val { "n": 0 } = obj
"#);
    assert!(err.contains("only allowed in `match`"), "{err}");
}

/// Issue #84: an object-pattern literal that can never equal the field's type warns (never errors).
#[test]
fn test_dead_literal_object_pattern_warns() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let check = |name: &str, ty: &str, lit: &str| -> (bool, String) {
        let p = ws.join(format!("target/lin_test_deadlit_{}_{}.lin", id, name));
        let src = format!(
            "val f = (x: {{ \"c\": {ty} }}): Int32 =>\n  return match x\n    has {{ \"c\": {lit} }} => 1\n    else => 0\n"
        );
        fs::write(&p, src).unwrap();
        let out = Command::new(lin_bin())
            .args(["check", p.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin binary");
        let _ = fs::remove_file(&p);
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout),
        )
    };
    let msg = "this pattern can never match";
    let warns = [
        ("null_int", "Int32", "null", "field `c` is `Int32`, but the pattern requires `null`"),
        ("int_bool", "Boolean", "1", "field `c` is `Boolean`, but the pattern requires `"),
        ("int_str", "String", "5", "field `c` is `String`, but the pattern requires `"),
        ("str_int", "Int32", "\"a\"", "field `c` is `Int32`, but the pattern requires `\"a\"`"),
        ("bool_str", "String", "true", "field `c` is `String`, but the pattern requires `true`"),
    ];
    for (n, ty, lit, expect) in warns {
        let (ok, o) = check(n, ty, lit);
        assert!(ok, "{n}: warnings must not fail check: {o}");
        assert!(o.contains(msg) && o.contains(expect), "{n}: should warn with `{expect}`: {o}");
    }
    let quiet = [
        ("any", "AnyVal", "null"),
        ("union", "Int32 | String", "\"a\""),
        ("nullable", "Int32 | Null", "null"),
        ("i64", "Int64", "0"),
        ("u8", "UInt8", "0"),
        ("f64", "Float64", "0"),
        ("str", "String", "\"a\""),
        ("bool", "Boolean", "true"),
        ("float_int", "Int32", "1.0"),
    ];
    for (n, ty, lit) in quiet {
        let (ok, o) = check(n, ty, lit);
        assert!(ok && !o.contains(msg), "{n}: `{lit}` on `{ty}` must not warn: {o}");
    }
    // Undeclared key: records allow extra fields (width subtyping), so the arm can match.
    let p = ws.join(format!("target/lin_test_deadlit_{}_undeclared.lin", id));
    fs::write(
        &p,
        "val f = (r: { \"type\": String }): Int32 =>\n  return match r\n    has { \"value\": 1 } => 1\n    else => 0\n",
    )
    .unwrap();
    let out = Command::new(lin_bin())
        .args(["check", p.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let _ = fs::remove_file(&p);
    let o = String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && !o.contains(msg), "undeclared key must not warn: {o}");

    // String-map scrutinee `{ String: Int32 }`: wrong-typed literal warns; fitting ones don't.
    for (n, lit, warns) in [("map_str", "\"x\"", true), ("map_int", "1", false), ("map_null", "null", false)] {
        let p = ws.join(format!("target/lin_test_deadlit_{}_{}.lin", id, n));
        fs::write(
            &p,
            format!("val f = (m: {{ String: Int32 }}): Int32 =>\n  return match m\n    has {{ \"a\": {lit} }} => 1\n    else => 0\n"),
        )
        .unwrap();
        let out = Command::new(lin_bin())
            .args(["check", p.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin binary");
        let _ = fs::remove_file(&p);
        let o = String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{n}: {o}");
        assert_eq!(o.contains(msg), warns, "{n}: {o}");
    }
}

#[test]
fn test_imported_module_toplevel_destructure_visible_to_exports() {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let mod_name = format!("lin_test_dmod_{}", id);
    let mod_path = ws.join(format!("target/{}.lin", mod_name));
    fs::write(
        &mod_path,
        concat!(
            "val m = { \"a\": 5, \"b\": 7, \"s\": \"a${1 + 1}\", \"n\": [1, 2] }\n",
            "val { \"a\": ea, \"b\": eb, \"s\": es, ...orest } = m\n",
            "val [e0, e1] = [10, 20]\n",
            "val [xs, ys, ...tl] = [[1], [2], 3, 4]\n",
            "export val h = () => ea + eb + e0 + e1\n",
            "export val k = (): Int32 => ea + e1\n",
            "export val str = () => \"${es} ${orest}\"\n",
            "export val nest = () => \"${xs} ${ys}\"\n",
            "export val tail = () => tl\n",
        ),
    )
    .unwrap();
    let output = run_rc_strict(&format!(
        "import {{ print }} from \"std/io\"\nimport {{ h, k, str, nest, tail }} from \"./{}\"\nprint(h())\nprint(k())\nprint(str())\nprint(nest())\nprint(tail())\n",
        mod_name
    ));
    let _ = fs::remove_file(&mod_path);
    assert_eq!(output, vec!["42", "25", r#"a2 {"n": [1, 2]}"#, "[1] [2]", "[3, 4]"]);
}

#[test]
fn test_string_map_object_pattern_int32() {
    // Issue #82: `val { "a": x } = m` over `{ String: Int32 }` binds `x: Int32 | Null`
    // (also for param destructuring); a match `is { "a": a }` arm binds `a: Int32` (key present).
    let out = run_rc_strict(r#"import { print } from "std/io"
val m: { String: Int32 } = { "a": 5 }
val { "a": x, "b": y } = m
print(x)
print(y)
print((x ?? 0) + 1)
val f = ({ "a": v }: { String: Int32 }) => (v ?? 7) * 2
print(f(m))
print(f({ "z": 1 }))
val k = (s: { String: Int32 }) => match s
  is { "a": a, "b": b } => a + b + 1
  else => -1
print(k({ "a": 1, "b": 2 }))
print(k({ "a": 1 }))
"#);
    assert_eq!(out, vec!["5", "null", "6", "10", "14", "4", "-1"]);
}

#[test]
fn test_string_map_object_pattern_sealed_record() {
    // Issue #82: `{ String: Rec }` with a sealed record value converts the TaggedVal map slot
    // into the `Rec | Null` raw-pointer layout, both for destructuring and match arms.
    let out = run_rc_strict(r#"import { print } from "std/io"
type Rec = { "name": String, "n": Int32 }
val rm: { String: Rec } = { "k": { "name": "bob", "n": 3 } }
val { "k": p, "q": q } = rm
print(p)
print(q)
val n = match p
  is Rec => p["n"] + 1
  else => 0
print(n)
val h = ({ "k": w }: { String: Rec }) => match w
  is Rec => w["name"]
  else => "none"
print(h(rm))
print(h({ "x": { "name": "z", "n": 1 } }))
val g = (s: { String: Rec }) => match s
  is { "k": a } => a["n"] + 10
  else => 0
print(g(rm))
"#);
    assert_eq!(out, vec![r#"{"name": "bob", "n": 3}"#, "null", "4", "bob", "none", "13"]);
}

#[test]
fn test_string_map_object_pattern_value_constraint_does_not_bind() {
    // Issue #82 / #73: a value-constrained field `{ "a": 5 }` is a test, not a binding, so it must
    // not shadow an outer `a`.
    let out = run_rc_strict(r#"import { print } from "std/io"
val a = 100
val sh: { String: Int32 } = { "a": 5 }
val vv = match sh
  is { "a": 5 } => a + 1
  else => -1
print(vv)
"#);
    assert_eq!(out, vec!["101"]);
}

#[test]
fn test_string_map_object_pattern_alias_and_nullable() {
    // PR #93 review: a recursive alias scrutinee and a `{ String: V } | Null` scrutinee/param are
    // typed `V | Null` by the checker AND lowered through the map read (not a record FieldGet).
    let out = run_rc_strict(r#"import { print } from "std/io"
type Tree = { String: Tree | Int32 }
val t: Tree = { "a": 5 }
val { "a": x } = t
print(x)
val nm: { String: Int32 } | Null = { "a": 4 }
val { "a": q } = nm
print(q)
val fn = ({ "a": v }: { String: Int32 } | Null) => v ?? -1
print(fn(nm))
print(fn(null))
"#);
    assert_eq!(out, vec!["5", "4", "4", "-1"]);
}

#[test]
fn test_map_nullable_record_value_null_and_missing() {
    // Issue #103: reading a stored `null` (literal or assigned) or a missing key from a
    // `{ K: T | Null }` map must yield a null pointer, not dereference the stored TAG_NULL.
    let output = run_rc_strict(r#"import { print } from "std/io"
type T = { "v": Int32, "w": Int32 }
val m: { String: T | Null } = { "a": { "v": 1, "w": 2 }, "b": null }
print(m["a"])
print(m["b"])
print(m["zz"])
print(m["b"] == null)
var m2: { String: T | Null } = { "a": { "v": 1, "w": 2 } }
m2["a"] = null
print(m2["a"])
m2["c"] = { "v": 3, "w": 4 }
print(m2["c"])
val im: { Int32: T | Null } = { 1: null, 2: { "v": 7, "w": 8 } }
print(im[1])
print(im[2])
print(im[5])
"#);
    assert_eq!(
        output,
        vec![
            r#"{"v": 1, "w": 2}"#,
            "null",
            "null",
            "true",
            "null",
            r#"{"v": 3, "w": 4}"#,
            "null",
            r#"{"v": 7, "w": 8}"#,
            "null",
        ]
    );
}

#[test]
fn test_nullable_record_array_field_and_iteration() {
    // Issue #103: `T | Null` read out of arrays, record fields, `values()` and `entries()`.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { values, entries } from "std/object"
import { for } from "std/iter"
type T = { "v": Int32, "w": Int32 }
type H = { "x": T | Null }
val m: { String: T | Null } = { "a": { "v": 1, "w": 2 }, "b": null }
val arr: (T | Null)[] = [{ "v": 1, "w": 2 }, null]
print(arr[0])
print(arr[1])
val h: H = { "x": null }
print(h["x"])
val h2: H = { "x": { "v": 5, "w": 6 } }
print(h2["x"])
m.values().for(v => print(v))
m.entries().for(e => print(e))
"#);
    assert_eq!(
        output,
        vec![
            r#"{"v": 1, "w": 2}"#,
            "null",
            "null",
            r#"{"v": 5, "w": 6}"#,
            r#"{"v": 1, "w": 2}"#,
            "null",
            r#"["a", {"v": 1, "w": 2}]"#,
            r#"["b", null]"#,
        ]
    );
}

#[test]
fn test_repeated_nullable_record_map_read_not_cse_aliased() {
    // #166: the redundant-read pass replaced a repeated `m["k"]` (a `{String: A}` read yielding the
    // nullable record `A | Null`, a FRESH +1 projection with no follow-up retain) with a bare `Copy`
    // of the first read, so each scope-exit release hit the same projected struct (double free).
    let output = run_rc_strict(r#"import { print } from "std/io"
type A = { "x": Int32, "b": B | Null }
type B = { "y": Int32, "a": A | Null }
val a: A = { "x": 1, "b": { "y": 2, "a": null } }
val m: { String: A } = {}
m["k"] = a
print(m["k"] == a)
print(m["k"] == a)
print(m["k"] != null)
print(m["k"] != null)
print(m["k"] == a)
print(m["k"] == a)
"#);
    assert_eq!(output, vec!["true", "true", "true", "true", "true", "true"]);
}

#[test]
fn test_repeated_sealed_record_nonliteral_key_read_not_cse_aliased() {
    // #193 review: a sealed record indexed by a NON-LITERAL key yields a FRESH +1 `lin_tagged_clone`
    // box (no CloneBox follows). The scalar|Null CSE shortcut must not alias two such reads (double
    // free). Values are outside the small-number cache so the boxes are heap-allocated.
    let output = run_rc_strict(r#"import { print } from "std/io"
type P = { "a": Float64, "b": Float64 }
val f = (p: P, k: String): Boolean => p[k] == p[k]
val p: P = { "a": 123456.5, "b": 7654321.25 }
print(f(p, "a"))
print(f(p, "b"))
"#);
    assert_eq!(output, vec!["true", "true"]);
}

#[test]
fn nested_self_call_not_tail_array_and_spread() {
    let out = run(r#"import { print } from "std/io"
val a = (n: Int32): Int32[] => if n == 0 then [9] else [a(n - 1)[0], n]
print(a(2))
val f = (n: Int32): Int32[] => if n == 0 then [9] else [...f(n - 1), n]
print(f(2))
val e = (n: Int32): Int32[] => if n == 0 then [] else [n, ...e(n - 1)]
print(e(2))
val m = (n: Int32): Int32[] => if n == 0 then [0] else [n, ...m(n - 1), n]
print(m(2))
val ma = (n: Int32): Int32[] =>
  return match n
    is 0 => [9]
    else => [...ma(n - 1), n]
print(ma(2))
"#);
    assert_eq!(out, vec!["[9, 2]", "[9, 1, 2]", "[2, 1]", "[2, 1, 0, 1, 2]", "[9, 1, 2]"]);
}

#[test]
fn nested_self_call_not_tail_objects_and_computed_keys() {
    let out = run(r#"import { print } from "std/io"
import { length } from "std/array"
type R = { "d": Int32, "n": Int32 }
val o = (n: Int32): R => if n == 0 then { "d": 0, "n": 0 } else { "d": o(n - 1)["d"] + 1, "n": n + o(n - 1)["n"] }
print(o(3))
type W = { "in": Int32[], "k": Int32 }
val w = (n: Int32): W => if n == 0 then { "in": [], "k": 0 } else { "in": [...w(n - 1)["in"], n], "k": n }
print(w(3))
val ml = (n: Int32): { String: Int32 } => if n == 0 then { ["a"]: 0 } else { ["${n}"]: length(ml(n - 1)) }
print(ml(2))
"#);
    assert_eq!(out, vec![r#"{"d": 3, "n": 6}"#, r#"{"in": [1, 2, 3], "k": 3}"#, r#"{"2": 1}"#]);
}

// Issue #78: a map literal whose expected type comes from the reduce callback's annotated
// accumulator (or an explicit return annotation) checks its entry values against `V`, so `1`
// becomes `UInt8` and the `UInt8` spread no longer clashes with an inferred `Int64`.
#[test]
fn test_computed_key_map_literal_uses_expected_value_type() {
    let body = r#"import { print } from "std/io"
import { reduce } from "std/iter"
val nums: Int32[] = [5, 3, 5, 7, 3, 5, 9, 7, 5]
"#;
    for lambda in [
        "(acc: { Int32: UInt8 }, id) =>",
        "(acc: { Int32: UInt8 }, id): { Int32: UInt8 } =>",
    ] {
        let src = format!(
            "{body}val freqs = nums.reduce({{}}, {lambda} {{\n  ...acc,\n  [id]: if acc[id] != null then acc[id] + 1 else 1\n}})\nprint(freqs[5])\nprint(freqs[9])\n"
        );
        let output = run(&src);
        assert_eq!(output, vec!["4", "1"], "for {lambda}");
    }
    // No annotation at all: a clear error asking for one, not a mention of an unwritten type.
    let err = run_expect_err(&format!(
        "{body}val freqs = nums.reduce({{}}, (acc, id) => {{\n  ...acc,\n  [id]: 1\n}})\n"
    ));
    assert!(err.contains("annotate it with a map type"), "got: {err}");
}

#[test]
fn test_inferred_map_spread_error_says_where_value_type_came_from() {
    let err = run_expect_err(
        "val m: { String: UInt8 } = { \"a\": 1 }\nval i: Int64 = 5\nval s = { ...m, \"b\": i }\n",
    );
    assert!(err.contains("inferred from its entries"), "got: {err}");
    assert!(err.contains("copied without conversion"), "got: {err}");
}

// Issue #106 review: a spread into an expected-typed array literal must already have the
// expected element type (it is copied without conversion).
#[test]
fn test_array_literal_expected_type_rejects_mismatched_spread() {
    for src in [
        "val strs = [\"a\"]\nval f = (): Int8[] => [...strs]\n",
        "val i32s: Int32[] = [1, 300]\nval f = (): Int8[] => [...i32s]\n",
        "val strs = [\"a\"]\nval o: { \"xs\": UInt8[] } = { \"xs\": [...strs] }\n",
    ] {
        let err = run_expect_err(src);
        assert!(err.contains("cannot be used in an array literal"), "for {src}: got {err}");
    }
    let out = run(
        "import { print } from \"std/io\"\nval a: Int8[] = [1, -2]\nval f = (): Int8[] => [...a, 3]\nprint(f())\n",
    );
    assert_eq!(out, vec!["[1, -2, 3]"]);
}

#[test]
fn test_int_keyed_map_named_record_values() {
    // Issue #102: reading a named sealed record out of an integer-keyed map must project the
    // stored TaggedVal into the packed struct, exactly as the String-keyed path does.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { values, entries } from "std/object"
type P = { "x": Int32 }
type S = { "kind": "a", "n": Int32 } | { "kind": "b", "s": String }
val j: { Int32: P } = { 1: { "x": 5 }, 2: { "x": 7 } }
print(j[1])
print(j[1]["x"])
print(j[3])
print(values(j))
print(entries(j))
print(j[1] == { "x": 5 })
val m = j[2]
match m
  is P => print("isP")
  else => print("notP")
val u: { UInt8: P } = {}
u[3] = { "x": 9 }
print(u[3]["x"])
val k: { Int64: P } = {}
k[3] = { "x": 9 }
print(k[3])
val q: { Int32: S } = { 1: { "kind": "b", "s": "hi" } }
print(q[1])
val s: { String: P } = { "a": { "x": 1 } }
print(s["a"])
"#);
    assert_eq!(
        output,
        vec![
            r#"{"x": 5}"#,
            "5",
            "null",
            r#"[{"x": 5}, {"x": 7}]"#,
            r#"[[1, {"x": 5}], [2, {"x": 7}]]"#,
            "true",
            "isP",
            "9",
            r#"{"x": 9}"#,
            r#"{"kind": "b", "s": "hi"}"#,
            r#"{"x": 1}"#,
        ]
    );
}

#[test]
fn test_nested_array_patterns_match_and_destructure() {
    // Issues #108/#118: nested array patterns recurse (shape + bindings) in `match` and `val`
    // destructuring; length mismatches at any depth fall through to `else`.
    let output = run_rc_strict(r#"import { print } from "std/io"
val fst = (x: Int32[][]): Int32 =>
  return match x
    is [[a, b], [c]] => a + b + c
    else => -1
print(fst([[1, 2], [3]]))
print(fst([[1, 2], [3, 4]]))
print(fst([[1, 2]]))
print(fst([[1], [3]]))
print(fst([]))
val [[u, v], w] = [[1, 2], 3]
print("${u}${v}${w}")
val [[e1, ...er], [e2]] = [[1, 2, 3], [4]]
print("${e1} ${er} ${e2}")
val n = (x: AnyVal): String =>
  return match x
    is [{ "k": k }, [m1, m2]] => "O ${k} ${m1} ${m2}"
    is { "xs": [h, t], "n": cnt } => "P ${h} ${t} ${cnt}"
    is { "o": { "z": z } } => "Q ${z}"
    else => "none"
print(n([{ "k": "kk" }, [1, 2]]))
print(n([{ "k": "kk" }, [1]]))
print(n({ "xs": [7, 8], "n": 3 }))
print(n({ "xs": [7], "n": 3 }))
print(n({ "o": { "z": 4 } }))
print(n(5))
val [{ "a": aa }, [bb, cc]] = [{ "a": 1 }, [2, 3]]
print("${aa}${bb}${cc}")
val { "p": [p1, p2], "q": { "r": rr } } = { "p": [1, 2], "q": { "r": 3 } }
print("${p1}${p2}${rr}")
val hh = ([[x, y], z]: AnyVal) => "${x}${y}${z}"
print(hh([[1, 2], 3]))
"#);
    assert_eq!(
        output,
        vec![
            "6", "-1", "-1", "-1", "-1", "123", "1 [2, 3] 4",
            "O kk 1 2", "none", "P 7 8 3", "none", "Q 4", "none",
            "123", "123", "123",
        ]
    );
}

#[test]
fn test_array_destructure_anyval_runtime_tag() {
    // Issue #118: destructuring an AnyVal array dispatches on the runtime tag (it segfaulted).
    let output = run_rc_strict(r#"import { print } from "std/io"
val j: AnyVal = [1, 2, 3]
val [q, ...qr] = j
print("${q} ${qr}")
val [a, b] = j
print("${a} ${b}")
val aj: AnyVal = [[1, 2], [3]]
val [[a1, a2], [a3]] = aj
print("${a1}${a2}${a3}")
val o: AnyVal = { "a": 1, "b": 2 }
val { "a": oa, "b": ob } = o
print("${oa} ${ob}")
val f = ([x, ...r]: AnyVal) => "${x} ${r}"
print(f([9, 8, 7]))
"#);
    assert_eq!(output, vec!["1 [2, 3]", "1 2", "123", "1 2", "9 [8, 7]"]);
}

#[test]
fn test_array_destructure_non_array_anyval_is_clean_error() {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    fs::write(
        &src_path,
        "import { print } from \"std/io\"\nval n: AnyVal = 5\nprint(\"before\")\nval [z, ...zr] = n\nprint(\"after\")\n",
    )
    .unwrap();
    let compile = lin_cmd()
        .env("LIN_VERIFY_RC", "strict")
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "{}", String::from_utf8_lossy(&compile.stderr));
    let out = std::process::Command::new(&bin_path).output().expect("failed to run binary");
    let _ = fs::remove_file(&bin_path);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "before");
    assert_eq!(out.status.code(), Some(1), "expected a clean runtime error, not a signal");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot destructure a non-array value"), "stderr: {stderr}");
}

#[test]
fn test_nested_val_destructure_of_non_destructurable_is_compile_error() {
    // Review of #120: a nested sub-pattern over a scalar / missing field used to be accepted and
    // read the value with the wrong layout.
    let err = run_expect_err(r#"import { print } from "std/io"
val [[a, b], c] = [1, 2]
print("${a}")
"#);
    assert!(err.contains("Cannot destructure non-array type"), "got: {err}");
    let err = run_expect_err(r#"import { print } from "std/io"
val { "p": [a, b] } = { "q": 1 }
print("${a}")
"#);
    assert!(err.contains("Cannot destructure non-array type"), "got: {err}");
    let err = run_expect_err(r#"import { print } from "std/io"
val { "p": { "x": x } } = { "p": 5 }
print("${x}")
"#);
    assert!(err.contains("Cannot destructure non-object type"), "got: {err}");
}

#[test]
fn test_match_nested_object_rest_binding() {
    // Review of #120: `...rest` of an object pattern in a match arm is bound (was unbound), also
    // when nested.
    let output = run_rc_strict(r#"import { print } from "std/io"
val f = (x: AnyVal): AnyVal =>
  return match x
    is { "o": { "a": a, ...r } } => r
    else => null
print(f({ "o": { "a": 1, "b": 2 } }))
val g = (x: AnyVal): AnyVal =>
  return match x
    is { "a": a, ...r } => r
    else => null
print(g({ "a": 1, "b": 2, "c": 3 }))
"#);
    assert_eq!(output, vec![r#"{"b": 2}"#, r#"{"b": 2, "c": 3}"#]);
}

#[test]
fn test_array_pattern_literal_in_destructure_is_error() {
    let err = run_expect_err("import { print } from \"std/io\"\nval [1, b] = [1, 2]\nprint(b)\n");
    assert!(err.contains("destructuring binding must always match"), "{err}");
    let err = run_expect_err("import { print } from \"std/io\"\nval f = ([\"a\", b]: AnyVal) => b\nprint(f([\"a\", 1]))\n");
    assert!(err.contains("destructuring binding must always match"), "{err}");
}

#[test]
fn test_nullable_record_tail_call_narrowed_walk() {
    // Self tail call threading a value narrowed out of a `Node | Null` match: exact output.
    let out = run(r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"

type Node = { "v": Int32, "next": Node | Null }

val walk = (n: Node, k: Int32): Int32 =>
  return if k == 0 then n["v"] else
    val nx: Node | Null = n["next"]
    match nx
      is Null => k
      is Node => walk(nx, k - 1)
val chain: Node = { "v": 7, "next": { "v": 6, "next": { "v": 5, "next": null } } }
var s = 0
range(0, 1000).for(i =>
  s = s + walk(chain, 2))
print(toString(s))
"##);
    assert_eq!(out, vec!["5000"]);
}

#[test]
fn test_box_inline_nullable_record_through_dynamic_callers() {
    // #130: an inline `Z | Null` (null and non-null) through array elements, AnyVal bindings, toString/print/==, closures.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
type Z = { "z": Int32 }
val mk = (b: Boolean): Z | Null => if b then { "z": 5 } else null
val f = (x: AnyVal): String => toString(x)
val n = (x: Z | Null): Int32 =>
  val a: AnyVal = x
  print(a)
  return 1
val r1 = mk(true)
val r0 = mk(false)
print([r1, "s"])
print([r0, "s"])
val a1: AnyVal = r1
val a0: AnyVal = r0
print(a1)
print(a0)
print(f(r1))
print(f(r0))
print(toString(r1))
print(toString(r0))
print(r1 == a1)
print(r0 == a0)
print(r1 == a0)
n(r1)
n(r0)
val o: AnyVal = { "k": r1, "j": r0 }
print(o)
val cl = (q: Z | Null) => (() => toString(q))
print(cl(r1)())
print(cl(r0)())
"#);
    assert_eq!(
        output,
        vec![
            r#"[{"z": 5}, "s"]"#,
            r#"[null, "s"]"#,
            r#"{"z": 5}"#,
            r#"null"#,
            r#"{"z": 5}"#,
            r#"null"#,
            r#"{"z": 5}"#,
            r#"null"#,
            r#"true"#,
            r#"true"#,
            r#"false"#,
            r#"{"z": 5}"#,
            r#"null"#,
            r#"{"k": {"z": 5}, "j": null}"#,
            r#"{"z": 5}"#,
            r#"null"#,
        ]
    );
}

#[test]
fn test_box_inline_nullable_record_object_field_and_container_set() {
    // #130: raw nullable-record fields stored into an AnyVal object literal, `AnyVal[]` / AnyVal-object index-set, generics, spreads.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { map, for } from "std/iter"
import { keys } from "std/object"
type O = { "i": { "z": Int32 } | Null }
val mkO = (b: Boolean): O => if b then { "i": { "z": 7 } } else { "i": null }
val o1 = mkO(true)
val o0 = mkO(false)
val apply = (f: (AnyVal) => String, x: AnyVal): String => f(x)
print(apply((x) => toString(x), o1["i"]))
print(apply((x) => toString(x), o0["i"]))
val ha: AnyVal[] = [1, 2]
ha[0] = o1["i"]
ha[1] = o0["i"]
print(ha)
var jo: AnyVal = { "a": 1 }
jo["k"] = o1["i"]
jo["n"] = o0["i"]
print(jo)
val id = <T>(x: T): T => x
print(toString(id(o1["i"])))
print(toString(id(o0["i"])))
val ar = [o1["i"], o0["i"]]
print(toString(ar))
val sp: AnyVal = { ...{ "a": o1["i"] }, "b": o0["i"] }
print(sp)
val tup = [o1["i"], 1]
print(tup)
val ff = (a: { "z": Int32 } | Null, b: AnyVal) => toString(b)
val part = (y: AnyVal) => ff(o1["i"], y)
print(part(o1["i"]))
print(o1["i"])
"#);
    assert_eq!(
        output,
        vec![
            r#"{"z": 7}"#,
            r#"null"#,
            r#"[{"z": 7}, null]"#,
            r#"{"a": 1, "k": {"z": 7}, "n": null}"#,
            r#"{"z": 7}"#,
            r#"null"#,
            r#"[{"z": 7}, null]"#,
            r#"{"a": {"z": 7}, "b": null}"#,
            r#"[{"z": 7}, 1]"#,
            r#"{"z": 7}"#,
            r#"{"z": 7}"#,
        ]
    );
}

#[test]
fn test_box_inline_nullable_record_field_of_record_into_anyval() {
    // #130: a nullable-record field read from a sealed record, boxed into an AnyVal object / map / closure.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { map, for, reduce } from "std/iter"
type O = { "i": { "z": Int32 } | Null }
val mkO = (b: Boolean): O => if b then { "i": { "z": 7 } } else { "i": null }
val o1 = mkO(true)
val o0 = mkO(false)
print(o1)
print(o0)
val f = (x: AnyVal): String => toString(x)
print(f(o1["i"]))
print(f(o0["i"]))
print(toString(o1["i"]))
print(toString(o0["i"]))
val jo: AnyVal = { "q": o1["i"], "r": o0["i"] }
print(jo)
val arr: O[] = [o1, o0]
print(arr.map((e) => toString(e["i"])))
val hs = [o1["i"], "s", o0["i"]]
print(hs)
val m: { String: O } = {}
m["k"] = o1
m["n"] = o0
print(m)
print(m["k"])
print(m["n"]["i"])
val cap = o1["i"]
val clo = () => toString(cap)
print(clo())
print(o1["i"] == jo["q"])
print(o0["i"] == jo["r"])
print(o1["i"] == o0["i"])
"#);
    assert_eq!(
        output,
        vec![
            r#"{"i": {"z": 7}}"#,
            r#"{"i": null}"#,
            r#"{"z": 7}"#,
            r#"null"#,
            r#"{"z": 7}"#,
            r#"null"#,
            r#"{"q": {"z": 7}, "r": null}"#,
            r#"["{"z": 7}", "null"]"#,
            r#"[{"z": 7}, "s", null]"#,
            r#"{"k": {"i": {"z": 7}}, "n": {"i": null}}"#,
            r#"{"i": {"z": 7}}"#,
            r#"null"#,
            r#"{"z": 7}"#,
            r#"true"#,
            r#"true"#,
            r#"false"#,
        ]
    );
}

#[test]
fn test_materialize_nullable_nested_record_copy_semantics() {
    // #130 / #291: a record stored into `{ String: O }` is the SAME record (reference semantics, like
    // every other container), so mutating the shared nested record afterwards is visible through the
    // map. (Stage 7: the store used to materialize a copy.)
    let output = run_rc_strict(r#"import { print } from "std/io"
type Z = { "z": Int32 }
type O = { "i": Z | Null }
type P = { "i": Z }
val inner: Z = { "z": 1 }
val a: O = { "i": inner }
val n: O = { "i": null }
val p: P = { "i": inner }
val m: { String: O } = {}
m["a"] = a
m["n"] = n
val mp: { String: P } = {}
mp["p"] = p
inner["z"] = 99
print(m["a"])
print(m["n"])
print(a)
print(mp["p"])
"#);
    assert_eq!(
        output,
        vec![
            r#"{"i": {"z": 99}}"#,
            r#"{"i": null}"#,
            r#"{"i": {"z": 99}}"#,
            r#"{"i": {"z": 99}}"#,
        ]
    );
}

#[test]
fn test_nullable_record_set_into_dynamic_slots_dyn_int_key() {
    // Review of #140: `var j: AnyVal = [1,2]; j[0] = <raw nullable record>` (TypeVar/Union int key).
    let output = run_rc_strict(r#"import { print } from "std/io"
type Z = { "z": Int32 }
val mk = (b: Boolean): Z | Null => if b then { "z": 5 } else null
var j: AnyVal = [1, "s"]
j[0] = mk(true)
j[1] = mk(false)
print(j)
j[0] = mk(true)
print(j)
"#);
    assert_eq!(output, vec![r#"[{"z": 5}, null]"#, r#"[{"z": 5}, null]"#]);
}

#[test]
fn test_nullable_record_set_into_tuple_slots() {
    // Re-review of #140: a tuple is always tagged, so a raw `Z | Null` / AnyVal value stored into a
    // mixed-type tuple slot must be boxed (it previously stored the raw struct pointer).
    let output = run_rc_strict(r#"import { print } from "std/io"
type Z = { "z": Int32 }
val mk = (b: Boolean): Z | Null => if b then { "z": 5 } else null
val t = [mk(true), 1]
t[0] = mk(false)
print(t)
t[0] = mk(true)
print(t)
val u: [AnyVal, Int32] = [1, 2]
u[0] = mk(true)
print(u)
"#);
    assert_eq!(output, vec![r#"[null, 1]"#, r#"[{"z": 5}, 1]"#, r#"[{"z": 5}, 2]"#]);
}

#[test]
fn test_nested_set_into_typed_nullable_record_array_from_map_read() {
    // Re-review of #140: a nested write into a typed `(Z | Null)[]` reached through a map read
    // (`(Z | Null)[] | Null` container) must NOT be boxed as if the slot were dynamic (that sent a
    // TaggedVal to the sealed-array branch: crash / leak / dropped null). NOTE: the nested write
    // itself is a pre-existing no-op on master (the container is the boxed map-read clone), so this
    // asserts only that it neither crashes nor leaks, not the stored value.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { length } from "std/array"
import { for, range } from "std/iter"
type Z = { "z": Int32, "s": String }
val mk = (b: Boolean): Z | Null => if b then { "z": 5, "s": "a fairly long payload string for the record" } else null
val m: { String: (Z | Null)[] } = { "k": [mk(true)] }
m["k"][0] = mk(false)
print(length(m["k"]))
var n = 0
range(0, 1000000).for(i =>
  m["k"][0] = mk(true)
  m["k"][0] = mk(false)
  n = n + 1
)
print(n)
print(length(m["k"]))
"#);
    assert_eq!(output, vec!["1", "1000000", "1"]);
}

#[test]
fn test_write_through_nullable_record_field_is_compile_error() {
    // #141: used to panic the repr Stage-2 oracle. A record has no vivification, so a write
    // through a possibly-null record must be rejected with a request to narrow first.
    let err = run_expect_err(r#"import { print } from "std/io"
type Z = { "z": Int32 }
type O = { "i": Z | Null }
val a: O = { "i": { "z": 1 } }
a["i"]["z"] = 99
print(a["i"]["z"])
"#);
    assert!(
        err.contains("cannot assign through a possibly-null value of type `{ \"z\": Int32 } | Null`; narrow it first"),
        "expected narrow-first diagnostic, got: {}",
        err
    );
    assert!(!err.contains("panicked"), "compiler must not panic: {}", err);
}

#[test]
fn test_write_through_inline_nullable_record_field_is_compile_error() {
    let err = run_expect_err(r#"import { print } from "std/io"
var a: { "i": { "z": Int32 } | Null } = { "i": null }
a["i"]["z"] = 99
print(a["i"])
"#);
    assert!(err.contains("narrow it first"), "got: {}", err);
    assert!(!err.contains("panicked"), "compiler must not panic: {}", err);
}

#[test]
fn test_place_narrowed_nullable_record_field_reads() {
    // #141: reads under `if rec["i"] != null` null-dereffed at runtime. Cover `+ 1`, a typed
    // `val`, a call into a function taking the non-null record, and the narrowed write.
    let output = run(r#"import { print } from "std/io"
type Z = { "z": Int32 }
type O = { "i": Z | Null }
val f = (z: Z): Int32 => z["z"] * 10
val a: O = { "i": { "z": 1 } }
if a["i"] != null then
  val s = a["i"]["z"] + 1
  val n: Int32 = a["i"]["z"]
  print(s)
  print(n)
if a["i"] != null then
  val r = f(a["i"])
  print(r)
if a["i"] != null then
  a["i"]["z"] = 99
print(a["i"]["z"])
val b: O = { "i": null }
if b["i"] != null then
  b["i"]["z"] = 7
print(b["i"])
"#);
    assert_eq!(output, vec!["2", "1", "10", "99", "null"]);
}

#[test]
fn test_place_narrowed_nullable_parent_field() {
    let output = run(r#"import { print } from "std/io"
type Z = { "z": Int32 }
type O = { "i": Z | Null }
type P = { "o": O | Null }
val b: P = { "o": { "i": { "z": 1 } } }
if b["o"] != null then
  print(b["o"]["i"]["z"] ?? 0)
  val q = b["o"]["i"]
  if q != null then
    q["z"] = 5
print(b["o"]["i"]["z"] ?? 0)
"#);
    assert_eq!(output, vec!["1", "5"]);
}

#[test]
fn test_map_and_array_record_element_writes_still_compile() {
    // #141 regression guard: the un-narrowed-write error is only for a nullable record FIELD of a
    // record; map-value and array-element record writes still compile and run without panicking.
    // The map value is the stored record itself (#291), so the nested write is visible on read-back.
    let output = run(r#"import { print } from "std/io"
type Z = { "z": Int32 }
val m: { String: Z } = { "a": { "z": 1 } }
m["a"]["z"] = 5
print(m["a"]["z"] ?? 0)
val arr: Z[] = [{ "z": 1 }]
arr[0]["z"] = 3
print(arr[0]["z"])
"#);
    assert_eq!(output, vec!["5", "3"]);
}

#[test]
fn test_array_allocate_null_slots_into_record_array_faults() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { arrayAllocate, length } from "std/array"
type P = { "a": Int64 }
val xs: P[] = arrayAllocate(10)
print(length(xs))
"#);
    assert!(err.contains("expected an object at $[0]"), "got: {}", err);
}

#[test]
fn test_array_allocate_lengths_for_untyped_and_filled_record_buffers() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { arrayAllocate, arrayAllocateFilled, length, set } from "std/array"
type P = { "a": Int64 }
val buf = arrayAllocate(10)
print(length(buf))
val filled: P[] = arrayAllocateFilled(10, { "a": 7 })
print(length(filled))
set(filled, 3, { "a": 9 })
print(filled[3]["a"] + filled[0]["a"])
"#);
    assert_eq!(output, vec!["10", "10", "16"]);
}

#[test]
fn test_array_allocate_non_record_elements_into_record_array_fault() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { arrayAllocate, set } from "std/array"
type P = { "a": Int64 }
val buf = arrayAllocate(2)
set(buf, 0, "x")
set(buf, 1, "y")
val xs: P[] = buf
print(xs[0]["a"])
"#);
    assert!(err.contains("expected an object at $[0]"), "got: {}", err);
}

#[test]
fn test_array_allocate_partly_filled_buffer_into_record_array_faults() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { arrayAllocate, set } from "std/array"
type P = { "a": Int64 }
val buf = arrayAllocate(3)
set(buf, 0, { "a": 1 })
val xs: P[] = buf
print(xs[0]["a"])
"#);
    assert!(err.contains("expected an object at $[1]"), "got: {}", err);
}

#[test]
fn test_array_allocate_filled_buffer_into_record_array_converts() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { arrayAllocate, set, length } from "std/array"
type P = { "a": Int64 }
val buf = arrayAllocate(3)
set(buf, 0, { "a": 1 })
set(buf, 1, { "a": 2 })
set(buf, 2, { "a": 3 })
val xs: P[] = buf
print(xs[0]["a"] + xs[1]["a"] + xs[2]["a"] + length(xs))
"#);
    assert_eq!(output, vec!["9"]);
}

#[test]
fn test_record_array_slot_decode_rejects_null_element_without_exiting() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { fromJson } from "std/json"
type P = { "a": Int64 | Null }
type H = { "xs": P[] }
val bad: AnyVal = { "xs": [null, { "a": 3 }] }
print(H.fromJson(bad) is Error)
val good: AnyVal = { "xs": [{ "a": 3 }, { "a": null }] }
val r = H.fromJson(good)
if r is H then print(r["xs"][0]["a"]) else print("err")
"#);
    assert_eq!(output, vec!["true", "3"]);
}

#[test]
fn test_anyval_literal_retag_reassign_field_index_and_local_fn() {
    // #154 nits: reassignment, record field typed AnyVal, index store into `AnyVal[]` /
    // `{ String: AnyVal }`, and a local AnyVal-returning function.
    let output = run_rc_strict(r#"import { print } from "std/io"
var j: AnyVal = [1, 2]
j = [3, 4]
j[0] = "re"
print(j)
val r: { "a": AnyVal } = { "a": [1, 2] }
r["a"][0] = "fld"
print(r)
var arr: AnyVal[] = ["x"]
arr[0] = [1, 2]
arr[0][1] = "ix"
print(arr)
val m: { String: AnyVal } = { "k": "v" }
m["k"] = [5, 6]
m["k"][0] = "mp"
print(m)
val loc = (): AnyVal => [9, 10]
val ru = loc()
ru[0] = "loc"
print(ru)
"#);
    assert_eq!(output, vec![
        r#"["re", 4]"#,
        r#"{"a": ["fld", 2]}"#,
        r#"[[1, "ix"]]"#,
        r#"{"k": ["mp", 6]}"#,
        r#"["loc", 10]"#,
    ]);
}

/// #158 review: returning a `T | Null` param from a TCO loop, and passing back an if-merge of the
/// param with a fresh record, must not free the returned/stored value (no UAF / double free).
#[test]
fn test_tail_call_nullable_param_return_and_merge_158() {
    let output = run_rc_strict(r#"import { print } from "std/io"
type P = { "x": Int32, "s": String }
val go = (n: Int32, cur: P | Null): P | Null => if n == 0 then cur else go(n - 1, { "x": n, "s": "hello world string" })
val r = go(3, null)
match r
  is Null => print("none")
  else => print(r["s"])
val go2 = (n: Int32, cur: P | Null): Int32 => if n == 0 then 0 else go2(n - 1, if n % 2 == 0 then cur else { "x": n, "s": "hello world string" })
print(go2(5, null))
type T = { "v": Int32, "c": T | Null }
val go3 = (n: Int32, cur: T | Null): T | Null => if n == 0 then cur else go3(n - 1, if n % 2 == 0 then cur else { "v": n, "c": null })
val r3 = go3(5, { "v": 9, "c": null })
match r3
  is Null => print("none")
  else => print(r3["v"])
"#);
    assert_eq!(output, vec!["hello world string", "0", "1"]);
}

/// #182: `std/array` `append`/`prepend` on a sealed-record array (0xFE inline layout) built a TAGGED
/// result and read the packed elements as `TaggedVal`s (null-pointer abort / heap overflow).
#[test]
fn test_array_append_prepend_sealed_records_182() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { append, prepend } from "std/array"
type P = { "n": String, "a": Int32 }
val ps: P[] = [{ "n": "x", "a": 3 }]
print(ps.append({ "n": "z", "a": 0 }))
print(ps.prepend({ "n": "y", "a": 1 }))
print(ps)
"#);
    assert_eq!(output, vec![
        r#"[{"n": "x", "a": 3}, {"n": "z", "a": 0}]"#,
        r#"[{"n": "y", "a": 1}, {"n": "x", "a": 3}]"#,
        r#"[{"n": "x", "a": 3}]"#,
    ]);
}

/// PR #203 review: append/prepend beyond the pointer-array initial-capacity guard (1M elements).
#[test]
fn test_array_append_prepend_large_sealed_arrays() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { append, prepend, length } from "std/array"
import { map, range } from "std/iter"
type P = { "n": String, "a": Int32 }
type Q = { "a": Int32, "tags": Int32[] }
val big: P[] = range(0, 1200000).map(i => { "n": "x", "a": i })
print(big.append({ "n": "z", "a": 0 }).length())
print(big.prepend({ "n": "y", "a": 1 }).length())
val bq: Q[] = range(0, 1200000).map(i => { "a": i, "tags": [i] })
print(bq.append({ "a": 1, "tags": [2] }).length())
"#);
    assert_eq!(output, vec!["1200001", "1200001", "1200001"]);
}

#[test]
fn test_nullable_record_string_interpolation_issue_172() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { map } from "std/iter"
import { join } from "std/string"
type P = { "x": Int32 }
type Node = { "v": Int32, "next": Node | Null }
val mk = (b: Boolean): P | Null => if b then { "x": 1 } else null
val a = mk(true)
print("${a}")
print("v=${mk(true)} n=${mk(false)}")
print("${[mk(true), mk(false)]}")
val n: Node | Null = { "v": 1, "next": { "v": 2, "next": null } }
print("${n}")
print("${n["next"]}")
val l: (Node | Null)[] = [n, null]
print(l.map(x => "i=${x}").join(","))
"#);
    assert_eq!(output, vec![
        r#"{"x": 1}"#,
        r#"v={"x": 1} n=null"#,
        r#"[{"x": 1}, null]"#,
        r#"{"v": 1, "next": {"v": 2, "next": null}}"#,
        r#"{"v": 2, "next": null}"#,
        r#"i={"v": 1, "next": {"v": 2, "next": null}},i=null"#,
    ]);
}

#[test]
fn test_nullable_record_array_filter_find_issue_191() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { filter, find } from "std/iter"
type P = { "x": Int32 }
val arr: (P | Null)[] = [{ "x": 1 }, null, { "x": 2 }]
print(arr.filter(p => p != null))
print(arr.filter(p => p == null))
print(arr.filter(p => match p
  is Null => false
  else => true))
print(arr.find((p, i) => p != null))
val isP = (p: P | Null): Boolean => p != null
print(arr.filter(isP))
"#);
    assert_eq!(output, vec![
        r#"[{"x": 1}, {"x": 2}]"#,
        "[null]",
        r#"[{"x": 1}, {"x": 2}]"#,
        r#"{"x": 1}"#,
        r#"[{"x": 1}, {"x": 2}]"#,
    ]);
}

#[test]
fn test_nullable_record_array_literal_owns_its_element_pr200_review() {
    // `[{ ... }, null]` into a `(T | Null)[]` pushes the raw struct pointer: the array needs its own
    // reference (it used to share the literal's, a use-after-free at array release under ASan).
    let output = run_rc_strict(r#"import { print } from "std/io"
type T = { "v": Int32, "w": Int32 }
val arr: (T | Null)[] = [{ "v": 1, "w": 2 }, null]
print(arr[0])
print(arr[1])
"#);
    assert_eq!(output, vec![r#"{"v": 1, "w": 2}"#, "null"]);
}

#[test]
fn test_record_literal_if_null_field_into_nullable_record_slot() {
    // Issue #224 (4): `{ "m": if c then { .. } else null }` stored the boxed `if` value raw in the
    // nullable-record slot `m: M | Null` (crash on release / read).
    let output = run_rc_strict(r#"import { print } from "std/io"
type M = { "line": Int32 }
type R = { "k": "r", "m": M | Null }
val mk = (d: Int32): R => { "k": "r", "m": if d > 0 then { "line": d } else null }
print(mk(3))
print(mk(0))
val r = mk(2)
print(r["m"]["line"])
"#);
    assert_eq!(output, vec![r#"{"k": "r", "m": {"line": 3}}"#, r#"{"k": "r", "m": null}"#, "2"]);
}

// #251: `reduce` with a `[]` seed appending into a `(R | Null)[]` accumulator returned an array
// already freed by the accumulator box's release (RC elision paired a Coerce alias's Retain/Release
// across the source box's Release).
#[test]
fn test_reduce_empty_seed_append_nullable_record_accumulator() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { reduce } from "std/iter"
import { length, append } from "std/array"
type R = { "v": Int32 }
val f = (i: Int32): Int32 =>
  val c: (R | Null)[] = [{ "v": i }, null, { "v": 2 }]
  return length(reduce(c, [], (acc: (R | Null)[], x: R | Null) => append(acc, x)))
val g = (i: Int32): Int32 =>
  val c: (Int32 | Null)[] = [i, null, 2]
  return length(reduce(c, [], (acc: (Int32 | Null)[], x: Int32 | Null) => append(acc, x)))
print(f(1))
print(g(1))
"#);
    assert_eq!(output, vec!["3", "3"]);
}

// #264: `mapValues` over a `{ String: Record }` map passed a boxed `V | Null` read to the callback
// where a sealed record pointer was expected (null-pointer deref).
#[test]
fn test_map_values_over_record_map() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { mapValues } from "std/object"
type Row = { "name": String, "pay": Int32 }
val m: { String: Row } = { "a": { "name": "a", "pay": 10 }, "b": { "name": "b", "pay": 20 } }
print(m.mapValues(r => r["pay"]))
print(m.mapValues(r => r))
print(m.mapValues(r => r["name"]))
"#);
    assert_eq!(output, vec![
        r#"{"a": 10, "b": 20}"#,
        r#"{"a": {"name": "a", "pay": 10}, "b": {"name": "b", "pay": 20}}"#,
        r#"{"a": "a", "b": "b"}"#,
    ]);
}

// #269 / #271: `O[]` (O has a nullable-record field) is a packed sealed array, so a stored element
// ALIASES the record and a chained `arr[i]["f"]["g"]` reads the raw nullable slot.
#[test]
fn test_nullable_record_field_in_array_chained_read_and_alias() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { push } from "std/array"
type In = { "a": Int32, "b": String }
type O = { "v": Int32, "in": In | Null }
type T = { "v": Int32, "l": T | Null }
val o: O = { "v": 1, "in": { "a": 5, "b": "x" } }
val ws: O[] = [o]
print(ws[0]["in"]["a"])
print(ws[0]["in"])
print(ws)
val t2: T = { "v": 1, "l": { "v": 2, "l": null } }
val ts: T[] = [t2]
print(ts[0]["l"]["v"])
print((ts[0]["l"] ?? t2)["v"])
val x = ts[0]["l"]
print(x == null)
print(x["v"])
val o2: O = { "v": 1, "in": null }
val os: O[] = [o2]
o2["v"] = 5
print(os[0]["v"])
val t: T = { "v": 1, "l": null }
val tl: T[] = [t]
t["v"] = 5
print(tl[0]["v"])
os[0]["v"] = 9
print(o2["v"])
var arr: O[] = []
arr.push(o2)
o2["v"] = 11
print(arr[0]["v"])
"#);
    assert_eq!(
        output,
        vec![
            "5",
            r#"{"a": 5, "b": "x"}"#,
            r#"[{"v": 1, "in": {"a": 5, "b": "x"}}]"#,
            "2",
            "2",
            "false",
            "2",
            "5",
            "5",
            "9",
            "11",
        ]
    );
}

// #266: indexing a field directly on a `R | Null` call / if / match result.
#[test]
fn test_index_field_on_nullable_record_call_result() {
    let output = run_rc_strict(r#"import { print } from "std/io"
type N = { "v": Int32, "name": String }
type Tree = { "v": Int32, "l": Tree | Null }
val n: N = { "v": 1, "name": "x" }
val g = (): N | Null => n
val h = (c: Boolean): N | Null => if c then n else null
val mk = (f: () => N | Null): () => N | Null => f
print(g()["v"])
print(g()["name"])
print(h(true)["v"])
print(h(false)["v"])
print(mk(g)()["v"])
val c = true
print((if c then g() else null)["v"])
print((match c
  is true => g()
  else => null)["v"])
val t: Tree = { "v": 1, "l": { "v": 2, "l": null } }
val gt = (): Tree | Null => t
print(gt()["v"])
print(gt()["l"]["v"])
print(gt()["l"]["l"])
"#);
    assert_eq!(output, vec!["1", "x", "1", "null", "1", "1", "1", "1", "2", "null"]);
}

// #265: `fromJson` / `is` into a record with a nullable field AND a sealed-record-array field.
#[test]
fn test_from_json_nullable_field_with_record_array_field() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { fromJson } from "std/json"
import { length } from "std/array"
type Pt = { "x": Float64, "y": Float64 }
type C = { "pts": Pt[], "w": String | Null }
val j: AnyVal = { "pts": [{ "x": 1.0, "y": 2.0 }], "w": null }
val c = C.fromJson(j)
match c
  is Error => print("err")
  is C => print(c["pts"][0]["x"])
match j
  is C => print(j["pts"][0]["y"])
  else => print("no")
// reading the field twice (no in-place mutation of the shared input)
print(c["pts"][0]["y"])
print(c["pts"].length())
match j
  is C => print(j["pts"][0]["x"])
  else => print("no")
"#);
    assert_eq!(output, vec!["1.0", "2.0", "2.0", "1", "1.0"]);
}

// Packed `O[]` / self-recursive `T[]` built from boxed (AnyVal / fromJson) elements; the named
// descriptor's nested row must be non-NULL for the nullable-record slot.
#[test]
fn test_packed_nullable_record_array_from_boxed_elements() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { push } from "std/array"
import { fromJson } from "std/json"
type In = { "a": Int32 }
type O = { "v": Int32, "in": In | Null }
type OA = O[]
type T = { "v": Int32, "l": T | Null }
val j: AnyVal = { "v": 1, "in": { "a": 5 } }
val r = O.fromJson(j)
var acc: O[] = []
match r
  is O => acc.push(r)
  else => print("no")
print(acc)
val k: AnyVal = [{ "v": 1, "in": { "a": 5 } }, { "v": 2, "in": null }]
val ra = OA.fromJson(k)
match ra
  is Error => print("err")
  is OA =>
    print(ra[0]["in"]["a"])
    var acc2: O[] = []
    acc2.push(ra[1])
    acc2.push(ra[0])
    print(acc2)
val tj: AnyVal = { "v": 1, "l": { "v": 2, "l": null } }
var tacc: T[] = []
match tj
  is T => tacc.push(tj)
  else => print("no")
print(tacc[0]["l"]["v"])
print(tacc)
"#);
    assert_eq!(
        output,
        vec![
            r#"[{"v": 1, "in": {"a": 5}}]"#,
            "5",
            r#"[{"v": 2, "in": null}, {"v": 1, "in": {"a": 5}}]"#,
            "2",
            r#"[{"v": 1, "l": {"v": 2, "l": null}}]"#,
        ]
    );
}

// A callee that pushes into a packed record array through a generic `T[]` / `AnyVal[]` param must
// mutate the CALLER's array (no throwaway copy), and `concat` over packed record arrays must box
// the elements (not copy raw packed slots). Plain packable record `P`, nullable-record `O`, and the
// self-recursive `T`.
#[test]
fn test_push_and_concat_over_packed_record_arrays() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { push } from "std/array"
import { concat } from "std/iter"
type In = { "a": Int32 }
type P = { "v": Int32, "w": String }
type O = { "v": Int32, "in": In | Null }
type T = { "v": Int32, "l": T | Null }
val p1: P = { "v": 1, "w": "a" }
val p2: P = { "v": 2, "w": "b" }
val o1: O = { "v": 1, "in": { "a": 5 } }
val o2: O = { "v": 2, "in": null }
val t1: T = { "v": 1, "l": null }
val t2: T = { "v": 2, "l": t1 }
val gpush = <E>(xs: E[], x: E): Null =>
  xs.push(x)
  null
val ppush = <E>(xs: E[], x: E): Null =>
  xs.push(x)
  null
val ps: P[] = [p1]
gpush(ps, p2)
print(ps)
val ps2: P[] = [p1]
ppush(ps2, p2)
print(ps2)
print(concat([p1], [p2]))
val os: O[] = [o1]
gpush(os, o2)
print(os)
val os2: O[] = [o1]
ppush(os2, o2)
print(os2)
print(concat([o1], [o2]))
val ts: T[] = [t1]
gpush(ts, t2)
print(ts)
val ts2: T[] = [t1]
ppush(ts2, t2)
print(ts2)
print(concat([t1], [t2]))
"#);
    let p = r#"[{"v": 1, "w": "a"}, {"v": 2, "w": "b"}]"#;
    let o = r#"[{"v": 1, "in": {"a": 5}}, {"v": 2, "in": null}]"#;
    let t = r#"[{"v": 1, "l": null}, {"v": 2, "l": {"v": 1, "l": null}}]"#;
    assert_eq!(output, vec![p, p, p, o, o, o, t, t, t]);
}

/// #274: an arm whose type test admits Null, or a plain binding on an `AnyVal` field, does not
/// cover its variant (lowering still requires the key to be present).
#[test]
fn test_structural_is_arm_nullable_and_anyval_do_not_cover() {
    let err = run_expect_err(r#"import { print } from "std/io"
type N = Int32 | Null
type U = { "n": N } | { "s": String }
val f = (w: U): String =>
  return match w
    is { "n": N } => "n"
    is { "s": String } => "s"
print(f({ "s": "x" }))
"#);
    assert!(err.contains("non-exhaustive match"), "{err}");
    let err = run_expect_err(r#"import { print } from "std/io"
type U = { "a": AnyVal } | { "s": String }
val f = (w: U): String =>
  return match w
    is { "a": a } => "a"
    is { "s": s } => s
print(f({ "s": "x" }))
"#);
    assert!(err.contains("non-exhaustive match"), "{err}");
}

#[test]
fn test_merge_of_sealed_record_maps_keeps_values() {
    // #273: `merge` stored the raw sealed struct pointer into the result map as if it were a boxed
    // value (garbage numbers instead of the records).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { merge } from "std/object"
type Row = { "name": String, "pay": Int32 }
val m: { String: Row } = { "a": { "name": "a", "pay": 10 }, "b": { "name": "b", "pay": 20 } }
val n: { String: Row } = { "b": { "name": "bb", "pay": 21 }, "c": { "name": "c", "pay": 30 } }
print(m.merge(n))
"#);
    assert_eq!(output, vec![r#"{"a": {"name": "a", "pay": 10}, "b": {"name": "bb", "pay": 21}, "c": {"name": "c", "pay": 30}}"#]);
}

/// Stage 3: two modules that each declare a same-named recursive sum `Expr` with DIFFERENT layouts
/// (the sum-alias registry collision, PERFORMANCE.md § Nullable sum children) stay correct on a warm build as well as a cold one.
#[test]
fn test_same_named_sums_in_two_imports_cold_and_warm() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_declid2_{}", id));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(&dir);
    fs::write(dir.join("a.lin"), r#"export type Expr = { "k": "num", "v": Int32 } | { "k": "add", "l": Expr, "r": Expr }
export val num = (v: Int32): Expr => { "k": "num", "v": v }
export val add = (l: Expr, r: Expr): Expr => { "k": "add", "l": l, "r": r }
export val evalA = (e: Expr): Int32 =>
  return match e
    is { "k": "num", "v": v } => v
    is { "k": "add", "l": l, "r": r } => evalA(l) + evalA(r)
"#).unwrap();
    fs::write(dir.join("b.lin"), r#"export type Expr = { "k": "lit", "n": String } | { "k": "cat", "l": Expr | Null, "r": Expr | Null }
export val lit = (n: String): Expr => { "k": "lit", "n": n }
export val cat = (l: Expr, r: Expr): Expr => { "k": "cat", "l": l, "r": r }
export val evalB = (e: Expr): String =>
  return match e
    is { "k": "lit", "n": n } => n
    is { "k": "cat", "l": l, "r": r } => "(${if l != null then evalB(l) else "-"}${if r != null then evalB(r) else "-"})"
"#).unwrap();
    let main = dir.join("main.lin");
    fs::write(&main, r#"import { print } from "std/io"
import { Expr as EA, num, add, evalA } from "./a"
import { Expr as EB, lit, cat, evalB } from "./b"

val which = (x: EA | EB): String =>
  return match x
    is EA => "a"
    is EB => "b"
print(which(add(num(1), num(2))))
print(which(cat(lit("x"), lit("y"))))
print(evalA(add(num(1), add(num(2), num(3)))))
print(evalB(cat(lit("x"), cat(lit("y"), lit("z")))))
"#).unwrap();
    let bin = dir.join("main_bin");
    for pass in ["cold", "warm"] {
        let out = lin_cmd()
            .args(["build", main.to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .unwrap();
        assert!(out.status.success(), "{pass}: {}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
        let run_out = Command::new(&bin).output().unwrap();
        let stdout = String::from_utf8_lossy(&run_out.stdout);
        assert_eq!(stdout.lines().collect::<Vec<_>>(), vec!["a", "b", "6", "(x(yz))"], "{pass}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// `M | Null -> M` narrowing must not treat a box holding a SEALED RECORD (`TAG_RECORD`, an `AnyVal`
/// that was a packed struct) as a `LinMap`: only a `TAG_MAP` box is a bare unbox, anything else is
/// materialised by `lin_to_map`. Runs under ASan in CI (a mis-read is a misaligned/garbage map).
#[test]
fn test_map_null_narrowing_of_boxed_record_materialises_a_map() {
    let out = run(r##"import { print } from "std/io"
import { keys } from "std/object"
import { fromJson } from "std/json"
type Q = { "a": Int32, "b": Int32 }
val q: Q = { "a": 1, "b": 2 }
val j: AnyVal = q
val f = (mm: { String: Int32 } | Null): Int32 =>
  val m = mm ?? {}
  print(keys(m))
  return m["a"] ?? 0
print(f(j))
// An AnyVal record reaches a record with a typed optional field only through a decode (ADR-021).
type G = { "x": { String: Int32 } | Null }
val g = (o: G): Int32 =>
  val m = o["x"] ?? {}
  return m["b"] ?? 0
val w: AnyVal = { "x": q }
val gw = fromJson(G, w)
match gw
  is Error => print("decode error")
  else => print(g(gw))
val real: { String: Int32 } = { "a": 7 }
print(f(real))
"##);
    assert_eq!(out, vec![r#"["a", "b"]"#, "1", "2", r#"["a"]"#, "7"]);
}

/// An `AnyVal[]` literal of calls that return a self-referential (`Named`) record: that is a raw
/// pointer, not a box, so the literal must not free it as a shell.
#[test]
fn test_anyval_array_literal_of_named_record_calls() {
    let out = run(r##"import { print } from "std/io"
import { length } from "std/array"
import { toString } from "std/string"

type N = { "v": Int32, "next": N | Null }
val mk = (i: Int32): N => { "v": i, "next": null }
val a: AnyVal[] = [mk(1), mk(2), mk(3)]
print(length(a).toString())
print(a[1]["v"].toString())
"##);
    assert_eq!(out, vec!["3", "2"]);
}

#[test]
fn test_entry_imported_back_read_before_definition_string_record_var() {
    // #298 review: an importer reaching an entry `val`/`var` BEFORE `main` has run its definition
    // must trigger that definition (once), not read an uninitialised global.
    let main_src = "import { print } from \"std/io\"\n\
        import { describe, rec, cnt } from \"./b\"\n\
        print(describe())\n\
        print(rec())\n\
        print(cnt())\n\
        print(cnt())\n\
        export val greeting = \"hi ${8080}\"\n\
        export type P = { \"a\": Int32, \"s\": String }\n\
        export val p: P = { \"a\": 3, \"s\": \"x\" }\n\
        var counter = 40\n\
        export val bumpc = (): Int32 =>\n\
        \x20 counter = counter + 1\n\
        \x20 return counter\n";
    let b_src = "import { greeting, p, bumpc } from \"./main\"\n\
        export val describe = (): String => greeting\n\
        export val rec = (): String => \"${p[\"s\"]}${p[\"a\"]}\"\n\
        export val cnt = (): Int32 => bumpc()\n";
    let out = run_entry_cycle("lazy", main_src, b_src);
    assert_eq!(out.lines().collect::<Vec<_>>(), vec!["hi 8080", "x3", "41", "42"], "{out}");
}

#[test]
fn test_entry_imported_back_destructure_is_lazily_initialised() {
    // #298 review: a top-level destructuring in the entry is initialised lazily too: a lazy `val`
    // read early by the dependency reads `s` and `a`, which must already be bound.
    let main_src = "import { print } from \"std/io\"\n\
        import { early } from \"./b\"\n\
        print(early())\n\
        val src = (): { \"s\": String, \"n\": Int32 } =>\n\
        \x20 print(\"destructuring\")\n\
        \x20 return { \"s\": \"hello\", \"n\": 4 }\n\
        val { \"s\": s, \"n\": n } = src()\n\
        val [a, b] = [10, 20]\n\
        export val msg = \"${s}-${n}-${a + b}\"\n\
        print(msg)\n";
    let b_src = "import { msg } from \"./main\"\n\
        export val early = (): String => msg\n";
    let out = run_entry_cycle("destr", main_src, b_src);
    assert_eq!(out.lines().collect::<Vec<_>>(), vec!["destructuring", "hello-4-30", "hello-4-30"], "{out}");
}

#[test]
fn test_slot_kinds_every_field_class_round_trips_stage8() {
    // Stage 8: one slot classifier (`Codegen::field_slot`) drives every per-field decision. One record
    // with a field of every slot class (scalar widths, string, nullable string/int/bool/array, map,
    // nested and nullable-nested record, AnyVal), written, read, aliased, boxed through
    // AnyVal and back, stored in an array and reordered.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { for } from "std/iter"

type Z = { "z": Int32 }
type ZR = { "b": Int32, "a": Int32 }
type Mix = {
  "s": String,
  "ns": String | Null,
  "i": Int8,
  "ni": Int32 | Null,
  "arr": Int64[],
  "narr": String[] | Null,
  "m": { String: Int32 },
  "inner": Z,
  "ninner": Z | Null,
  "any": AnyVal,
  "u": UInt16,
  "fl": Float32,
  "ok": Boolean | Null
}

val mk = (n: Int32, withNulls: Boolean): Mix =>
  return {
    "s": "s${n}",
    "ns": if withNulls then null else "ns${n}",
    "i": 3i8,
    "ni": if withNulls then null else n,
    "arr": [1i64, 2i64, 7i64],
    "narr": if withNulls then null else ["x", "y"],
    "m": { "k": n },
    "inner": { "z": n },
    "ninner": if withNulls then null else { "z": n + 1 },
    "any": if withNulls then "str" else n,
    "u": 7u16,
    "fl": 1.5f32,
    "ok": if withNulls then null else true
  }

val show = (r: Mix): String =>
  return "${r["s"]} ${r["ns"] ?? "-"} ${r["i"]} ${r["ni"] ?? -1} ${length(r["arr"])} ${length(r["narr"] ?? [])} ${r["m"]["k"]} ${r["inner"]["z"]} ${(r["ninner"] ?? { "z": -1 })["z"]} ${r["any"]} ${r["u"]} ${r["fl"]} ${r["ok"]}"

val a = mk(1, false)
val b = mk(2, true)
print(show(a))
print(show(b))

// array of such records, read back by index, pushed copies share the record
var rows: Mix[] = []
push(rows, a)
push(rows, b)
push(rows, mk(3, false))
rows[1]["s"] = "changed"
rows[0]["ns"] = null
rows[1]["ns"] = "now"
rows[2]["any"] = [1, 2, 3]
print(show(rows[0]))
print(show(rows[1]))
print(toString(rows[2]["any"]))

// by-name round trip through AnyVal
val dyn: AnyVal = a
print(toString(dyn))
val back: Mix = if dyn is Mix then dyn else mk(0, true)
print(show(back))

// field-order permutations of a nested record
val zr: ZR = { "a": 1, "b": 2 }
val zr2: ZR = { "b": 2, "a": 1 }
print(toString(zr == zr2))
var cnt: Int32 = 0
val items: ZR[] = [zr, zr2, { "b": 5, "a": 6 }]
items.for(it => cnt = cnt + it["a"] * 10 + it["b"])
print(toString(cnt))

// reassigning a union-typed (tagged) slot repeatedly, through an alias
val alias = a
alias["any"] = "alias"
print(toString(a["any"]))
alias["ni"] = null
print(toString(a["ni"]))
alias["ni"] = 9
print(toString(a["ni"] ?? 0))
"#);
    assert_eq!(
        output,
        vec![
            r#"s1 ns1 3 1 3 2 1 1 2 1 7 1.5 true"#,
            r#"s2 - 3 -1 3 0 2 2 -1 str 7 1.5 null"#,
            r#"s1 - 3 1 3 2 1 1 2 1 7 1.5 true"#,
            r#"changed now 3 -1 3 0 2 2 -1 str 7 1.5 null"#,
            r#"[1, 2, 3]"#,
            r#"{"s": "s1", "ns": null, "i": 3, "ni": 1, "arr": [1, 2, 7], "narr": ["x", "y"], "m": {"k": 1}, "inner": {"z": 1}, "ninner": {"z": 2}, "any": 1, "u": 7, "fl": 1.5, "ok": true}"#,
            r#"s1 - 3 1 3 2 1 1 2 1 7 1.5 true"#,
            r#"true"#,
            r#"89"#,
            r#"alias"#,
            r#"null"#,
            r#"9"#,
        ]
    );
}

/// Stage 8 review (#325): a record held as a raw nullable pointer written into an anonymous-object
/// (tagged) slot must not be forced to a map as if it were a boxed union, and a field typed as an
/// integer-literal union must release the owned box / fresh conversion result it unboxes.
#[cfg(target_os = "linux")]
#[test]
fn test_field_write_intlit_and_raw_nullable_to_anon_slot_stage8() {
    let out = run_with_vmem_cap_kb(r##"import { print } from "std/io"
import { range, for } from "std/iter"

type Pt = { "x": Int32, "y": Int32 }
type Dice = 1 | 2 | 3
type Holder = { "d": Dice, "inner": { "p": Pt | Null } }

val mk = (i: Int32): Holder => { "d": 2, "inner": { "p": if i % 2 == 0 then { "x": i, "y": 1 } else null } }
val h: Holder = mk(0)
val dyn: AnyVal = 3
var t = 0
range(0, 3000000).for(i =>
  val q: Pt | Null = if i % 2 == 0 then { "x": i, "y": 1 } else null
  h["inner"]["p"] = q
  h["d"] = 1
  t = t + 1
)
print(t)
print(h["d"])
"##, FLAT_NULLABLE_VMEM_CAP_KB);
    assert_eq!(out, vec!["3000000", "1"]);
}

#[test]
fn test_array_element_field_write_every_field_class_326() {
    // #326: `rows[i]["f"] = v` reaches the element for every field class, in a packed array (int-literal-union field) and in an array of a record with a sum-typed field (now packed too).
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { for, range } from "std/iter"

type Pt = { "x": Int32, "y": Int32 }
type Dice = 1 | 2 | 3
type Shape = { "kind": "c", "r": Int32 } | { "kind": "s", "w": Int32, "h": Int32 }

// Packable now (int-literal union field): the element is the shared struct.
type P = { "id": Int32, "name": String, "nick": String | Null, "d": Dice, "pt": Pt, "opt": Pt | Null, "xs": Int32[], "m": { String: Int32 }, "any": AnyVal, "f": (Int32) => Int32 }
// Still a boxed Object[] (sum-typed field): writes must reach the element.
type B = { "id": Int32, "name": String, "nick": String | Null, "d": Dice, "shape": Shape, "pt": Pt, "opt": Pt | Null, "xs": Int32[], "m": { String: Int32 }, "any": AnyVal, "f": (Int32) => Int32 }

val mkP = (n: Int32): P =>
  return { "id": n, "name": "p${n}", "nick": null, "d": 1, "pt": { "x": n, "y": n }, "opt": null, "xs": [n], "m": { "a": n }, "any": n, "f": (x: Int32) => x + n }
val mkB = (n: Int32): B =>
  return { "id": n, "name": "b${n}", "nick": null, "d": 1, "shape": { "kind": "c", "r": n }, "pt": { "x": n, "y": n }, "opt": null, "xs": [n], "m": { "a": n }, "any": n, "f": (x: Int32) => x + n }

var ps: P[] = []
var bs: B[] = []
range(0, 3).for(i =>
  push(ps, mkP(i))
  push(bs, mkB(i))
)

ps[1]["id"] = 10
ps[1]["name"] = "renamed"
ps[1]["nick"] = "nn"
ps[1]["d"] = 3
ps[1]["pt"] = { "x": 7, "y": 8 }
ps[1]["opt"] = { "x": 1, "y": 2 }
ps[1]["xs"] = [4, 5, 6]
ps[1]["m"] = { "z": 9 }
ps[1]["any"] = "str"
ps[1]["f"] = (x: Int32) => x * 100
ps[2]["pt"]["x"] = 55
ps[2]["opt"] = { "x": 3, "y": 3 }
print("${ps[1]["id"]} ${ps[1]["name"]} ${toString(ps[1]["nick"])} ${ps[1]["d"]} ${toString(ps[1]["pt"])} ${toString(ps[1]["opt"])} ${toString(ps[1]["xs"])} ${toString(ps[1]["m"])} ${toString(ps[1]["any"])} ${ps[1]["f"](2)}")
print("${ps[2]["pt"]["x"]} ${toString(ps[2]["opt"])} ${ps[0]["name"]}")

bs[1]["id"] = 10
bs[1]["name"] = "renamed"
bs[1]["nick"] = "nn"
bs[1]["d"] = 3
bs[1]["shape"] = { "kind": "s", "w": 4, "h": 5 }
bs[1]["pt"] = { "x": 7, "y": 8 }
bs[1]["opt"] = { "x": 1, "y": 2 }
bs[1]["xs"] = [4, 5, 6]
bs[1]["m"] = { "z": 9 }
bs[1]["any"] = "str"
bs[1]["f"] = (x: Int32) => x * 100
bs[2]["pt"]["x"] = 55
bs[2]["opt"] = { "x": 3, "y": 3 }
print("${bs[1]["id"]} ${bs[1]["name"]} ${toString(bs[1]["nick"])} ${bs[1]["d"]} ${toString(bs[1]["shape"])} ${toString(bs[1]["pt"])} ${toString(bs[1]["opt"])} ${toString(bs[1]["xs"])} ${toString(bs[1]["m"])} ${toString(bs[1]["any"])} ${bs[1]["f"](2)}")
print("${bs[2]["pt"]["x"]} ${toString(bs[2]["opt"])} ${bs[0]["name"]} ${toString(bs[0]["shape"])}")

// a write through the element is visible through a later read of the same element, and a snapshot read before it is not
val before = bs[0]["name"]
bs[0]["name"] = "after"
print("${before} ${bs[0]["name"]} ${length(bs)}")
"#);
    assert_eq!(
        output,
        vec![
            r#"10 renamed nn 3 {"x": 7, "y": 8} {"x": 1, "y": 2} [4, 5, 6] {"z": 9} str 200"#,
            r#"55 {"x": 3, "y": 3} p0"#,
            r#"10 renamed nn 3 {"kind": "s", "w": 4, "h": 5} {"x": 7, "y": 8} {"x": 1, "y": 2} [4, 5, 6] {"z": 9} str 200"#,
            r#"55 {"x": 3, "y": 3} b0 {"kind": "c", "r": 0}"#,
            r#"b0 after 3"#,
        ]
    );
}

#[test]
fn test_boxed_array_element_chain_writes_and_tag_record_elements_326() {
    // #329 review: in an array that stays boxed, a write through `xs[i]["f"]` and the nested `xs[i]["pt"]["x"]` reaches the element, including an element stored as a boxed TAG_RECORD.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { for, range } from "std/iter"

type Pt = { "x": Int32, "y": Int32 }
type A = { "v": Int32, "name": String, "pt": Pt, "b": Bb | Null }
type Bb = { "w": Int32, "a": A | Null }

val mk = (i: Int32): A => { "v": i, "name": "a${i}", "pt": { "x": i, "y": i }, "b": null }
var xs: A[] = []
range(0, 3).for(i => push(xs, mk(i)))
xs[1]["v"] = 10
xs[1]["name"] = "renamed"
xs[2]["pt"]["x"] = 55
xs[0]["pt"] = { "x": 7, "y": 8 }
print("${xs[1]["v"]} ${xs[1]["name"]} ${xs[0]["name"]}")
print("${toString(xs[2]["pt"])} ${toString(xs[0]["pt"])}")

// a typed record stored into the boxed array through an AnyVal alias (a boxed TAG_RECORD element), then written through
var j: AnyVal = xs
j[0] = mk(40)
xs[0]["v"] = 41
xs[0]["pt"]["y"] = 42
print("${xs[0]["v"]} ${toString(xs[0]["pt"])}")
"#);
    assert_eq!(
        output,
        vec![
            r#"10 renamed a0"#,
            r#"{"x": 55, "y": 2} {"x": 7, "y": 8}"#,
            r#"41 {"x": 40, "y": 42}"#,
        ]
    );
}

/// #367: a nullable-record `val` initialised from a literal and used on BOTH arms of
/// `if v == null then v else v` (or the equivalent `match`), and the boundary fuzzer's `widen`
/// shape (seeds 5010 / 5025: `match u is Null => prev else => u` where `prev` and `u` are the same
/// value). The packed `MakeObject` temp feeds the join as the narrowed-to-Null arm while the other
/// arm Coerces it to the nullable form; the carry-class join used to widen the MakeObject's repr
/// (debug: declared-vs-resolved panic; release: garbage + SEGV in `drop_rec`).
#[test]
fn test_nullable_record_same_value_on_both_arms_of_null_join() {
    let src = r#"import { print } from "std/io"
type P = { "x": Int32, "name": String }
val viaIf = (): Null =>
  val v0: P | Null = { "x": 2, "name": "q" }
  val v3: P | Null = if v0 == null then v0 else v0
  print(v3["x"])
  null
val viaMatch = (): Null =>
  val u: P | Null = { "x": 3, "name": "r" }
  val v: P | Null = match u
    is Null => u
    else => u
  print(v["x"])
  null
val widen = (): Null =>
  val prev: P = { "x": 4, "name": "s" }
  val u: P | Null = prev
  val next: P = match u
    is Null => prev
    else => u
  print(next["x"])
  print(prev["name"])
  null
val reverse = (): Null =>
  val prev: P = { "x": 5, "name": "t" }
  val u: P | Null = prev
  val next: P = if u == null then prev else u
  print(next["x"])
  null
viaIf()
viaMatch()
widen()
reverse()
"#;
    let want: Vec<String> = ["2", "3", "4", "s", "5"].iter().map(|s| s.to_string()).collect();
    // No `LIN_VERIFY_RC=exact` and no leak detector: the exact verifier and LeakSanitizer both
    // report these shapes (also in their parameter form, which this fix does not touch) for a
    // separate lowering-level retain/release imbalance on a phi whose two arms are one value
    // (#377; see the `#[ignore]`d `_exact_and_leaks` variant below).
    let ws = workspace_root();
    // A boxed producer (a `MakeObject` with a spread) must not be split off as a packed record, and a
    // boxed union-receiver `Index` returning `Addr | Null` must not be pulled into NullableRecord.
    let src2 = r#"import { print } from "std/io"
type P = { "x": Int32, "name": String }
type Addr = { "street": String }
type NP = { "name": String, "addr": Addr | Null }
type Err = { "error": String }
val spread = (): Null =>
  val base: P = { "x": 1, "name": "b" }
  val u: P | Null = { ...base, "x": 2 }
  val v: P | Null = match u
    is Null => u
    else => u
  print(v["x"])
  null
val viaIndex = (person: NP | Err): Null =>
  val v: Addr | Null = null
  val w: Addr | Null = if v == null then v else person["addr"]
  print(w == null)
  null
spread()
viaIndex({ "name": "n", "addr": { "street": "main" } })
// (the `if a == null then a else person["addr"]` shape over a packed `a` is #384)
"#;
    let want2: Vec<String> = ["2", "true"].iter().map(|s| s.to_string()).collect();
    for (src, want) in [(src, want), (src2, want2)] {
        for asan in [false, true] {
            if asan && !leak_runtime::fresh_asan_runtime().is_some() {
                eprintln!("skipped: ASan runtime not built (scripts/build-asan-runtime.sh)");
                continue;
            }
            let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
            let src_path = ws.join(format!("target/lin_test_{}.lin", id));
            let bin_path = ws.join(format!("target/lin_test_{}", id));
            fs::write(&src_path, src).unwrap();
            let mut cmd = lin_cmd();
            if asan {
                cmd.env("LIN_SANITIZE", "address").env_remove("LIN_RUNTIME_LIB");
            }
            let compile = cmd
                .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
                .current_dir(&ws)
                .output()
                .expect("failed to invoke lin binary — run `cargo build -p lin` first");
            let _ = fs::remove_file(&src_path);
            assert!(
                compile.status.success(),
                "build failed (asan={asan}):\nstderr: {}",
                String::from_utf8_lossy(&compile.stderr)
            );
            let out = std::process::Command::new(&bin_path)
                .env("ASAN_OPTIONS", "detect_leaks=0")
                .output()
                .expect("failed to run binary");
            let _ = fs::remove_file(&bin_path);
            assert!(
                out.status.success(),
                "binary failed (asan={asan}): {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let got: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.to_string()).collect();
            assert_eq!(got, want, "asan={asan}");
        }
    }

}

/// Review of #358: an open-record `P | Null` field read through an `AnyVal` key (the checker accepts any non-numeric key on an open
/// record; codegen projects the same way for every one). One shared predicate (`rc_exact::open_object_key_ty`) gates the lowering,
/// the repr seed and the exact model: `w[k]` used to leak the record and `w[k]["x"]` misread the struct. Output checked,
/// ASan + leak detector.
#[test]
fn test_open_record_nullable_field_read_with_an_anyval_key() {
    const SRC: &str = r#"import { print, args } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { range, for } from "std/iter"

type P = { "x": Int32, "name": String }
val wrap = <T>(x: T): { "v": T } => { "v": x }

val body = (i: Int32): Null =>
  val v0: P | Null = { "x": 2, "name": "q" }
  val w = wrap(v0)
  val k: AnyVal = "v"
  val r = w[k]
  val r2 = w[k]["x"]
  print(toString(r2))
  null

val reps = if length(args()) == 0 then 1 else length(args()[0])
range(0, reps).for(i => body(i))
"#;
    let want = vec!["2".to_string()];
    assert_eq!(run_asan_case(SRC, false, false).expect("build"), want);
    if let Some(out) = run_asan_case(SRC, true, true) {
        assert_eq!(out, want, "asan");
    }
}

/// #375 review: the record split must only fire when BOTH sides are confirmed after seeding. A boxed
/// union-receiver `Index` result (`person["addr"]`) meeting a packed record across a phi, in either
/// direction, must be converted, never read as a raw pointer.
#[test]
fn test_packed_record_meets_boxed_nullable_record_across_phi() {
    let src = r#"import { print } from "std/io"
type Addr = { "street": String }
type NP = { "name": String, "addr": Addr | Null }
type Err = { "error": String }
val reverse = (person: NP | Err): Null =>
  val prev: Addr = { "street": "prev" }
  val u: Addr | Null = person["addr"]
  val next: Addr = if u == null then prev else u
  print(next["street"])
  null
val forward = (person: NP | Err): Null =>
  val a: Addr | Null = { "street": "a" }
  val w: Addr | Null = match a
    is Null => person["addr"]
    else => a
  match w
    is Null => print("null")
    else => print(w["street"])
  null
val forward2 = (person: NP | Err): Null =>
  val a: Addr | Null = null
  val w: Addr | Null = match a
    is Null => person["addr"]
    else => a
  match w
    is Null => print("null")
    else => print(w["street"])
  null
// #384: the packed literal is on the narrowed-to-Null arm, the boxed union-receiver read on the other.
val viaIf = (person: NP | Err): Null =>
  val a: Addr | Null = { "street": "s" }
  val w: Addr | Null = if a == null then a else person["addr"]
  match w
    is Null => print("null")
    else => print(w["street"])
  null
// The read as a call argument and through a binding (it used to be a box read as a raw pointer).
val show = (a: Addr | Null): Null =>
  match a
    is Null => print("null")
    else => print(a["street"])
  null
val asArg = (person: NP | Err): Null =>
  show(person["addr"])
  val w: Addr | Null = person["addr"]
  show(w)
  null
// A chained read off the raw nullable struct (the offset path, not a box read as a raw pointer).
val chain = (person: NP | Err): Null =>
  print(person["addr"]["street"])
  null
reverse({ "name": "n", "addr": { "street": "main" } })
forward({ "name": "n", "addr": { "street": "main" } })
forward2({ "name": "n", "addr": { "street": "main" } })
viaIf({ "name": "n", "addr": { "street": "main" } })
viaIf({ "name": "n", "addr": null })
asArg({ "name": "n", "addr": { "street": "main" } })
asArg({ "name": "n", "addr": null })
chain({ "name": "n", "addr": { "street": "main" } })
chain({ "name": "n", "addr": null })
"#;
    let want: Vec<String> = ["main", "a", "main", "main", "null", "main", "main", "null", "null", "main", "null"].iter().map(|s| s.to_string()).collect();
    for asan in [false, true] {
        // Exact ownership verifier and (under ASan) the leak detector: the union-receiver read is a fresh +1 raw nullable struct.
        let ws = workspace_root();
        if asan && !leak_runtime::fresh_asan_runtime().is_some() {
            continue;
        }
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let src_path = ws.join(format!("target/lin_test_{}.lin", id));
        let bin_path = ws.join(format!("target/lin_test_{}", id));
        fs::write(&src_path, src).unwrap();
        let mut cmd = lin_cmd();
        cmd.env("LIN_VERIFY_RC", "exact");
        if asan {
            cmd.env("LIN_SANITIZE", "address").env_remove("LIN_RUNTIME_LIB");
        }
        let compile = cmd
            .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin binary");
        let _ = fs::remove_file(&src_path);
        assert!(compile.status.success(), "build failed (asan={asan}): {}", String::from_utf8_lossy(&compile.stderr));
        let out = std::process::Command::new(&bin_path)
            .env("ASAN_OPTIONS", if asan { "detect_leaks=1" } else { "detect_leaks=0" })
            .output()
            .expect("failed to run binary");
        let _ = fs::remove_file(&bin_path);
        assert!(out.status.success(), "binary failed (asan={asan}): {}", String::from_utf8_lossy(&out.stderr));
        let got: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.to_string()).collect();
        assert_eq!(got, want, "asan={asan}");
    }
}

// ADR-031: `sortBy` keys must be orderable. An object key (or an array of objects) would compare
// equal to every other key at runtime and silently keep the input order, so it is a compile error.
#[test]
fn test_sortby_object_key_is_compile_error() {
    let err = run_expect_err(r#"import { sortBy } from "std/array"
type P = { "name": String, "meta": { "age": Int32 } }
val ps: P[] = [{ "name": "a", "meta": { "age": 1 } }]
val s = ps.sortBy(p => p["meta"])
"#);
    assert!(err.contains("sortBy key must be a number, string, boolean or array"), "{}", err);

    let err = run_expect_err(r#"import { sortBy } from "std/array"
val ps = [{ "name": "a" }, { "name": "b" }]
val s = sortBy(ps, p => [p])
"#);
    assert!(err.contains("sortBy key must be a number, string, boolean or array"), "{}", err);

    // A full call written with a trailing comma is checked too.
    let err = run_expect_err(r#"import { sortBy } from "std/array"
val ps = [{ "name": "a" }, { "name": "b" }]
val s = sortBy(ps, p => p,)
"#);
    assert!(err.contains("sortBy key must be a number, string, boolean or array"), "{}", err);
}

// std/object `invert` is an overload set over the map's VALUE type (one member per valid key type:
// String + the integer families), so inverting a map whose values cannot be keys is a compile-time
// `no matching overload`, not a runtime failure.
#[test]
fn test_object_invert_rejects_non_key_value_type() {
    let (ok, output) = check_source(r#"import { invert } from "std/object"
val tags: { String: Int32[] } = { "a": [1] }
val inv = tags.invert()
"#);
    assert!(!ok, "expected a type error inverting a map with Int32[] values, got Ok");
    assert!(output.contains("no matching overload"), "expected `no matching overload`, got:\n{}", output);

    let (ok, output) = check_source(r#"import { invert } from "std/object"
val m: { String: Float64 } = { "a": 1.5 }
val inv = m.invert()
"#);
    assert!(!ok, "expected a type error inverting a map with Float64 values, got Ok");
    assert!(output.contains("no matching overload"), "expected `no matching overload`, got:\n{}", output);
}

/// #455: `match x is R` over a sum-eligible record union fell back to the schema walk with the raw
/// `SumNode` (not a boxed `TaggedVal*`) when a member held an `AnyVal` field / `Fail[]`, so a real
/// `TestPass` reported "expected an object"; and a required `AnyVal` field holding `null` was
/// reported as a missing field.
#[test]
fn test_is_record_with_anyval_fields_matches_in_unions() {
    let src = r#"import { print } from "std/io"
import { fromJson } from "std/json"
type Fail = { "type": "fail", "message": String, "expected": AnyVal, "actual": AnyVal }
type TestPass = { "type": "pass", "name": String, "ms": Int64 }
type TestFail = { "type": "fail", "name": String, "failures": Fail[], "ms": Int64 }
type TestSkip = { "type": "skip", "name": String }
type TestResult = TestPass | TestFail | TestSkip
val q: TestResult = { "type": "pass", "name": "x", "ms": 1 }
match q
  is TestPass => print("q is TestPass")
  else => print("q neither")
val f: TestResult = { "type": "fail", "name": "x", "failures": [{ "type": "fail", "message": "m", "expected": 1, "actual": null }], "ms": 1 }
match f
  is TestFail => print("f is TestFail")
  else => print("f neither")
val s: TestResult = { "type": "skip", "name": "x" }
match s
  is TestSkip => print("s is TestSkip")
  is TestPass => print("s is TestPass??")
  else => print("s neither")
type T1 = { "type": "pass", "name": String }
type T2 = { "type": "fail", "v": AnyVal }
type U = T1 | T2
val r: U = { "type": "fail", "v": null }
match r
  is T2 => print("r is T2")
  else => print("r neither")
val p: U = { "type": "pass", "name": "x" }
match p
  is T2 => print("p is T2??")
  else => print("p neither")
type SA = { "type": "fail", "name": String }
val sa: SA = { "type": "fail", "name": "x" }
val ja: AnyVal = sa
match ja
  is T2 => print("sealed SA is T2??")
  else => print("sealed SA neither")
val jm: AnyVal = { "type": "fail", "v": null }
match jm
  is T2 => print("map is T2")
  else => print("map neither")
match fromJson(T2, jm)
  is T2 => print("fromJson decodes")
  else => print("fromJson rejects")
"#;
    let expected = vec![
        "q is TestPass", "f is TestFail", "s is TestSkip", "r is T2", "p neither", "sealed SA neither", "map is T2",
        "fromJson decodes",
    ];
    assert_eq!(run(src), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

// #486: record field names are immortal constants inside the descriptors, so packing a record into
// a recursive-alias array (`pack_named_payload_from_map`) and printing it allocates nothing per call.
#[test]
fn test_record_field_names_are_descriptor_constants_no_per_call_alloc() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ push }} from "std/array"
import {{ range, for }} from "std/iter"

type L = {{ "v": Int32, "next": L | Null }}

val once = (i: Int32): String =>
  val r: L = {{ "v": i, "next": null }}
  var ls: L[] = []
  push(ls, r)
  return toString(ls)

range(0, {n}).for(i => once(i))
print(once(7))
"#);
    assert_eq!(run(&prog(3)), vec!["[{\"v\": 7, \"next\": null}]"]);
    assert_no_per_call_leak(prog, "descriptor_field_names");
}

// #492 / ADR-021: an OPEN record type (an unsealed `{}` annotation, an anonymous-record parameter)
// may be a widened view of a record that carries a field of ANOTHER type, so it must not fill a
// missing optional field of a target record: `f(e)` used to read the String "hello" as an Int32.
#[test]
fn test_open_record_does_not_fill_a_missing_optional_field() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
val f = (m: { "a": Int32 | Null }): Int32 => m["a"] ?? 0
val e: {} = { "a": "hello" }
print(toString(f(e)))
"#);
    assert!(err.contains(r#"Argument 1 has type {}, expected { "a": Int32 | Null }"#), "unexpected error: {err}");
    assert!(err.contains("open record type"), "missing explanation: {err}");
    // The same hole through an anonymous-record parameter (open, ADR D3a).
    let err2 = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
val f = (m: { "a": Int32 | Null }): Int32 => m["a"] ?? 0
val h = (m: { "b": Int32 }): Int32 => f(m)
print(toString(h({ "a": "x", "b": 1 })))
"#);
    assert!(err2.contains(r#"Argument 1 has type { "b": Int32 }, expected { "a": Int32 | Null }"#), "unexpected error: {err2}");
}

// #505 review: an EMPTY named record (`type E = {}`) resolves sealed but is never packed (a packed
// struct needs a field), so it is an open boxed object that may carry extra fields: not exact.
// Covers a binding, a return annotation, and the hint naming the value's real fields.
#[test]
fn test_empty_named_record_does_not_fill_a_missing_optional_field() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
type E = {}
type P = { "a": Int32 | Null }
val f = (p: P): Int32 => p["a"] ?? 0
val e: E = { "a": "hello" }
print(toString(f(e)))
"#);
    assert!(err.contains("Argument 1 has type E, expected P"), "unexpected error: {err}");
    assert!(err.contains("open record type"), "missing explanation: {err}");
    let err2 = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
type E = {}
type P = { "a": Int32 | Null }
val f = (p: P): Int32 => p["a"] ?? 0
val g = (o: {}): E => o
print(toString(f(g({ "a": "hello" }))))
"#);
    assert!(err2.contains("Argument 1 has type E, expected P"), "unexpected error: {err2}");
    let err3 = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
type P = { "a": Int32 | Null, "b": Int32 }
val f = (p: P): Int32 => p["a"] ?? 0
val g = (m: { "b": Int32 }): Int32 => f(m)
print(toString(g({ "b": 1 })))
"#);
    assert!(err3.contains(r#"`{ "b": v["b"] }`"#), "hint should list the value's fields: {err3}");
}

// #505 review: an `AnyVal` into a record needing a structured decode points at `T.fromJson` / `is`.
#[test]
fn test_anyval_into_record_hints_fromjson() {
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"
type Opts = { "a": Int32 | Null }
val f = (p: Opts): Int32 => p["a"] ?? 0
val j: AnyVal = { "a": 1 }
print(toString(f(j)))
"#);
    assert!(err.contains("Argument 1 has type AnyVal, expected Opts"), "unexpected error: {err}");
    assert!(err.contains("`Opts.fromJson(v)`") && err.contains("`match v is Opts"), "missing hint: {err}");
}

// #505 review (ADR-021): sources that are NOT exact must not fill a missing optional field.
// Each of these compiled on the first version of the fix and read the String "hello" as an Int32.
#[test]
fn test_inexact_record_sources_do_not_fill_a_missing_optional_field() {
    let pre = r#"import { print } from "std/io"
import { toString } from "std/string"
val e: {} = { "a": "hello" }
"#;
    let cases: [(&str, &str); 5] = [
        // A spreading literal copies an open value's fields, so it is not exact.
        (r#"type T = { "a": Int32 | Null }
val p: T = { ...e }
print(toString(p["a"] ?? 0))
"#, "Expected type T, got {}"),
        (r#"val f = (m: { "a": Int32 | Null } | Null): Int32 => if m == null then 0 else m["a"] ?? 0
print(toString(f({ ...e })))
"#, "Argument 1 has type {}"),
        // Exactness covers only the literal itself, not a value nested in it (a map value here).
        (r#"val f = (m: { String: { "a": Int32 | Null } } | Null): Int32 => 0
val k = "key"
print(toString(f({ [k]: e })))
"#, "Argument 1 has type { String: {} }"),
        // A destructuring `...rest` is an untyped (AnyVal) record that keeps the source's extra fields.
        (r#"val f = (m: { "a": Int32 | Null }): Int32 => m["a"] ?? 0
val w = (o: { "x": Int32 }): Int32 =>
  val { "x": x, ...rest } = o
  return f(rest) + x
print(toString(w({ "x": 1, "a": "hello" })))
"#, "Argument 1 has type AnyVal"),
        // The open-record hint suggests copying into a literal.
        (r#"val f = (m: { "a": Int32 | Null }): Int32 => m["a"] ?? 0
print(toString(f(e)))
"#, "Copy it into a record literal"),
    ];
    for (body, want) in cases {
        let err = run_expect_err(&format!("{pre}{body}"));
        assert!(err.contains(want), "expected `{want}` in: {err}");
    }
}

/// #490: a reordered (or wider) sealed record merged with `null` by an `if` / `match` is typed
/// `PtR | Null`; returning it as `Pt | Null` must re-project it into `Pt`'s layout. The nullable-record
/// re-projection compared the two field maps with `!=`, which ignores ORDER, so `pick(true, r)["x"]`
/// read `y`'s slot. Also covers the match form, a wider record, a plain `PtR | Null` parameter, and
/// the exact ownership verifier (it reported the merge as leaked; the re-projected source is now
/// released, and a match merge whose arms all hand it a +1 is owned like an `if`'s).
#[test]
fn test_reordered_nullable_record_through_if_and_match_is_the_same_record() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
type Pt = { "x": Int32, "y": Int32 }
type PtR = { "y": Int32, "x": Int32 }
type Pt3 = { "y": Int32, "x": Int32, "z": Int32 }
val pick = (c: Boolean, r: PtR): Pt | Null => if c then r else null
val pickM = (c: Int32, r: PtR): Pt | Null =>
  return match c
    is 1 => r
    else => null
val wide = (c: Boolean, r: Pt3): Pt | Null => if c then r else null
val pass = (p: PtR | Null): Pt | Null => p
val keepM = (c: Int32, r: PtR): Int32 =>
  val p: PtR | Null = match c
    is 1 => r
    else => null
  return if p == null then 0 else 1
val r: PtR = { "y": 3, "x": 4 }
val r3: Pt3 = { "y": 5, "x": 6, "z": 7 }
print(toString(pick(true, r)["x"]))
print(toString(pick(true, r)))
print(toString(pick(false, r)))
print(toString(pickM(1, r)["x"]))
print(toString(pickM(2, r)))
print(toString(wide(true, r3)["x"]))
print(toString(wide(true, r3)))
print(toString(pass(r)["x"]))
print(toString(pass(null)))
print(toString(keepM(1, r) + keepM(2, r)))
print(toString(r))
"#;
    let expected = vec![
        "4", r#"{"y": 3, "x": 4}"#, "null", "4", "null", "6", r#"{"x": 6, "y": 5}"#, "4", "null", "1",
        r#"{"y": 3, "x": 4}"#,
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_env(src, &[("LIN_VERIFY_RC", "exact")]), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

/// ADR-030 review (u1): a `null` default binds `D` to `Null`, so `parse(s).unwrapOr(null)` over an
/// `Int32 | Error` is an `Int32 | Null` (it compiled and printed `null` before the retyping, and must again).
#[test]
fn test_unwrapor_with_a_null_default_is_nullable() {
    let src = r#"import { print } from "std/io"
import { unwrapOr, error } from "std/object"
val parse = (s: String): Int32 | Error => if s == "x" then error("bad") else 3
val a = parse("x").unwrapOr(null)
val b = parse("y").unwrapOr(null)
print(a)
print(b)
val c: Int32 | Null = a
print(c)
"#;
    assert_eq!(run(src), vec!["null", "3", "null"]);
}

/// ADR-009 (#529 review): an `AnyVal` read written into a concretely typed field, map value or
/// element of a LITERAL is the same checked unbox as a binding. The literal used to store the box
/// pointer raw (`MakeObject { fields: [("x", box)] }` into a packed `{ "x": Int32 }`), so the read
/// printed garbage. Covers a packed record, a boxed record, a call argument, a nested literal, an
/// array literal, a typed map, an `if` branch and a dot-call receiver.
#[test]
fn test_anyval_field_of_a_literal_is_a_checked_unbox() {
    let pre = "import { print } from \"std/io\"\ntype P = { \"x\": Int32 }\n";
    let bodies = [
        "val run = (j: AnyVal) =>\n  val p: P = { \"x\": j[\"a\"] }\n  return print(p[\"x\"] * 2)\n",
        "type Q = { \"x\": Int32, \"s\": String }\nval run = (j: AnyVal) =>\n  val q: Q = { \"x\": j[\"a\"], \"s\": \"k\" }\n  return print(q[\"x\"] * 2)\n",
        "val f = (p: P): Int32 => p[\"x\"] * 2\nval run = (j: AnyVal) => print(f({ \"x\": j[\"a\"] }))\n",
        "type O = { \"inner\": { \"x\": Int32 } }\nval run = (j: AnyVal) =>\n  val o: O = { \"inner\": { \"x\": j[\"a\"] } }\n  return print(o[\"inner\"][\"x\"] * 2)\n",
        "val run = (j: AnyVal) =>\n  val xs: Int32[] = [j[\"a\"], 1]\n  return print(xs[0] * 2)\n",
        "val run = (j: AnyVal) =>\n  val m: { String: Int32 } = { \"x\": j[\"a\"] }\n  return print((m[\"x\"] ?? 0) * 2)\n",
        "val run = (j: AnyVal) =>\n  val p: P = if j[\"c\"] == null then { \"x\": 3 } else { \"x\": j[\"a\"] }\n  return print(p[\"x\"] * 2)\n",
        "val dbl = (p: P, k: Int32): Int32 => p[\"x\"] * k\nval run = (j: AnyVal) => print({ \"x\": j[\"a\"] }.dbl(2))\n",
    ];
    for body in bodies {
        let ok = run(&format!("{pre}{body}run({{ \"a\": 21, \"c\": 1 }})\n"));
        assert_eq!(ok, vec!["42"], "{body}");
        let e = run_expecting_fault(&format!("{pre}{body}run({{ \"a\": \"str\", \"c\": 1 }})\n"));
        assert!(e.contains("AnyVal value used as Int32 is String"), "{body}\n{e}");
    }
}

/// #529 review (dijkstra +8.6%): `push(adj[i], { "to": j, "w": w })` with `adj` an untyped
/// `arrayAllocate` binds `T` to the record, as before ADR-009, so the call is specialised at the
/// record (no per-element `lin_push_dyn` box). A scalar item still takes the dynamic push, which
/// converts at run time.
#[test]
fn test_push_of_a_record_into_an_anyval_array_specialises_at_the_record() {
    let src = r#"import { print } from "std/io"
import { push, arrayAllocate, set } from "std/array"
import { toString } from "std/string"
var adj = arrayAllocate(2)
set(adj, 0, [])
set(adj, 1, [])
push(adj[0], { "to": 1, "w": 2 })
push(adj[0], { "to": 3, "w": 4 })
push(adj[1], 7)
print(toString(adj[0]))
print(toString(adj[1]))
"#;
    let want = vec![r#"[{"to": 1, "w": 2}, {"to": 3, "w": 4}]"#, "[7]"];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
}

/// `push` of a record through an `AnyVal` that holds a flat scalar array (`Int32[]`, `Float64[]`)
/// faults rather than writing a 16-byte tagged slot into the flat buffer.
#[test]
fn test_push_of_a_record_into_an_anyval_flat_array_faults() {
    for decl in ["Int32[] = [1, 2, 3]", "Float64[] = [1.5, 2.5]"] {
        let src = format!(
            "import {{ print }} from \"std/io\"\nimport {{ push }} from \"std/array\"\nval run = (x: AnyVal) =>\n  push(x, {{ \"to\": 1 }})\nval ys: {decl}\nrun(ys)\nprint(ys)\n"
        );
        let err = run_expecting_fault(&src);
        assert!(err.contains("cannot store a Object into a flat"), "{decl}: {err}");
    }
}

/// #529 round-4 review: a decode-or-null `if` (`else null` is left to inference) converts the record
/// literal's `AnyVal` field like the pushed-down form, so it builds against `P | Null` as on master.
#[test]
fn test_if_else_null_record_literal_with_anyval_field_is_a_checked_unbox() {
    let src = |call: &str| {
        format!(
            "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\ntype P = {{ \"x\": Int32 }}\nval mk = (j: AnyVal, c: Int32): P | Null => if c == 1 then {{ \"x\": j[\"b\"] }} else null\nprint(toString({call}))\n"
        )
    };
    assert_eq!(run(&src("mk({ \"b\": 5 }, 1)")), vec![r#"{"x": 5}"#]);
    assert_eq!(run(&src("mk({ \"b\": 5 }, 2)")), vec!["null"]);
    let err = run_expecting_fault(&src("mk({ \"b\": \"s\" }, 1)"));
    assert!(err.contains("AnyVal value used as Int32 is String"), "{err}");
}

/// #529 round-4 review: `unwrapOr`'s `Error` arm cancels a structural Error subtype (a record whose
/// `"type"` is the literal `"error"`), so `Int32 | ME` binds `T = Int32`.
#[test]
fn test_unwrapor_cancels_a_structural_error_subtype() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { unwrapOr } from "std/object"
type ME = { "type": "error", "message": String, "code": Int32 }
val k = (s: String): Int32 | ME => if s == "" then { "type": "error", "message": "m", "code": 1 } else 3
val z: Int32 = k("").unwrapOr(9)
val y: Int32 = k("a").unwrapOr(9)
print(toString(z + 1))
print(toString(y + 1))
"#;
    assert_eq!(run(src), vec!["10", "4"]);
}

/// #529 review: a computed-key map literal's values are converted like a static key's (ADR-009), so an
/// `AnyVal` value into `{ String: Int32 }` is a checked unbox.
#[test]
fn test_computed_key_map_literal_value_is_a_checked_unbox() {
    let src = |arg: &str| {
        format!(
            "import {{ print }} from \"std/io\"\nimport {{ unwrapOr }} from \"std/object\"\nval run = (j: AnyVal, k: String) =>\n  val m: {{ String: Int32 }} = {{ [k]: j[\"a\"] }}\n  return print(m[k].unwrapOr(0) * 2)\nrun({arg}, \"q\")\n"
        )
    };
    assert_eq!(run(&src("{ \"a\": 21 }")), vec!["42"]);
    let err = run_expecting_fault(&src("{ \"a\": \"str\" }"));
    assert!(err.contains("AnyVal value used as Int32"), "{err}");
}

/// #529 review: a record built with a spread, or returned from an unannotated lambda, keeps its `AnyVal`
/// field type, and the error says why and how to convert.
#[test]
fn test_anyval_field_outside_a_direct_literal_explains_the_rejection() {
    let spread = r#"import { print } from "std/io"
type P = { "x": Int32, "y": Int32 }
val run = (j: AnyVal) =>
  val base: P = { "x": 1, "y": 2 }
  val p: P = { ...base, "x": j["a"] }
  return print(p["x"])
run({ "a": 21 })
"#;
    let lambda = r#"import { print } from "std/io"
import { map } from "std/iter"
type P = { "x": Int32 }
val run = (xs: AnyVal[]) =>
  val ps: P[] = xs.map(e => { "x": e["v"] })
  return print(ps[0]["x"])
run([{ "v": 1 }])
"#;
    for src in [spread, lambda] {
        let err = run_expect_err(src);
        assert!(err.contains("only in a record literal written directly"), "{err}");
    }
}

// PERFORMANCE.md § Runtime-built records: `lin-runtime` FFI decls returning a sealed record get the record's descriptors as hidden
// trailing args and build it in the caller's layout. regex `find`/`findAll` (`Match | Null`,
// `Match[]`) and fs `stat`/`lstat` (`FileStat | Error`) return typed records directly. Field reads,
// display, null/error results, symlinks, and per-call ownership.
#[cfg(unix)]
#[test]
fn test_runtime_built_sealed_records() {
    let dir = std::env::temp_dir().join(format!("lin_rt_records_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("f.txt");
    fs::write(&file, "hello").unwrap();
    let link = dir.join("ln");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let (f, l) = (file.to_str().unwrap(), link.to_str().unwrap());
    let out = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ compile, find, findAll }} from "std/regex"
import {{ stat, lstat }} from "std/fs"
import {{ for }} from "std/iter"

val re = compile("(?P<word>[a-z]+)(\\d)?")
if re is Error then print("bad") else
  val m = find(re, "  hello1 world")
  if m == null then print("none") else
    print("${{m["text"]}} ${{toString(m["start"])}} ${{toString(m["end"])}} ${{toString(m["groups"])}} ${{toString(m["named"])}}")
  print(toString(find(re, "123")))
  val all = findAll(re, "ab1 cd")
  all.for(x => print("${{x["text"]}} ${{toString(x["end"])}} ${{toString(x["groups"])}}"))
  print(toString(all))
  print(toString(findAll(re, "!!!")))
val s = stat("{f}")
if s is Error then print("err") else print("${{toString(s["size"])}} ${{toString(s["isFile"])}} ${{toString(s["isDir"])}} ${{toString(s["isSymlink"])}}")
val e = stat("{f}.missing")
if e is Error then print("error") else print("unexpected")
val ln = lstat("{l}")
if ln is Error then print("err") else print("link ${{toString(ln["isSymlink"])}}")
val fl = stat("{l}", {{ "follow": true }})
if fl is Error then print("err") else print("follow ${{toString(fl["isSymlink"])}} ${{toString(fl["size"])}}")
"#));
    assert_eq!(out, vec![
        r#"hello1 2 8 ["hello1", "hello", "1"] {"word": "hello"}"#,
        "null",
        r#"ab1 3 ["ab1", "ab", "1"]"#,
        r#"cd 6 ["cd", "cd", null]"#,
        r#"[{"text": "ab1", "start": 0, "end": 3, "groups": ["ab1", "ab", "1"], "named": {"word": "ab"}}, {"text": "cd", "start": 4, "end": 6, "groups": ["cd", "cd", null], "named": {"word": "cd"}}]"#,
        "[]",
        "5 true false false",
        "error",
        "link true",
        "follow false 5",
    ]);
    let prog = |n: u32| format!(r#"import {{ compile, find, findAll }} from "std/regex"
import {{ stat }} from "std/fs"
import {{ range, for }} from "std/iter"

val re = compile("(?P<w>[a-z]+)(\\d)?")
if re is Error then null else
  range(0, {n}).for(i => find(re, "  ab1 cd"))
  range(0, {n}).for(i => findAll(re, "ab1 cd ef2"))
range(0, {n}).for(i => stat("{f}"))
range(0, {n}).for(i => stat("{f}.missing"))
"#);
    let counts = (
        live_allocs_with_leak_runtime(&prog(10), "rt_records_a"),
        live_allocs_with_leak_runtime(&prog(300), "rt_records_b"),
    );
    let _ = fs::remove_dir_all(&dir);
    let (Some(a), Some(b)) = counts else { return };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): runtime-built record leak");
}

// PERFORMANCE.md § Runtime-built records, second batch: http `fetch`/`fetchWith`/`postJson`/`fetchJson` (`HttpResponse | Error`),
// url `parse` (`Url | Error`), net `udpRecvFrom`/`tcpAccept` (`Datagram`/`TcpPeer | Null | Error`),
// process `exec`/`shell` (`ExecResult | Error`) and `memInfo` (`MemInfo | Error`) return records
// the runtime builds in the caller's layout. Output, error paths, and per-call ownership.
#[test]
fn test_runtime_built_sealed_records_net_process_http() {
    let port = spawn_header_echo_server();
    let out = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString, trim }} from "std/string"
import {{ fetch, fetchWith, postJson, fetchJson, parse, build }} from "std/http"
import {{ exec, shell, memInfo }} from "std/process"

val u = parse("https://user:pw@example.com:8443/a/b?x=1#frag")
if u is Error then print("url err") else print("${{u["host"]}} ${{toString(u["port"])}} ${{toString(u["query"])}} ${{build(u)}}")
val v = parse("/rel/path")
if v is Error then print("url err") else print(toString(v))
val bad = parse("http://[::1")
if bad is Error then print("url error") else print("unexpected")
val r = exec("echo", ["hi"])
if r is Error then print("exec err") else print("${{toString(r["status"])}} ${{trim(r["stdout"])}}")
val s = shell("echo oops 1>&2; exit 3")
if s is Error then print("shell err") else print("${{toString(s["status"])}} ${{trim(s["stderr"])}}")
val nx = exec("/nonexistent/binary", [])
if nx is Error then print("exec error") else print("unexpected")
val m = memInfo()
if m is Error then print("mem err") else print(toString(m["total"] > 0))
val f = fetch("http://127.0.0.1:{port}/x")
if f is Error then print("fetch err") else print("${{toString(f["status"])}} ${{toString(f["headers"])}}")
val fw = fetchWith("http://127.0.0.1:{port}/x", {{ "method": "PUT", "headers": {{ "X-A": "1" }}, "body": "b" }})
if fw is Error then print("fetch err") else print(toString(fw["status"]))
val pj = postJson("http://127.0.0.1:{port}/x", {{ "k": 1 }})
if pj is Error then print("fetch err") else print(toString(pj["status"]))
val fe = fetch("http://127.0.0.1:1/x")
if fe is Error then print("fetch error") else print("unexpected")
val fj = fetchJson("http://127.0.0.1:1/x")
if fj is Error then print("fetchJson error") else print("unexpected")
"#));
    assert_eq!(out, vec![
        "example.com 8443 x=1 https://user:pw@example.com:8443/a/b?x=1#frag",
        r#"{"scheme": "", "userinfo": null, "host": "", "port": null, "path": "/rel/path", "query": null, "fragment": null}"#,
        "url error",
        "0 hi",
        "3 oops",
        "exec error",
        "true",
        r#"200 {"content-length": "4"}"#,
        "200",
        "200",
        "fetch error",
        "fetchJson error",
    ]);
    // UDP/TCP on loopback.
    let (udp, tcp) = (free_udp_port(), free_tcp_port());
    let out = run(&r#"import { print } from "std/io"
import { toString } from "std/string"
import { udpBind, udpSendTo, udpRecvFrom, udpClose, tcpListen, tcpConnect, tcpAccept, tcpClose } from "std/net"

val sock = udpBind(UDPPORT)
if sock is Error then print("udp err") else
  udpSendTo(sock, "127.0.0.1", UDPPORT, [72, 105, 33])
  val buf: UInt8[] = [0, 0, 0, 0, 0, 0, 0, 0]
  val d = udpRecvFrom(sock, buf)
  if d is Error then print("recv err") else if d == null then print("none") else print("${toString(d["len"])} ${d["addr"]} ${toString(d["port"])}")
  udpClose(sock)
val l = tcpListen(TCPPORT)
if l is Error then print("listen err") else
  val c = tcpConnect("127.0.0.1", TCPPORT)
  val p = tcpAccept(l)
  if p is Error then print("accept err") else if p == null then print("none") else print("peer ${p["addr"]} ${toString(p["fd"] > 0)}")
  if c is Error then null else tcpClose(c)
  tcpClose(l)
"#.replace("UDPPORT", &udp.to_string()).replace("TCPPORT", &tcp.to_string()));
    assert_eq!(out, vec![format!("3 127.0.0.1 {udp}"), "peer 127.0.0.1 true".to_string()]);
    let prog = |n: u32| format!(r#"import {{ fetch, parse }} from "std/http"
import {{ exec, memInfo }} from "std/process"
import {{ range, for }} from "std/iter"

range(0, {n}).for(i => parse("https://u@h.example:8/p?q#f"))
range(0, {n}).for(i => parse("http://[::1"))
range(0, {n}).for(i => memInfo())
range(0, {n}).for(i => fetch("http://127.0.0.1:{port}/x"))
range(0, {n} / 10).for(i => exec("true", []))
"#);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "rt_records2_a"),
        live_allocs_with_leak_runtime(&prog(200), "rt_records2_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with call count ({a} -> {b}): runtime-built record leak");
}

// #524: overwriting a nested `Node | Null` record field (a module-level `var` record or a local one)
// released the old record with the tagged-value releaser, which freed its shell but none of its
// heap fields (its `String` name leaked per store). The sealed slot is now released by the
// record's own descriptor walk.
#[test]
fn test_overwriting_a_nested_record_field_releases_the_old_record_fields() {
    let prog = |n: u32| {
        let mut s = String::from(r#"import { print } from "std/io"
import { toString } from "std/string"
type Node = { "v": Int32, "next": Node | Null, "name": String }
var hv: Node = { "v": 0, "next": null, "name": "h" }
val step = (i: Int32): Int32 =>
  var lv: Node = { "v": 0, "next": null, "name": "l" }
  lv["next"] = { "v": i, "next": null, "name": "a${toString(i)}" }
  lv["next"] = { "v": i, "next": null, "name": "b${toString(i)}" }
  hv["next"] = { "v": i, "next": null, "name": "g${toString(i)}" }
  return lv["v"]
"#);
        for i in 0..n {
            s.push_str(&format!("print(step({i}))\n"));
        }
        s.push_str("print(hv[\"next\"] == null)\n");
        s
    };
    let out = run_rc_exact(&prog(2));
    assert_eq!(out, vec!["0", "0", "false"]);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(5), "field_overwrite_a"),
        live_allocs_with_leak_runtime(&prog(25), "field_overwrite_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with stores ({a} -> {b}): the overwritten record leaks its fields");
}

#[test]
fn test_open_record_result_stored_into_sealed_slots() {
    let expected: Vec<String> = (1..=10).map(|n| n.to_string()).chain(["39".to_string()]).collect();
    assert_eq!(run(OPEN_INTO_PACKED_507), expected);
    assert_eq!(run_env(OPEN_INTO_PACKED_507, &[("LIN_VERIFY_RC", "exact")]), expected);
    if let Some(output) = run_asan_case(OPEN_INTO_PACKED_507, true, true) {
        assert_eq!(output, expected);
    }
}

#[test]
fn test_anon_layout_specialisation_result_shapes() {
    let expected = vec!["1", "2", "3", "4", "5", "6", "7", "12", r#"{"b": 8, "a": "s"} 8"#];
    assert_eq!(run(ANON_SPEC_RESULT_SHAPES_507), expected);
    assert_eq!(run_env(ANON_SPEC_RESULT_SHAPES_507, &[("LIN_VERIFY_RC", "exact")]), expected);
    if let Some(output) = run_asan_case(ANON_SPEC_RESULT_SHAPES_507, true, true) {
        assert_eq!(output, expected);
    }
}

// #511: a `Named("Node") | Null` field read crossing into the expanded `Node | Null` type (the same
// layout) is the same pointer. The conversion table called it a fresh projection, so the exact
// verifier saw a top-level `val q2 = q["next"]` hold a reference it never released. `conv::boundary`
// now resolves the named layout with `Type::nullable_record_fields`, as codegen does.
#[test]
fn test_named_nullable_record_into_same_layout_nullable_record_is_identity() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
type Node = {{ "next": Node | Null, "name": String, "v": Int32 }}
val mk = (i: Int32, rest: Node | Null): Node => {{ "name": "n${{i}}", "next": rest, "v": i }}
val q: Node | Null = mk(1, mk(2, null))
val q2 = q["next"]
var total = 0
range(0, {n}).for(i =>
  val r = mk(i, mk(i + 1, null))
  val n = r["next"]
  total = total + (if n == null then 0 else n["v"]))
print(if q2 == null then "nil" else q2["name"])
print(total)
"#);
    assert_eq!(run_rc_exact(&prog(3)), vec!["n2", "6"]);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "named_nr_same_a"),
        live_allocs_with_leak_runtime(&prog(30), "named_nr_same_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with iterations ({a} -> {b})");
}

// #511 / #495: the same crossing from a DIFFERENT layout (`Named("NodeR") | Null`, fields reordered,
// into `Node | Null`) is still a fresh re-projection, owned and released by the caller.
#[test]
fn test_named_nullable_record_into_reordered_nullable_record_is_reprojected() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
type Node = {{ "next": Node | Null, "name": String, "v": Int32 }}
type NodeR = {{ "v": Int32, "name": String, "next": NodeR | Null }}
val nameOf = (n: Node | Null): String => if n == null then "nil" else n["name"]
val mk = (i: Int32): NodeR => {{ "v": i, "name": "a${{i}}", "next": {{ "v": i + 1, "name": "b${{i}}", "next": null }} }}
var total = 0
range(0, {n}).for(i =>
  val r = mk(i)
  val s = nameOf(r["next"])
  total = total + (if s == "nil" then 0 else 1))
print(total)
"#);
    assert_eq!(run_rc_exact(&prog(3)), vec!["3"]);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "named_nr_diff_a"),
        live_allocs_with_leak_runtime(&prog(30), "named_nr_diff_b"),
    ) else { return };
    assert_eq!(a, b, "live allocations grew with iterations ({a} -> {b})");
}

#[test]
fn test_anon_layout_specialisation_fresh_object_result() {
    let expected = vec![
        r#"{"b": 2}"#,
        r#"{"b": 2, "a": "s"}"#,
        "2",
        "2",
        "7",
        r#"{"b": 1, "a": "s", "c": 5}"#,
    ];
    assert_eq!(run(ANON_SPEC_FRESH_RESULT_507), expected);
    assert_eq!(run_env(ANON_SPEC_FRESH_RESULT_507, &[("LIN_VERIFY_RC", "exact")]), expected);
    if let Some(output) = run_asan_case(ANON_SPEC_FRESH_RESULT_507, true, true) {
        assert_eq!(output, expected);
    }
}

#[test]
fn test_anon_layout_specialisation_cross_module_chain() {
    let expected = vec!["5", r#"{"b": 5, "a": "s"}"#, "5", "5", r#"{"b": 5, "a": "s"}"#, "5", r#"{"b": 3, "a": "s"}"#, "6"];
    let lib = Some(ANON_SPEC_XMOD_LIB_507);
    assert_eq!(run_asan_case_full(ANON_SPEC_XMOD_MAIN_507, lib, false, false, false).unwrap(), expected);
    assert_eq!(run_asan_case_full(ANON_SPEC_XMOD_MAIN_507, lib, false, false, true).unwrap(), expected);
    if let Some(output) = run_asan_case_lib(ANON_SPEC_XMOD_MAIN_507, lib, true, true) {
        assert_eq!(output, expected);
    }
}

#[test]
fn test_anon_layout_specialisation_same_type_params() {
    let expected = vec!["12", "34", r#"{"c": true, "b": 2}"#, "2"];
    assert_eq!(run(ANON_SPEC_SAME_TYPE_PARAMS_560), expected);
    assert_eq!(run_env(ANON_SPEC_SAME_TYPE_PARAMS_560, &[("LIN_VERIFY_RC", "exact")]), expected);
    if let Some(output) = run_asan_case(ANON_SPEC_SAME_TYPE_PARAMS_560, true, true) {
        assert_eq!(output, expected);
    }
}

// #575 review: an element read out of a boxed `T[] | Null` (`tr["children"][0]`) is a fresh `TaggedVal*`
// (`lin_array_get_tagged`) whose static type is the nullable record `T | Null`. Its release must follow the repr
// (a tagged release), not the type (the raw nullable-record release decremented the box's tag word and freed
// nothing). Live allocations must not grow with the iteration count.
#[test]
fn test_boxed_nullable_record_element_read_is_released_as_a_box() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ fromJson }} from "std/json"
type Tree = {{ "value": Int32, "children": Tree[] }}
var t = 0
range(0, {n}).for(i =>
  val tr = Tree.fromJson({{ "value": 1, "children": [{{ "value": i, "children": [] }}] }})
  t = t + (if tr["children"][0]["value"] == i then 1 else 0)
)
print(t)
"#);
    for (mode, env) in [("default", &[] as &[(&str, &str)])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("bnr_elem_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(300), &format!("bnr_elem_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

/// A boxed record array of more than 1M elements converts to a `P[]` without a capacity fault.
#[test]
fn test_large_boxed_record_array_converts_to_sealed() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { map, range } from "std/iter"
import { fromJson } from "std/json"

type P = { "a": Int64, "b": Int64 }
val raw: AnyVal[] = range(0, 1500000).map(i => ({ "a": i, "b": 1 }))
val r = P[].fromJson(raw)
match r
  is Error => print("err")
  else => print(toString(length(r)))
"#;
    assert_eq!(run(src), vec!["1500000"]);
}

/// A negative record-array length is reported as a negative-length fault, not a huge capacity.
#[test]
fn test_record_array_alloc_negative_length_message() {
    let src = r#"import { print } from "std/io"
import { async, await } from "std/async"
import { arrayAllocateFilled } from "std/array"

type P = { "a": Int64, "b": Int64 }
val n = 0 - 5
val spawnFill = (f: P) => async(() => arrayAllocateFilled(n, f))
val r = await(spawnFill({ "a": 1, "b": 2 }))
print(r["message"])
"#;
    let out = run(src);
    assert_eq!(out.len(), 1);
    assert!(out[0].contains("array length -5 is negative"), "got {out:?}");
}

// #705 review: destructuring a sealed `Node` through an UNSEALED annotation
// (`val { next }: { "v": Int32, "next": Node | Null, ... } = node`). The boxed-record-source routing
// (#566) tested the annotation, so the sealed struct was read with the boxed `o["k"]` path (a debug
// repr-oracle panic). It is gated on the VALUE's type now.
#[test]
fn test_annotated_destructure_of_sealed_record_with_nullable_self_field() {
    let src = r#"import { print } from "std/io"
type Node = { "v": Int32, "next": Node | Null, "s": String }
val tail: Node = { "v": 2, "next": null, "s": "b" }
val n: Node = { "v": 1, "next": tail, "s": "a" }
val h = (x: Node): String =>
  val { next, s }: { "v": Int32, "next": Node | Null, "s": String } = x
  return if next is Null then s else next["s"]
print(h(n))
print(h(tail))
val { next }: { "v": Int32, "next": Node | Null, "s": String } = n
print(if next is Null then "null" else next["s"])
"#;
    let expected = vec!["b", "b", "b"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
}

/// #573: destructuring a nullable record (`R | Null`) reads each field as `r["k"]` does (spec §7.1:
/// a read through `Null` is `Null`): every bound field is `T | Null`, and all are null when the source
/// is. It read the fields through the null pointer (memory corruption / a segfault).
#[test]
fn test_destructuring_a_null_nullable_record_binds_null_fields() {
    let src = r#"import { print } from "std/io"
import { for, range } from "std/iter"
type R = { "name": String, "v": Int32 }
val get = (i: Int32): R | Null => if i % 2 == 1 then { "name": "x${i}", "v": i } else null
val p = ({ "name": pn }: R | Null): String => pn ?? "pnull"
range(0, 4).for(i =>
  val r = get(i)
  val { "name": nm, "v": v } = r
  print("${nm ?? "null"} ${v ?? -1} ${p(r)}"))
"#;
    let expected = vec!["null -1 pnull", "x1 1 x1", "null -1 pnull", "x3 3 x3"];
    assert_eq!(run(src), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

/// #571: an object pattern with no required field (`has {}`, or an `is { "f": f }` whose fields are
/// all nullable and so irrefutable) still requires an object: it matched a `String` / a scalar.
#[test]
fn test_object_pattern_without_required_fields_does_not_match_non_objects() {
    let src = r#"import { print } from "std/io"
type H = { "e": String | Null, "tag": Int32 }
val f = (o: H | String): String => match o
  is { "e": e } => e ?? "nil"
  else => "str"
val g = (o: AnyVal): String => match o
  has {} => "obj"
  else => "other"
print(f({ "e": "x", "tag": 1 }))
print(f({ "e": null, "tag": 1 }))
print(f("s"))
print(g({ "a": 1 }))
print(g("s"))
print(g(3))
"#;
    assert_eq!(run(src), vec!["x", "nil", "str", "obj", "other", "other"]);
}

#[test]
fn test_anon_layout_specialisation_nested_write_into_result() {
    let expected = vec!["9", "8", "7", "6", r#"{"x": {"b": 9, "a": "s"}}"#, r#"[{"b": 7, "a": "s"}]"#];
    assert_eq!(run(ANON_SPEC_NESTED_WRITE_507), expected);
    assert_eq!(run_env(ANON_SPEC_NESTED_WRITE_507, &[("LIN_VERIFY_RC", "exact")]), expected);
    if let Some(output) = run_asan_case(ANON_SPEC_NESTED_WRITE_507, true, true) {
        assert_eq!(output, expected);
    }
}

/// `==`/`!=` on records with heap, nested, nullable, array, map, tagged and float fields, on
/// recursive sums, and through a different field order, a width-subtyped operand and an `AnyVal`
/// operand. Expected values match the dynamic (materialising) comparison, including NaN.
#[test]
fn test_typed_equality_records_and_sums() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"

type Inner = { "s": String, "n": Int32 }
type Rec = {
  "name": String,
  "inner": Inner,
  "maybe": Inner | Null,
  "xs": Int32[],
  "m": { String: Int32 },
  "opt": Int32 | Null,
  "any": AnyVal,
  "f": Float64
}
type Swapped = {
  "f": Float64,
  "any": AnyVal,
  "opt": Int32 | Null,
  "m": { String: Int32 },
  "xs": Int32[],
  "maybe": Inner | Null,
  "inner": Inner,
  "name": String
}
val inner = (s: String, n: Int32): Inner => { "s": s, "n": n }
val mk = (name: String, i: Inner, mb: Inner | Null, xs: Int32[], opt: Int32 | Null, f: Float64): Rec => {
  "name": name, "inner": i, "maybe": mb, "xs": xs, "m": { "a": 1 }, "opt": opt, "any": "x", "f": f
}
val show = (label: String, b: Boolean) => print("${label}: ${toString(b)}")
val nan = 0.0 / 0.0

val a = mk("n", inner("s", 1), null, [1, 2], null, 1.5)
val b = mk("n", inner("s", 1), null, [1, 2], null, 1.5)
show("eq", a == b)
show("ne", a != b)
show("diff name", a == mk("m", inner("s", 1), null, [1, 2], null, 1.5))
show("diff nested", a == mk("n", inner("s", 2), null, [1, 2], null, 1.5))
show("diff nested str", a == mk("n", inner("t", 1), null, [1, 2], null, 1.5))
show("diff maybe", a == mk("n", inner("s", 1), inner("s", 1), [1, 2], null, 1.5))
show("both maybe", mk("n", inner("s", 1), inner("q", 3), [1, 2], null, 1.5) == mk("n", inner("s", 1), inner("q", 3), [1, 2], null, 1.5))
show("maybe differ", mk("n", inner("s", 1), inner("q", 3), [1, 2], null, 1.5) == mk("n", inner("s", 1), inner("q", 4), [1, 2], null, 1.5))
show("diff arr", a == mk("n", inner("s", 1), null, [1, 3], null, 1.5))
show("diff arr len", a == mk("n", inner("s", 1), null, [1], null, 1.5))
show("diff opt", a == mk("n", inner("s", 1), null, [1, 2], 0, 1.5))
show("opt both set", mk("n", inner("s", 1), null, [1, 2], 7, 1.5) == mk("n", inner("s", 1), null, [1, 2], 7, 1.5))
show("diff float", a == mk("n", inner("s", 1), null, [1, 2], null, 2.5))
show("nan self", mk("n", inner("s", 1), null, [1, 2], null, nan) == mk("n", inner("s", 1), null, [1, 2], null, nan))
val nn = mk("n", inner("s", 1), null, [1, 2], null, nan)
show("nan same value", nn == nn)
show("nan ne", nn != nn)
val c: Swapped = { "f": 1.5, "any": "x", "opt": null, "m": { "a": 1 }, "xs": [1, 2], "maybe": null, "inner": inner("s", 1), "name": "n" }
show("swapped", a == c)
show("swapped ne", a != c)

type Pt = { "label": String, "x": Int64 }
val p1: Pt = { "label": "a", "x": 1 }
show("pt same ptr", p1 == p1)
show("pt eq", p1 == { "label": "a", "x": 1 })
show("pt ne", p1 == { "label": "a", "x": 2 })
val widen = (o: { "label": String }): Boolean => o == { "label": "a" }
show("open", widen(p1))
val anyv: AnyVal = { "label": "a", "x": 1 }
show("anyval", p1 == anyv)
show("anyval rev", anyv == p1)

type Num = { "k": "num", "v": Int64 }
type Str = { "k": "str", "s": String }
type Add = { "k": "add", "l": Expr, "r": Expr }
type Neg = { "k": "neg", "e": Expr | Null }
type Expr = Num | Str | Add | Neg
val n1: Expr = { "k": "num", "v": 1 }
val n1b: Expr = { "k": "num", "v": 1 }
val n2: Expr = { "k": "num", "v": 2 }
val s1: Expr = { "k": "str", "s": "hi" }
val s1b: Expr = { "k": "str", "s": "hi" }
show("sum eq", n1 == n1b)
show("sum ne value", n1 == n2)
show("sum ne variant", n1 == s1)
show("sum str eq", s1 == s1b)
show("sum str ne", s1 == { "k": "str", "s": "ho" })
val tree = (d: Int64, leaf: Int64): Expr =>
  return if d == 0 then { "k": "num", "v": leaf } else { "k": "add", "l": tree(d - 1, leaf), "r": tree(d - 1, leaf + 1) }
show("tree eq", tree(6, 0) == tree(6, 0))
show("tree ne", tree(6, 0) == tree(6, 1))
val neg1: Expr = { "k": "neg", "e": null }
val neg2: Expr = { "k": "neg", "e": null }
val neg3: Expr = { "k": "neg", "e": n1 }
show("nullable child both null", neg1 == neg2)
show("nullable child one null", neg1 == neg3)
show("nullable child eq", neg3 == { "k": "neg", "e": n1b })
val nullableExpr = (flag: Boolean): Expr | Null => if flag then n1 else null
show("nullable sum null null", nullableExpr(false) == nullableExpr(false))
show("nullable sum val null", nullableExpr(true) == nullableExpr(false))
show("nullable sum val val", nullableExpr(true) == nullableExpr(true))
show("nullable sum null lit", nullableExpr(false) == null)
"#;
    assert_eq!(run(src), vec![
        "eq: true",
        "ne: false",
        "diff name: false",
        "diff nested: false",
        "diff nested str: false",
        "diff maybe: false",
        "both maybe: true",
        "maybe differ: false",
        "diff arr: false",
        "diff arr len: false",
        "diff opt: false",
        "opt both set: true",
        "diff float: false",
        "nan self: false",
        "nan same value: false",
        "nan ne: true",
        "swapped: true",
        "swapped ne: false",
        "pt same ptr: true",
        "pt eq: true",
        "pt ne: false",
        "open: false",
        "anyval: true",
        "anyval rev: true",
        "sum eq: true",
        "sum ne value: false",
        "sum ne variant: false",
        "sum str eq: true",
        "sum str ne: false",
        "tree eq: true",
        "tree ne: false",
        "nullable child both null: true",
        "nullable child one null: false",
        "nullable child eq: true",
        "nullable sum null null: true",
        "nullable sum val null: false",
        "nullable sum val val: true",
        "nullable sum null lit: true",
    ]);
}

// A wider record stored into a typed map is projected into the map's value layout at the store: reads see
// the narrow record, sharing with the source is severed, and the extra fields are gone. The build-and-run
// check asserts the behaviour everywhere; under ASan with leak detection the repeated reads must also leave
// no projected struct behind (the leak-count runtime does not see these allocations, so there is no
// allocation-count check).
#[test]
fn test_map_store_of_wider_record_projects_once() {
    let bare = map_wide_record_program(
        "Narrow",
        r#"  val a = m["key"]["type"]
  val b = m["key"]["type"]
  print("${a} ${b} ${m["key"]["extra"] ?? "none"}")"#,
    );
    let nullable = map_wide_record_program(
        "Narrow | Null",
        r#"  val r = m["key"]
  val t = match r
    is Null => "absent"
    else => r["type"]
  val u = match m["key"]
    is Null => "absent"
    else => "present"
  print("${t} ${t} ${u}")"#,
    );
    for (src, expected) in [(&bare, "orig orig none"), (&nullable, "orig orig present")] {
        assert_eq!(run(src), vec![expected], "{src}");
        if let Some(output) = run_asan_case(src, true, true) {
            assert_eq!(output, vec![expected], "{src}");
        }
    }
}

// #724 item 1: a call inside an anon-layout specialisation is param-derived only when it is
// re-specialised at a param-derived layout and its own result is packed. `k(o, { "b": 9 })`
// returns its unspecialised second param, a plain `{ "b": Int32 }`; it must not be returned as
// the caller's `{ "b", "a" }` layout (which invented `"a": null`).
#[test]
fn test_anon_spec_call_result_packed_only_when_callee_returns_packed_param() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { keys } from "std/object"
val k = (o: { "b": Int32 }, p: { "b": Int32 }) => p
val h = (o: { "b": Int32 }) => k(o, { "b": 9 })
val h3 = (o: { "b": Int32 }) => k(o, o)
val idd = (o: { "b": Int32 }) => o
val h4 = (o: { "b": Int32 }) => idd(o)
val r = h({ "b": 5, "a": "s" })
print(toString(r))
print(toString(r == { "b": 9 }))
print(toString(keys(r)))
print(toString(h3({ "b": 6, "a": "t" })))
print(toString(h4({ "c": 2.5, "b": 7, "a": "u" })))
print(toString(h({ "b": 4 })))
val gen = <T>(x: T): T => x
val viaGen = (o: { "b": Int32 }) => gen(o)
val gk = <T>(x: T, y: { "b": Int32 }): { "b": Int32 } => y
val viaGk = (o: { "b": Int32 }) => gk(o, { "b": 2 })
print(toString(viaGen({ "b": 3, "a": "w" })))
print(toString(viaGk({ "b": 3, "a": "w" })))
"#;
    let expected = vec![
        r#"{"b": 9}"#,
        "true",
        r#"["b"]"#,
        r#"{"b": 6, "a": "t"}"#,
        r#"{"c": 2.5, "b": 7, "a": "u"}"#,
        r#"{"b": 9}"#,
        r#"{"b": 3, "a": "w"}"#,
        r#"{"b": 2}"#,
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
}

#[test]
fn test_nullable_boolean_operand_of_and_or_null_no_segfault() {
    // `Boolean | Null` operands of `&&` / `||` (ADR-145), called with null, on either side:
    // null reads as false. Crash-isolation: a regression null-derefs in `lin_unbox_bool`.
    let out = run(r#"
import { print } from "std/io"
val andL = (b: Boolean | Null) => b && true
val orL = (b: Boolean | Null) => b || true
val andR = (b: Boolean | Null) => true && b
val orR = (b: Boolean | Null) => false || b
print("${andL(null)} ${andL(true)} ${orL(null)} ${orL(false)}")
print("${andR(null)} ${andR(true)} ${orR(null)} ${orR(true)}")
"#);
    assert_eq!(out, vec!["false true true true".to_string(), "false true false true".to_string()]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_records_1() {
    run_cases(&[
        ("test_objects_and_safe_access", r####"import { print } from "std/io"
import { toString } from "std/string"

val person = { "name": "Bob", "age": 42 }
print(person["name"])
print(toString(person["missing"]))
print(toString(person["a"]["b"]["c"]))
"####, &["Bob", "null", "null"]),
        // Regression (calc-example segfault): a typed sealed record built in one function,
        // returned through an `AnyVal`-typed function (so it is boxed as TAG_RECORD), then
        // coerced to a named union and matched with `has { ... }`. The match's discriminant
        // FieldGet used to call `lin_map_get` unconditionally on the unboxed pointer, reading
        // the sealed struct as a LinMap → SIGSEGV in `find_slot_string`. The union FieldGet
        // must tag-dispatch (TAG_RECORD → lin_record_get_field) like the index path does.
        ("test_match_has_on_record_laundered_through_anyval", r####"import { print } from "std/io"

type Failure = { "type": String, "error": String }
type Success = { "type": String, "value": Int32 }
type R = Success | Failure

val fail = (msg: String): Failure => { "type": "failure", "error": msg }
val produce = (): AnyVal => fail("boom")
val entry = (): R =>
  val made = produce()
  return if made is R then made else fail("not a result")

val show = (r: R): String =>
  return match r
    has { "type": "success", value } => "ok: ${value}"
    has { "type": "failure", error } => "err: ${error}"
    else => "?"

print(show(entry()))
"####, &["err: boom"]),
        // REC-CPR regression: `is T` on a `T | Null` NullableRecord value must use a pointer-null
        // check — NOT boxing + lin_matches_schema. Before the fix, `is Trip` always evaluated to false
        // (the boxing path boxed a non-null sealed ptr as TAG_RECORD, then lin_matches_schema called
        // lin_from_json on it; separately, the `if` path boxed via lin_box_null / lin_box_record first).
        // The fix emits IsType on the raw NullableRecord value directly; codegen emits `ptr != null`.
        // Test both the `if … is T` form and the `match … is T | is Null` form, found and not-found.
        // REGRESSION (REC-CPR soundness): `x is T` on a `R | Null` NullableRecord must NOT reduce to a
        // pure pointer-null check when T != R — a non-null R is not necessarily a T. An earlier version
        // emitted the ptr-null fast path for ANY target, so `(Trip|Null) is Other` wrongly returned true
        // for a non-null Trip (caught by differential testing; the suite was green). The fast path is now
        // gated on target == the inner record; a mismatched target falls through to the structural check.
        ("test_nullable_record_is_mismatched_target_not_ptr_null", r####"
import { print } from "std/io"
type Trip = { "id": Int32, "n": Int32 }
type Other = { "id": Int32, "x": Int32 }
val getTrip = (k: Int32): Trip | Null =>
  return if k > 0 then { "id": k, "n": k * 2 } else null
val d: Trip | Null = getTrip(9)
print(if d is Trip then "trip" else "no")
print(if d is Other then "OTHER" else "notother")
"####, &["trip", "notother"]),
        ("test_empty_array_and_object", r####"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

val arr: Int32[] = []
val obj: { String: Int32 } = {}
print(toString(length(arr)))
print(toString(length(obj)))
"####, &["0", "0"]),
        ("test_nested_objects_access", r####"import { print } from "std/io"
import { toString } from "std/string"

val data = {
  "users": [
    { "name": "Alice", "scores": [95, 87, 92] },
    { "name": "Bob", "scores": [78, 82, 90] }
  ]
}
print(data["users"][0]["name"])
print(toString(data["users"][1]["scores"][2]))
"####, &["Alice", "90"]),
        ("test_array_rest_destructuring", r####"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"

val [first, ...rest] = [1, 2, 3, 4, 5]
print(toString(first))
print(toString(length(rest)))
print(toString(rest[0]))
"####, &["1", "4", "2"]),
        // Regression: passing a TOP-LEVEL NAMED function where an opaque `Function` value is
        // expected used to produce GARBAGE. The capture-less closure wrapper (`__cls_wrapb_*`)
        // copied the named fn's CONCRETE param types (e.g. i32), but the uniform closure-call ABI
        // invokes the wrapper with BOXED (ptr) args — so a TaggedVal* was reinterpreted as a scalar
        // (or vice-versa) → garbage / misaligned deref. Now the wrapper takes all-`ptr` params and
        // unboxes each to the body's concrete type, and every indirect call boxes its args uniformly.
        // Covers: scalar Int32 (1-arg), String, and a 2-param named fn through an opaque `Function`.
        ("test_named_fn_as_opaque_function_value", r####"import { print } from "std/io"
import { toString } from "std/string"

val dbl = (x: Int32): Int32 => x * 2
val apply = (f: Function, x: Int32): Int32 => f(x)
print(toString(apply(dbl, 5)))

val shout = (s: String): String => "${s}!"
val applyStr = (f: Function, s: String): String => f(s)
print(applyStr(shout, "hi"))

val add = (a: Int32, b: Int32): Int32 => a + b
val combine = (f: Function): Int32 => f(3, 4)
print(toString(combine(add)))
"####, &["10", "hi!", "7"]),
        ("test_function_param_destructuring", r####"import { print } from "std/io"

val greetPerson = ({ name, age }: AnyVal): String =>
  return "${name} is ${age}"

print(greetPerson({ "name": "Bob", "age": 42 }))
"####, &["Bob is 42"]),
        // The directing gate is transitive: an outer record whose direct fields are themselves records
        // (no direct StrLit/Map field) still engages directed checking because a nested field contains
        // a `Map`. This confirms `{ inner: { meta: { String: String }, .. }, .. }` key-widens the
        // deeply-nested `meta` literal to a `LinMap`.
        ("test_typed_map_field_nested_record", r####"import { print } from "std/io"

type Inner = { "meta": { String: String }, "name": String }
type Outer = { "inner": Inner, "count": Int32 }

val mk = (): Outer => { "inner": { "meta": { "k": "v" }, "name": "n" }, "count": 1 }
val o = mk()
val i: Inner = o["inner"]
val m: { String: String } = i["meta"]
print(m["k"])
"####, &["v"]),
        // Regression: the inline sealed-record merge-sort (`lower_sort`, sealed-pointer-buffer path) seeded
        // its work buffers from `arr[0]`, which faulted (`array index 0 out of bounds (len 0)`) on an EMPTY
        // sealed-record array — the scalar-flat path was empty-safe but the sealed path was not, and neither
        // was the generic stdlib `if n <= 1 then concat(arr, [])` short-circuit reachable once monomorphize
        // inlined the specialized sort. Sorting an empty (and a single-element) typed-record array must
        // return it unchanged, not crash. Surfaced by the manually-typed RAPTOR "range query with no trips"
        // test. The empty guard reads `arr[0]` only when `n > 0`; the sealed descriptor is derived from the
        // element type statically, so the empty result is still a correctly-shaped sealed array.
        ("test_sort_empty_and_singleton_sealed_record_array", r####"import { print } from "std/io"
import { toString } from "std/string"
import { sort, length } from "std/array"

type T = { "k": Int32, "tag": String }

val empty: T[] = []
val sortedEmpty = sort(empty, (a, b) => a["k"] - b["k"])
print(toString(length(sortedEmpty)))

val one: T[] = [{ "k": 7, "tag": "x" }]
val sortedOne = sort(one, (a, b) => a["k"] - b["k"])
print(toString(length(sortedOne)))
print(sortedOne[0]["tag"])

val many: T[] = [{ "k": 3, "tag": "c" }, { "k": 1, "tag": "a" }, { "k": 2, "tag": "b" }]
val sortedMany = sort(many, (a, b) => a["k"] - b["k"])
print("${ sortedMany[0]["tag"] }${ sortedMany[1]["tag"] }${ sortedMany[2]["tag"] }")
"####, &["0", "1", "x", "abc"]),
        // A UInt32 computed at runtime (not a literal) from all-0xFF bytes prints 4294967295,
        // exercising the display path rather than only bit-equality.
        ("test_computed_high_u32_display", r####"import { print } from "std/io"
import { toString } from "std/string"
import { u32FromBe } from "std/bytes"

val bytes: UInt8[] = [255, 255, 255, 255]
print(toString(u32FromBe(bytes, 0)))   // 4294967295
"####, &["4294967295"]),
        // Regression (ADR-029): the EXPRESSION form `x is Person` must check that the object has
        // Person's required fields, not just that it is some object (bare TAG_OBJECT). Previously a
        // non-Person object matched, then the narrowed `x["name"]` faulted/returned null.
        ("test_is_objecttype_expr_checks_required_fields", r####"import { print } from "std/io"
type Person = { "name": String, "age": Int32 }
val full = { "name": "Ada", "age": 36 }
val partial = { "name": "Bob" }
val other = { "foo": "bar" }
print(if full is Person then "full:${full["name"]}" else "full:no")
print(if partial is Person then "partial:yes" else "partial:no")
print(if other is Person then "other:yes" else "other:no")
"####, &["full:Ada", "partial:no", "other:no"]),
        // `&` works inline in a parameter annotation, not just a `type` decl.
        ("test_intersection_inline_param_annotation", r####"
import { print } from "std/io"
type Named = { "name": String }
val greet = (p: Named & { "id": Int32 }) => print("${p["name"]}#${p["id"]}")
greet({ "name": "Zed", "id": 7 })
"####, &["Zed#7"]),
        // (b) A wider AnyVal/anonymous literal with an EXTRA field passed to a sealed-scalar param: the
        // param sees only its own fields (extras dropped in the projecting copy), and the ORIGINAL
        // keeps its extra outside the call (non-mutating projection).
        ("test_sealed_boundary_projection_drops_extras_source_untouched", r####"
import { print } from "std/io"
type Vec2 = { "a": Int32, "b": Int32 }
val sumv = (v: Vec2): Int32 => v["a"] + v["b"]
val wide = { "a": 3, "b": 4, "extra": 99 }
print("${sumv(wide)}")
print("${wide["extra"]}")
print("${wide["a"]}")
"####, &["7", "99", "3"]),
        // A nested sealed record field: `type Line = { a: Pt, b: Pt }` where Pt is sealed. Releasing the
        // outer must release each inner (descriptor recursion). Read nested fields by chained access.
        ("test_sealed_nested_record_field", r####"
import { print } from "std/io"
type Pt = { "x": Int32, "y": Int32 }
type Line = { "a": Pt, "b": Pt }
val l: Line = { "a": { "x": 1, "y": 2 }, "b": { "x": 3, "y": 4 } }
print("${l["a"]["x"]} ${l["a"]["y"]} ${l["b"]["x"]} ${l["b"]["y"]}")
"####, &["1 2 3 4"]),
        // `val a: Pt[] = []; push(a, {..})` over a scalar-only sealed array — the element value arrives
        // as a standalone sealed-struct pointer and must be copied into the contiguous layout, not
        // boxed-and-tagged-pushed. Before the fix this printed garbage / crashed.
        ("test_sealed_array_push_scalar_record_into_empty", r####"
import { print } from "std/io"
import { push, length } from "std/array"
type Point = { "x": Int32, "y": Int32 }
val pts: Point[] = []
push(pts, { "x": 1, "y": 2 })
push(pts, { "x": 3, "y": 4 })
print("${length(pts)}")
print("${pts[0]["x"]} ${pts[1]["y"]}")
"####, &["2", "1 4"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_records_2() {
    run_cases(&[
        // Path-8 Step 8.1: combinator-chain fusion widened to SEALED-RECORD element sources. A
        // `trips.filter(...).map(...).reduce(...)` over a packed `Trip[]` is a SINGLE fused loop that reads
        // each record field by const-offset (no `sealed_array_to_tagged` materialize of the source array, no
        // per-stage intermediate array, no per-element indirect closure call). Asserts the values round-trip
        // — a wrong RC/projection corrupts the fold. dur>15 keeps trips 2,3,4 → dist 200,300,400 → 900.
        ("test_fused_record_chain_reduce", r####"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter, reduce } from "std/iter"

type Trip = { "id": Int32, "dur": Int32, "dist": Int32 }
val trips: Trip[] = [
  { "id": 1, "dur": 10, "dist": 100 },
  { "id": 2, "dur": 20, "dist": 200 },
  { "id": 3, "dur": 30, "dist": 300 },
  { "id": 4, "dur": 40, "dist": 400 }
]
val total = trips.filter(t => t["dur"] > 15).map(t => t["dist"]).reduce(0, (a, x) => a + x)
print(toString(total))
"####, &["900"]),
        ("test_destructuring", r####"import { print } from "std/io"
import { toString } from "std/string"

val person = { "name": "Bob", "age": 42 }
val { name, age } = person
print(name)
print(toString(age))

val [first, second] = ["a", "b"]
print(first)
print(second)
"####, &["Bob", "42", "a", "b"]),
        // Regression (wrapper-ABI bug): `[1,2,3].map(namedFn)` passes the named function as a
        // `Function` value to `map`, hitting the same boxed-vs-concrete closure-wrapper mismatch.
        ("test_named_fn_in_map", r####"import { print } from "std/io"
import { toString } from "std/string"
import { map, for } from "std/iter"

val dbl = (x: Int32): Int32 => x * 2
[1, 2, 3].map(dbl).for(v => print(toString(v)))
"####, &["2", "4", "6"]),
        // flatMap whose inner lambda returns a packed-record array (e.g. `j => [j, j]` where j: Journey):
        // `alloc_output_array` emits `Intrinsic::ArrayAlloc` which must allocate a 0xFD sealed-pointer
        // array when the element type is a sealed record, NOT a 0xFF tagged array. If 0xFF is allocated but
        // 0xFD field-read logic is applied the field access GPFs. Regression for the ArrayAlloc 0xFF/0xFD
        // mismatch in lin-codegen intrinsics.rs.
        ("test_flatmap_packed_record_output_array_repr", r####"import { print } from "std/io"
import { flatMap } from "std/iter"
import { length } from "std/array"
import { toString } from "std/string"

type Leg = { "origin": String }
type Journey = { "legs": Leg[], "dep": UInt32, "arr": UInt32 }

val f = (xs: Journey[]): Journey[] =>
  return xs.flatMap(j => [j, j])

val js: Journey[] = [{ "legs": [{ "origin": "A" }], "dep": 1u32, "arr": 2u32 }]
val out = f(js)
print(toString(length(out)))
val dep = out[0]["dep"]
print(toString(dep))
"####, &["2", "1"]),
        // `is Error` is a structural shape check on {type, message} — a plain object without those
        // fields must NOT match (a bare object-tag check would wrongly match any object).
        ("test_is_error_does_not_match_plain_object", r####"import { print } from "std/io"

val obj = { "name": "alice", "age": 30 }
match obj
  is Error => print("error")
  else => print("not error")
"####, &["not error"]),
        // Width subtyping through a normal (non-generic) function parameter: an `OldPerson` value (= Person
        // + an extra `pension` field) is assignable where a `Person` is expected. Extras must NOT be
        // rejected by the omission fix.
        ("test_record_extras_into_fn_param_accepted", r####"import { print } from "std/io"
type Person = { "name": String, "age": Int32 }
type OldPerson = { "name": String, "age": Int32, "pension": Int32 }
val sayHello = (p: Person): String =>
  return "Hello ${p["name"]}"
val o: OldPerson = { "name": "Bob", "age": 70, "pension": 100 }
print(sayHello(o))
"####, &["Hello Bob"]),
        ("test_match_json_arm_plus_object_arm_against_declared_object_return", r####"import { print } from "std/io"
type R = { "status": Int32, "headers": AnyVal, "body": String }
val other = (): AnyVal => { "status": 200, "headers": { "a": 1 }, "body": "ok" }
val no: R = { "status": 404, "headers": { "a": 1 }, "body": "no" }
val show = (r: R | Error): Null =>
  match r
    is Error => print("error")
    else => print(r["body"])
val handle = (b: Boolean): R | Error =>
  return match b
    is true => R.fromJson(other())
    else => no
show(handle(true))
show(handle(false))
"####, &["ok", "no"]),
        ("test_match_is_narrowed_json_arm_plus_object_arm", r####"import { print } from "std/io"
type Rn = { "status": Int32, "headers": AnyVal, "body": String }
val parsed = (): AnyVal => { "status": 200, "headers": { "a": 1 }, "body": "ok" }
val fallback: Rn = { "status": 404, "headers": { "a": 1 }, "body": "no" }
val narrowed = (v: AnyVal): Rn =>
  return match v
    is Rn => v
    else => fallback
print(narrowed(parsed())["body"])
print(narrowed(1)["body"])
print("status ${narrowed(parsed())["status"]}")
"####, &["ok", "no", "status 200"]),
        // REGRESSION: a flat scalar Int32[] (NOT a sealed-record array) must keep its flat
        // representation and behavior — the new SEALED_ARRAY_TAG path must not perturb flat arrays.
        ("test_sealed_array_regression_flat_scalar_array_unchanged", r####"
import { print } from "std/io"
import { length } from "std/array"
val nums: Int32[] = [3, 1, 4, 1, 5, 9]
print("${nums[0]} ${nums[5]} ${length(nums)}")
val sum = (a: Int32[], i: Int32, acc: Int32): Int32 =>
  return if i == length(a) then acc else sum(a, i + 1, acc + a[i])
print("${sum(nums, 0, 0)}")
"####, &["3 9 6", "23"]),
        // REGRESSION (heap-corruption bug): pushing a record into a sealed SCALAR-record array.
        // A `Pt[]` is a contiguous, header-less, packed-scalar-stride buffer (`lin_sealed_array_alloc`,
        // elem_tag 0xFE). Before the fix the monomorphized `push$<Pt>` body materialized a BOXED
        // LinObject and tagged-pushed it (TAG_OBJECT) into the packed buffer → pointer-sized write into
        // a scalar-stride slot → `realloc(): invalid next size` / ASan heap-buffer-overflow in
        // lin_array_push. Now `Intrinsic::Push` routes a sealed-array receiver to
        // `lin_sealed_array_push_struct_retaining` (contiguous payload copy). Stage-3 tests dodged this
        // by using array LITERALS only.
        ("test_sealed_array_push_scalar_record", r####"
import { print } from "std/io"
import { push, length } from "std/array"
type Pt = { "x": Int32, "y": Int32 }
val pts: Pt[] = [{ "x": 0, "y": 0 }]
push(pts, { "x": 1, "y": 10 })
push(pts, { "x": 2, "y": 20 })
push(pts, { "x": 3, "y": 30 })
push(pts, { "x": 4, "y": 40 })
push(pts, { "x": 5, "y": 50 })
print("${length(pts)} ${pts[0]["x"]} ${pts[5]["y"]} ${pts[3]["x"]}")
"####, &["6 0 50 3"]),
        // A Float64-field scalar record array: the packed stride is 8-byte doubles. Push must copy the
        // 8-byte-per-field payload into the contiguous slot, not box-and-tag-push.
        ("test_sealed_array_push_float64_record", r####"
import { print } from "std/io"
import { push, length } from "std/array"
type Vec2 = { "x": Float64, "y": Float64 }
val vs: Vec2[] = [{ "x": 1.5, "y": 2.5 }]
push(vs, { "x": 3.25, "y": 4.75 })
push(vs, { "x": 5.5, "y": 6.5 })
print("${length(vs)} ${vs[0]["x"]} ${vs[2]["y"]} ${vs[1]["x"]}")
"####, &["3 1.5 6.5 3.25"]),
        // A user-defined non-generic `type Record = { … }` must still type-check (the builtin only
        // applies in `Record<…>` applied position with no user decl). Mirrors examples/report.
        ("test_utility_record_user_shadow_still_checks", r####"import { print } from "std/io"

type Record = { "label": String, "count": Int32 }

val rec: Record = { "label": "hello", "count": 3 }
print(rec["label"])
"####, &["hello"]),
        // { ...acc, [k]: v } infers { String: Int32 } and merges spread + computed entry.
        ("test_computed_key_spread_plus_computed", r####"import { print } from "std/io"
type M = { String: Int32 }
val g = (acc: M, k: String, v: Int32): M => { ...acc, [k]: v }
val m1: M = { "a": 1 }
val m2 = g(m1, "b", 2)
print("${m2["a"] ?? -1}")
print("${m2["b"] ?? -1}")
print("${m2["missing"] ?? -1}")
"####, &["1", "2", "-1"]),
        // A self tail call with a flat nullable accumulator argument.
        ("test_flat_nullable_tco", r####"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null => if i % 3 == 0 then null else i * 100000

val go = (i: Int32, acc: Int32 | Null): Int32 | Null =>
  return if i == 0 then acc else go(i - 1, pick(i))
print(toString(go(10, null)))
"####, &["100000"]),
        // #196 review: an empty literal's type slot is tracked by its own element index, so a spread
        // before or after it cannot be updated by mistake.
        ("test_flatten_empty_literal_after_spread_of_empties", r####"import { print } from "std/io"
import { flatten } from "std/iter"
val e: Int32[][] = [[2]]
print([[1], ...e, []].flatten())
print([[], ...e, [3]].flatten())
"####, &["[1, 2]", "[2, 3]"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_records_3() {
    run_cases(&[
        // Path-8 Step 8.1: array-producing fused terminals (`map`/`filter`) over a record chain — each is one
        // pass building a single result array (no intermediate per-stage array). Asserts the kept elements'
        // VALUES and order survive the fused projection/predicate (not just no-crash).
        ("test_fused_record_chain_array_terminals", r####"import { print } from "std/io"
import { toString } from "std/string"
import { map, filter } from "std/iter"
import { length } from "std/array"

type Trip = { "id": Int32, "dur": Int32, "dist": Int32 }
val trips: Trip[] = [
  { "id": 1, "dur": 10, "dist": 100 },
  { "id": 2, "dur": 20, "dist": 200 },
  { "id": 3, "dur": 30, "dist": 300 },
  { "id": 4, "dur": 40, "dist": 400 }
]
// map TERMINAL: filter(dur>15) then project dist -> [200, 300, 400]
val ds: Int32[] = trips.filter(t => t["dur"] > 15).map(t => t["dist"])
print(toString(length(ds)))
print(toString(ds[0]))
print(toString(ds[2]))
// filter TERMINAL: project dist then filter(>150) -> [200, 300, 400]
val bs: Int32[] = trips.map(t => t["dist"]).filter(x => x > 150)
print(toString(length(bs)))
print(toString(bs[0]))
"####, &["3", "200", "400", "3", "200"]),
        ("test_object_rest_destructuring", r####"import { print } from "std/io"
import { toString } from "std/string"

val person = { "name": "Bob", "age": 42, "city": "London" }
val { name, ...rest } = person
print(name)
print(toString(rest["age"]))
print(toString(rest["city"]))
"####, &["Bob", "42", "London"]),
        ("test_object_equality_deep", r####"import { print } from "std/io"
import { toString } from "std/string"

val a = { "x": { "y": [1, 2] } }
val b = { "x": { "y": [1, 2] } }
val c = { "x": { "y": [1, 3] } }
print(toString(a == b))
print(toString(a == c))
"####, &["true", "false"]),
        // Self-recursion returning a record must still work (it TCO's; this guards against the fix
        // perturbing the single-function path).
        ("test_self_recursion_returning_record_still_works", r####"import { print } from "std/io"
import { toString } from "std/string"
type R = { "v": Int32 }
val f = (n: Int32): R =>
  return if n <= 0 then { "v": 7 } else f(n - 1)
print(toString(f(5)["v"]))
"####, &["7"]),
        // ADR-028 (KIND_STRLIT) must NOT regress plain String fields: they still encode as KIND_STRING and accept
        // any string value (only StrLit fields are value-checked).
        ("test_from_json_plain_string_field_accepts_any", r####"import { print } from "std/io"
import { fromJson } from "std/json"
type Person = { "name": String, "age": Int32 }
val r = Person.fromJson({ "name": "anything goes", "age": 5 })
match r
  is Error => print("err")
  else => print("ok ${r["name"]}")
"####, &["ok anything goes"]),
        // ───────────────────────── Sealed records — Stage 1 ─────────────────────────
        // Unboxed packed-struct layout + constant-offset field access for sealed all-scalar record
        // types. See ADR-026 + SPECIFICATION §5.9.1 (sealed records, Stage 1).
        // (a) Construct a sealed all-scalar record and read every field — correct values via the
        // constant-offset unboxed-struct path.
        ("test_sealed_scalar_construct_and_field_read", r####"
import { print } from "std/io"
type Point3 = { "x": Int32, "y": Int32, "z": Float64 }
val p: Point3 = { "x": 10, "y": 20, "z": 1.5 }
print("${p["x"]} ${p["y"]} ${p["z"]}")
print("${p["x"] + p["y"]}")
"####, &["10 20 1.5", "30"]),
        // ───────────────────── Arrays of sealed scalar records (Stage 3) ─────────────────────
        // A `MyType[]` of an ALL-SCALAR sealed record is stored as a CONTIGUOUS, UNBOXED, header-less
        // buffer (elem_tag 0xFE), not an array of boxed LinObjects. `arr[i].f` is a constant-stride GEP +
        // scalar load (no per-element box / lin_object_get). See §3.11 / §5 Stage 3.
        // Construct a Point[] literal, read whole elements and their fields by constant-offset.
        ("test_sealed_array_construct_index_field_read", r####"
import { print } from "std/io"
type Point = { "x": Int32, "y": Int32 }
val pts: Point[] = [{ "x": 1, "y": 2 }, { "x": 3, "y": 4 }, { "x": 5, "y": 6 }]
print("${pts[0]["x"]} ${pts[0]["y"]}")
print("${pts[1]["x"]} ${pts[2]["y"]}")
val first = pts[0]
print("${first["x"] + first["y"]}")
"####, &["1 2", "3 6", "3"]),
        // REGRESSION: pushing into a flat Int32[] must keep the flat representation (lin_push_dyn path),
        // unaffected by the sealed-array Push routing.
        ("test_sealed_array_push_regression_flat_int_array_unchanged", r####"
import { print } from "std/io"
import { push, length } from "std/array"
val nums: Int32[] = [3, 1, 4]
push(nums, 1)
push(nums, 5)
push(nums, 9)
print("${length(nums)} ${nums[0]} ${nums[5]}")
"####, &["6 3 9"]),
        // xs.reduce({}, (acc, x) => { ...acc, [x]: 1 }) builds a presence map.
        ("test_computed_key_reduce_builds_map", r####"import { print } from "std/io"
import { reduce } from "std/iter"
type M = { String: Int32 }
val xs = ["alpha", "beta", "gamma"]
val m: M = xs.reduce({}, (acc: M, x: String): M => { ...acc, [x]: 1 })
print("${m["alpha"] ?? -1}")
print("${m["beta"] ?? -1}")
print("${m["gamma"] ?? -1}")
print("${m["missing"] ?? -1}")
"####, &["1", "1", "1", "-1"]),
        // A deep self tail call with a flat nullable accumulator argument.
        ("test_flat_nullable_tco2", r####"import { print } from "std/io"
import { toString } from "std/string"
val go = (i: Int32, acc: Int32 | Null): Int32 | Null =>
  return if i == 0 then acc else go(i - 1, if i % 3 == 0 then null else i * 100000)
print(toString(go(10, null)))
print(toString(go(20000000, null)))
"####, &["100000", "100000"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_records_4() {
    run_cases(&[
        ("test_object_shorthand_construction", r####"import { print } from "std/io"
import { toString } from "std/string"

val name = "Linus"
val age = 42
val json2 = { name }
val json3 = { "title": "Engineer", name, "age": age }
print(json2["name"])
print(toString(json3["title"]))
print(json3["name"])
print(toString(json3["age"]))
"####, &["Linus", "Engineer", "Linus", "42"]),
        // A statically-Float32 field stored into an object TaggedVal then read DYNAMICALLY (the
        // object is AnyVal-typed, so the read routes through the runtime's tag-driven
        // lin_tagged_to_string). Codegen tagged the slot TAG_FLOAT32 (4) but wrote an f64-bits
        // payload (the value is fpext'd to f64 before storing); the runtime reads a TAG_FLOAT32
        // payload as `f32::from_bits(payload as u32)` → the low 32 bits of 1.5f64's pattern are 0
        // → it printed 0.0 / JSON "f": 0. Now stored as TAG_FLOAT64 with f64 bits → reads back 1.5.
        ("test_float32_object_field_roundtrips", r####"import { print } from "std/io"
import { toString } from "std/string"

val obj: AnyVal = { "f": 1.5f32, "n": 7 }
print(toString(obj["f"]))   // 1.5  (was 0.0)
print(toString(obj["n"]))   // 7
print(toString(obj))        // {"f": 1.5, "n": 7}  (was "f": 0)
"####, &["1.5", "7", "{\"f\": 1.5, \"n\": 7}"]),
        // Regressions the generic `for` exposed and fixed: (1) `for` over an opaque `Iterator`
        // (element TypeVar defaults to AnyVal); (2) `for` over a `T[] | Null` map lookup (Null is a
        // no-op receiver); (3) `if`/`match` whose `else`/`is Null` branch is an empty `[]` no longer
        // mis-infers the result as `Never[]` — the non-empty branch's element type dominates.
        ("test_for_over_iterator_and_nullable_and_empty_branches", r####"import { print } from "std/io"
import { toString } from "std/string"
import { iter, for } from "std/iter"
val it = iter(() => 0, i => i < 3, i => i + 1, i => i * 10)
it.for(x => print(toString(x)))
val pick = (m: { String: Int32[] }, k: String): Null =>
  val xs = match m[k]
    is Null => []
    else => m[k]
  xs.for(v => print(toString(v)))
pick({ "a": [7, 8] }, "a")
pick({ "a": [7, 8] }, "missing")
"####, &["0", "10", "20", "7", "8"]),
        ("test_if_json_arm_plus_object_arm_against_declared_object_return", r####"import { print } from "std/io"
type R = { "status": Int32, "headers": AnyVal, "body": String }
val other = (): AnyVal => { "status": 200, "headers": { "a": 1 }, "body": "ok" }
val no: R = { "status": 404, "headers": { "a": 1 }, "body": "no" }
val show = (r: R | Error): Null =>
  match r
    is Error => print("error")
    else => print(r["body"])
val handle = (b: Boolean): R | Error =>
  return if b then R.fromJson(other()) else no
show(handle(true))
show(handle(false))
"####, &["ok", "no"]),
        ("test_if_is_narrowed_json_arm_plus_object_arm", r####"import { print } from "std/io"
type Rn = { "status": Int32, "headers": AnyVal, "body": String }
val parsed = (): AnyVal => { "status": 200, "headers": { "a": 1 }, "body": "ok" }
val fallback: Rn = { "status": 404, "headers": { "a": 1 }, "body": "no" }
val narrowed = (v: AnyVal): Rn =>
  return if v is Rn then v else fallback
print(narrowed(parsed())["body"])
print(narrowed(1)["body"])
"####, &["ok", "no"]),
        // REGRESSION (RAPTOR `routeScanner` hot path): DIRECT INDEXED access of a nested packed
        // sealed-record-array field — `t["stopTimes"][i]["departureTime"]` where `t: Trip` and
        // `Trip = { …, stopTimes: StopTime[] }`. The repr pass's `FieldGet`/`SealedArrayFieldGet`
        // analyze arms previously did NOT classify a nested sealed-ARRAY field (only scalar / sum /
        // sealed-struct), so `t["stopTimes"]` folded to `Boxed(Opaque)` while the old gate predicate +
        // codegen read it `Packed(sealed array)` — a `repr.rs` oracle disagreement (debug panic) and a
        // release-build SEGFAULT (codegen reads packed, repr says boxed → garbage pointer). Distinct
        // from the `.for()` iteration path: this is the indexed read the scanner uses.
        ("test_nested_sealed_array_field_direct_index", r####"
import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type StopTime = { "stop": String, "arrivalTime": Int32, "departureTime": Int32 }
type Trip = { "tripId": String, "stopTimes": StopTime[] }
val trips: Trip[] = []
push(trips, { "tripId": "t1", "stopTimes": [
  { "stop": "A", "arrivalTime": 5, "departureTime": 7 },
  { "stop": "B", "arrivalTime": 20, "departureTime": 22 }
] })
val t: Trip = trips[0]
val st0: StopTime = t["stopTimes"][0]
val st1: StopTime = t["stopTimes"][1]
print("${st0["departureTime"]} ${st1["arrivalTime"]} ${st0["stop"]} ${st1["stop"]}")
print(toString(t["stopTimes"][1]["departureTime"]))
"####, &["7 20 A B", "22"]),
        // REGRESSION: `arr[i] = { .. }` over a SCALAR sealed-record array, performed inside a CALLEE
        // (recursive overwrite loop). In a callee context the RHS structural literal is typed as an
        // UNSEALED `{x,y}` object and lowered to a BOXED `lin_object_alloc`, not a packed sealed struct.
        // `compile_ir_index_set` passes the value straight to `lin_sealed_array_set`, which memcpy's
        // `value + SEALED_HEADER` into the slot — reading garbage from a boxed object's header. The fix
        // projects a representation-mismatched RHS into a fresh sealed struct first (and releases it after
        // the set takes its retained copy). Without it this read garbage / crashed.
        ("test_sealed_array_index_set_in_callee", r####"
import { print } from "std/io"
import { length } from "std/array"
type Pt = { "x": Int32, "y": Int32 }
val overwrite = (arr: Pt[], i: Int32): Int32 =>
  return if i == length(arr) then 0 else
    val _ = arr[i] = { "x": i * 2, "y": i * 3 }
    overwrite(arr, i + 1)
val main = (): Null =>
  val pts: Pt[] = [{ "x": 0, "y": 0 }, { "x": 1, "y": 1 }, { "x": 2, "y": 2 }]
  val _ = overwrite(pts, 0)
  print("${pts[0]["x"]} ${pts[1]["y"]} ${pts[2]["x"]}")
val _ = main()
"####, &["0 3 4"]),
        // REGRESSION (bedrock-qbox2): a named record type containing a Function-typed field (e.g.
        // `type Config = { "fn": (Int32) => Int32, "value": Int32 }`) is NOT a packed sealed struct
        // (Function fields are not sealed-eligible). When the CALLER function appears textually BEFORE
        // the CALLEE in source order, the callee is forward-declared with `Named("Config")` as its
        // param type. The IR lowerer's `lower_coerce_arg` checked for `Object{sealed:false}` and
        // returned early — but the expanded `Config` type is `Object{sealed:true}` (set by
        // `expand_named_body`'s seal point) even though it is NOT a packed struct. This caused the
        // `is_union_ty(Named) = true` fallthrough to box the raw `LinMap*` arg into a 16-byte
        // `TaggedVal*` shell via `lin_box_map`. The callee then called `lin_map_get(TaggedVal*, key)`
        // reading 8 bytes past the 16-byte region — a heap-buffer-overflow.
        // Additionally, `arg_box_is_caller_owned_shell` returned true for the same (Object, Named)
        // pair, so after the (now-unwrapped) call `lin_tagged_free_box` was called on the raw
        // `LinMap*` pointer → use-after-free / segfault.
        // Fix: in `lower_coerce_arg`, extend the pass-through guard to cover `Object{sealed:true}`
        // that is NOT a packed struct; in `arg_box_is_caller_owned_shell`, exclude Object→Named pairs
        // (no box shell was created, so none should be freed).
        ("test_named_param_with_fn_field_caller_before_callee", r####"
import { print } from "std/io"
import { toString } from "std/string"

type Processor = {
  "fn": (Int32) => Int32,
  "value": Int32
}

val run = (p: Processor, x: Int32): Int32 =>
  val r = compute(p, x)
  return r

val compute = (p: Processor, x: Int32): Int32 =>
  val fn = p["fn"]
  val v = p["value"]
  return fn(x) + v

val p: Processor = {
  "fn": (x: Int32) => x * 3,
  "value": 10
}
val result = run(p, 7)
print(toString(result))
"####, &["31"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_records_5() {
    run_cases(&[
        // The `{ String: AnyVal } | {}` parameter still accepts all three valid object shapes: a record
        // literal, a typed index-signature map, and an `AnyVal` value carrying an object.
        ("test_keys_values_entries_accept_record_map_json", r####"import { keys, values, entries } from "std/object"
import { length } from "std/array"
import { print } from "std/io"
import { toString } from "std/string"
val rec = { "a": 1, "b": 2 }
print(toString(length(keys(rec))))
val m: { String: Int32 } = { "x": 10, "y": 20 }
print(toString(length(values(m))))
val j: AnyVal = { "p": 1 }
print(toString(length(entries(j))))
"####, &["2", "2", "1"]),
        // ───────────────────────── Intersection types `&` (ADR-013) ─────────────────────────
        // Record-only intersection: `A & B` merges field maps into a plain Type::Object. `&` binds
        // tighter than `|`. Named `type T = A & B` inherits named=sealed via expand_named_body.
        // The author's motivating example: OldPerson = Person & { wisdom } has all 3 fields, and a
        // `(person: Person)` function accepts an OldPerson via width subtyping.
        ("test_intersection_authors_example_person_oldperson", r####"
import { print } from "std/io"
type Person = { "age": UInt8, "name": String }
type OldPerson = Person & { "wisdom": Boolean }
val sayHello = (person: Person) => print("Hello ${person["name"]}")
val elder: OldPerson = { "age": 99u8, "name": "Yoda", "wisdom": true }
sayHello(elder)
print("wise: ${elder["wisdom"]}")
"####, &["Hello Yoda", "wise: true"]),
        // Path-9C seal-propagation symmetry: an object literal with a nested sealed-record ARRAY field,
        // built by a function returning the named record then read back, must round-trip correctly. The
        // producer (`mkTrip`'s `{ "stopTimes": [{ … }] }` literal) is now DIRECTED against the sealed
        // `StopTime[]` field type, so it adopts the SEALED element representation — matching what the
        // consumer (`trip["stopTimes"][i]`) reads it back at. Before the fix the producer fell to
        // undirected inference and built a BOXED `Object[]` while the consumer read it PACKED (the gate
        // admits this all-scalar record): a silent mis-read (`{ "arr": 33 }` read back as `0`). All-scalar
        // fields here so the field is packable under the current scalar+Bool gate — this asserts the two
        // sides agree at the gate's live edge.
        ("test_nested_sealed_record_array_field_producer_consumer_symmetry", r####"import { print } from "std/io"

type StopTime = { "arr": Int32, "dep": Int32 }
type Trip = { "tripId": Int32, "stopTimes": StopTime[] }

val mkTrip = (id: Int32): Trip =>
  return { "tripId": id, "stopTimes": [{ "arr": 11, "dep": 22 }, { "arr": 33, "dep": 44 }] }

val main = () =>
  val t = mkTrip(7)
  val s0 = t["stopTimes"][0]
  val s1 = t["stopTimes"][1]
  print("${t["tripId"]} ${s0["arr"]} ${s0["dep"]} ${s1["arr"]} ${s1["dep"]}")
main()
"####, &["7 11 22 33 44"]),
        ("test_utility_record_and_function_ops", r####"import { print } from "std/io"

type Flags = Record<"a" | "b", Boolean>
type F = (Int32, String) => Boolean
type Ret = ReturnType<F>
type Params = Parameters<F>

val flags: Flags = { "a": true, "b": false }
val r: Ret = true
val ps: Params = [3, "x"]

print(if flags["a"] then "yes" else "no")
print(if r then "t" else "f")
print(ps[1])
"####, &["yes", "t", "x"]),
        // Integer-keyed computed key: the inferred literal type follows the key expression
        // (`{ Int32: Int32 }`), not a hard-coded `{ String: V }`; inserted via lin_map_set_int.
        ("test_computed_key_reduce_int_frequency", r####"import { print } from "std/io"
import { reduce } from "std/iter"
val nums: Int32[] = [1, 2, 2, 7]
val empty: { Int32: Int32 } = {}
val freq = nums.reduce(empty, (acc, id) => { ...acc, [id]: (acc[id] ?? 0) + 1 })
print(freq[1] ?? -1)
print(freq[2] ?? -1)
print(freq[7] ?? -1)
print(freq[3] ?? -1)
"####, &["1", "2", "1", "-1"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_records_6() {
    run_cases(&[
        // `A & B & C` (left-assoc) merges all three field maps.
        ("test_intersection_three_way_all_fields", r####"
import { print } from "std/io"
type A = { "a": Int32 }
type B = { "b": Int32 }
type C = { "c": Int32 }
type ABC = A & B & C
val x: ABC = { "a": 1, "b": 2, "c": 3 }
print("${x["a"] + x["b"] + x["c"]}")
"####, &["6"]),
        // A sealed record has EXACTLY its declared fields. Reading a key NOT in the shape (here the
        // extra "wisdom" that was stripped when the wider literal was assigned to a Person) used to
        // PANIC in codegen (`sealed_field_layout: field "wisdom" not in record`). It must instead
        // follow safe-access (§6.1: missing object key → Null), matching the checker's warning that
        // the field does not exist. Also asserts in-shape reads still work and the extra was stripped.
        ("test_sealed_out_of_shape_field_read_is_null_not_panic", r####"
import { print } from "std/io"
import { keys } from "std/object"
import { length } from "std/array"
type Person = { "name": String, "age": Int32 }
val wide = { "name": "Doris", "age": 70, "wisdom": true }
val p: Person = wide
print(if p["wisdom"] == null then "absent" else "present")
print(p["name"])
print("${p["age"]}")
print("${keys(p).length()}")
"####, &["absent", "Doris", "70", "2"]),
        // { [k]: v } infers { String: Int32 } and the entry is readable at runtime.
        ("test_computed_key_single_entry_map", r####"import { print } from "std/io"
type M = { String: Int32 }
val f = (k: String, v: Int32): M => { [k]: v }
val m = f("hello", 42)
print("${m["hello"] ?? -1}")
print("${m["missing"] ?? -1}")
"####, &["42", "-1"]),
        ("test_object_invert_round_trips_native_types", r####"import { invert } from "std/object"
import { print } from "std/io"
val inv = { 0: "r", 1: "o" }.invert()
val r: Int32 = inv["r"] ?? -1
print(r + 1)
val ages: { String: Int32 } = { "ann": 30 }
print(ages.invert()[30] ?? "none")
print({ 0: "r", 1: "o" }.invert().invert() == { 0: "r", 1: "o" })
"####, &["1", "ann", "true"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_records_7() {
    run_cases(&[
        // `A & B | C` parses as `(A & B) | C`: a value satisfying just `A & B` and a value satisfying
        // just `C` are both valid; a value with only `A`'s field is NOT.
        ("test_intersection_precedence_amp_tighter_than_pipe", r####"
import { print } from "std/io"
type A = { "a": Int32 }
type B = { "b": Int32 }
type C = { "c": Int32 }
type T = A & B | C
val x: T = { "a": 1, "b": 2 }
val y: T = { "c": 3 }
print("ok")
"####, &["ok"]),
        // Indexing a sealed record with a NON-LITERAL key (`p[k]`) can't resolve a packed-struct slot
        // by offset; the old code read the packed struct as a LinObject and crashed the runtime.
        // Codegen now materializes the sealed record to a boxed object and does the dynamic lookup:
        // a present key returns its value, an absent key (a stripped extra) returns Null.
        ("test_sealed_dynamic_key_index_no_panic", r####"
import { print } from "std/io"
type Person = { "name": String, "age": Int32 }
val wide = { "name": "Doris", "age": 70, "wisdom": true }
val p: Person = wide
val present = "name"
val absent = "wisdom"
print(p[present])
print(if p[absent] == null then "dyn-absent" else "dyn-present")
"####, &["Doris", "dyn-absent"]),
        // Flat `Scalar | Null` temps (`{ i1, i64 }`) are proven by `repr::mark_flat_nullable`; every other
        // consumer of a `Scalar | Null` call result sees an owned boxed value. Each program below used to
        // miscompile, fail LLVM verification or crash when its consumer was not flat-aware.
        // A flat nullable call result stored as array literal elements.
        ("test_flat_nullable_arrelem", r####"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null => if i % 3 == 0 then null else i * 100000

val f = (i: Int32): (Int32 | Null)[] => [pick(i), pick(i + 1), pick(i + 2)]
print(toString(f(3)))
"####, &["[null, 400000, 500000]"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_records_8() {
    run_cases(&[
        // A wider literal (extra field) binds to an `&`-defined type; extras are projected away.
        ("test_intersection_extras_projected_at_boundary", r####"
import { print } from "std/io"
type Person = { "age": UInt8, "name": String }
type OldPerson = Person & { "wisdom": Boolean }
val src = { "age": 1u8, "name": "x", "wisdom": true, "extra": 9 }
val p: OldPerson = src
print("${p["name"]}")
"####, &["x"]),
        // (d) Equality is order-independent and crosses representations: a sealed value equals a
        // same-shape boxed AnyVal/anonymous value, and two sealed values of the same type compare
        // field-wise.
        ("test_sealed_eq_same_shape_as_json_is_true", r####"
import { print } from "std/io"
type P = { "x": Int32, "y": Int32 }
val a: P = { "x": 1, "y": 2 }
val b: P = { "x": 1, "y": 2 }
val c: P = { "x": 9, "y": 2 }
val anon = { "x": 1, "y": 2 }
print("${a == b}")
print("${a == c}")
print("${a == anon}")
print("${anon == a}")
"####, &["true", "false", "true", "true"]),
        // A flat nullable call result compared with a scalar.
        ("test_flat_nullable_cmp", r####"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null => if i % 3 == 0 then null else i * 100000

val f = (n: Int32): Boolean =>
  val x = pick(n)
  return x == 400000
print(toString(f(4)))
print(toString(f(3)))
"####, &["true", "false"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_records_9() {
    run_cases(&[
        // Out-of-shape field access on a SEALED-RECORD ARRAY element (`arr[i]["gone"]`) must also be
        // Null, not a panic. The array is typed to Person[]; the source literals carry an extra field
        // that the sealed element layout does not include.
        ("test_sealed_array_out_of_shape_field_read_is_null", r####"
import { print } from "std/io"
type Person = { "name": String, "age": Int32 }
val people: Person[] = [{ "name": "A", "age": 1, "gone": 9 }, { "name": "B", "age": 2, "gone": 8 }]
print(people[0]["name"])
print("${people[1]["age"]}")
print(if people[0]["gone"] == null then "elem-absent" else "elem-present")
"####, &["A", "2", "elem-absent"]),
        // (e) A sealed record narrowed in a match/`is` arm: field reads on the narrowed binding work.
        ("test_sealed_in_match_is_arm", r####"
import { print } from "std/io"
type Cmd = { "kind": Int32, "arg": Int32 }
val describe = (c: AnyVal): String =>
  return match c
    is Cmd => "cmd ${c["kind"]}/${c["arg"]}"
    else => "other"
val x: Cmd = { "kind": 2, "arg": 5 }
print(describe(x))
print(describe({ "kind": 7, "arg": 8 }))
print(describe(42))
"####, &["cmd 2/5", "cmd 7/8", "other"]),
        // Array spread: prepend a scalar and spread in the middle, append after.
        ("test_array_spread_prepend_append", r####"import { print } from "std/io"
import { toString } from "std/string"
val a = [1, 2]
val d = [0, ...a, 5]
print(toString(d))
"####, &["[0, 1, 2, 5]"]),
        // Inferred `{ [k]: v }` with an integer key → `{ Int32: String }`; checked against an
        // annotated `{ Int64: String }` (computed + static int keys, negative key); UInt8 keys
        // (dense representation); and `{ ...m, 3: v }` (int literal key beside a spread).
        ("test_computed_key_int_map_inferred_and_checked", r####"import { print } from "std/io"
val k: Int32 = 7
val m = { [k]: "seven" }
print(m[7] ?? "none")
print(m[8] ?? "none")
val big: Int64 = -5
val m2: { Int64: String } = { [big]: "neg", 6: "six", [k + 1]: "eight" }
print(m2[-5] ?? "none")
print(m2[6] ?? "none")
print(m2[8] ?? "none")
val b: UInt8 = 200
val dense: { UInt8: Boolean } = { [b]: true }
print(dense[b] ?? false)
val m3 = { ...m, 3: "three" }
print(m3[3] ?? "none")
print(m3[7] ?? "none")
val mk = (key: Int32, v: String): { Int32: String } => { ...m, [key]: v }
print(mk(9, "nine")[9] ?? "none")
"####, &["seven", "none", "neg", "six", "eight", "true", "three", "seven", "nine"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_records_10() {
    run_cases(&[
        // Two sealed arrays of equal shape compare equal (via the materialized tagged view); a differing
        // element makes them unequal.
        ("test_sealed_array_equality_same_shape", r####"
import { print } from "std/io"
type P = { "x": Int32, "y": Int32 }
val a: P[] = [{ "x": 1, "y": 2 }, { "x": 3, "y": 4 }]
val b: P[] = [{ "x": 1, "y": 2 }, { "x": 3, "y": 4 }]
val c: P[] = [{ "x": 1, "y": 2 }, { "x": 9, "y": 4 }]
print("${a == b}")
print("${a == c}")
"####, &["true", "false"]),
        // A flat nullable call result returned from a map callback.
        ("test_flat_nullable_mapcb", r####"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null => if i % 3 == 0 then null else i * 100000

val f = (xs: Int32[]): (Int32 | Null)[] => xs.map(x => pick(x))
print(toString(f([1, 2, 3, 4])))
"####, &["[100000, 200000, null, 400000]"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_records_11() {
    run_cases(&[
        // A heap RECORD union on the left: non-null keeps the record, null falls to the default
        // record. The result is usable as the record type (field read works without narrowing).
        ("test_coalesce_record_left", r####"import { print } from "std/io"
type Point = { "x": Int32, "y": Int32 }

val present: Point | Null = { "x": 1, "y": 2 }
val absent: Point | Null = null
val a = present ?? { "x": 0, "y": 0 }
val b = absent ?? { "x": 7, "y": 8 }
print("${a["x"]} ${a["y"]}")
print("${b["x"]} ${b["y"]}")
"####, &["1 2", "7 8"]),
        // A flat nullable call result merged by an if/else phi.
        ("test_flat_nullable_phi", r####"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null => if i % 3 == 0 then null else i * 100000

val f = (c: Boolean, i: Int32): Int32 =>
  val x = if c then pick(i) else pick(i + 1)
  return if x is Int32 then x else -1
print(toString(f(true, 4)))
print(toString(f(true, 3)))
"####, &["400000", "-1"]),
        // #74 review follow-ups: uppercase binders keep binding outside type contexts; `Error` and
        // other types work as field type tests; non-object scrutinees fail the test safely.
        ("test_object_pattern_type_subpatterns_edge_cases", r####"import { print } from "std/io"
import { toString } from "std/string"
import { for } from "std/iter"

val { "Count": Count } = { "Count": 3 }
print(toString(Count))
val addP = ({ "V": V }: { "V": Int32 }): Int32 => V + 1
print(toString(addP({ "V": 4 })))
[{ "K": 7 }].for(({ "K": K }: { "K": Int32 }) => print(toString(K)))
val m = (x: { "v": Int32 }): String =>
  return match x
    is { "v": V } => "got ${ toString(V) }"
val err = (x: AnyVal): String =>
  return match x
    is { "r": Error } => "err"
    is { "r": String } => "str"
    else => "other"
val sane = (x: AnyVal): String =>
  return match x
    is { "c": Int32 } => "int"
    else => "other"
print(m({ "v": 9 }))
print(err({ "r": { "type": "error", "message": "m" } }))
print(err({ "r": { "name": "n" } }))
print(err({ "r": "s" }))
print(sane([1, 2]))
print(sane(5))
print(sane({ "d": 1 }))
"####, &["3", "5", "7", "got 9", "err", "other", "str", "other", "other", "other"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_records_12() {
    run_cases(&[
        ("test_utility_exclude_extract_nonnullable", r####"import { print } from "std/io"

type Status = "active" | "inactive" | "pending"
type NotPending = Exclude<Status, "pending">
type OnlyActive = Extract<Status, "active">
type DefStr = NonNullable<String | Null>

val a: NotPending = "active"
val b: OnlyActive = "active"
val c: DefStr = "hi"

print(a)
print(b)
print(c)
"####, &["active", "active", "hi"]),
        // A flat nullable call result returned as a wider union.
        ("test_flat_nullable_wider", r####"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"

val pick = (i: Int32): Int32 | Null => if i % 3 == 0 then null else i * 100000

val f = (n: Int32): Int32 | String | Null =>
  return if n > 100 then "big" else pick(n)
print(toString(f(4)))
print(toString(f(3)))
print(toString(f(400)))
"####, &["400000", "null", "big"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_records_13() {
    run_cases(&[
        // Array spread: concat two arrays with `[...a, ...b]`.
        ("test_array_spread_concat", r####"import { print } from "std/io"
import { toString } from "std/string"
val a = [1, 2]
val b = [3, 4]
val c = [...a, ...b]
print(toString(c))
"####, &["[1, 2, 3, 4]"]),
        // Literal value sub-patterns bind nothing (no shadowing of an enclosing `n`/`ok`) and accept
        // negative numeric literals.
        ("test_object_pattern_literal_no_binding_and_negative", r####"import { print } from "std/io"
type S = { "n": Int32, "f": Float64 }
val ok = 1
val f = (n: Int32, s: S): String =>
  return match s
    is { "n": -1, "f": -2.5 } => "neg"
    is { "n": 0 } => "zero"
    else => "other"
print(f(5, { "n": -1, "f": -2.5 }))
print(f(5, { "n": 0, "f": 1.0 }))
print(f(5, { "n": 3, "f": 1.0 }))
val g = (x: AnyVal): String =>
  return match x
    is { "ok": true } => "yes"
    else => "no"
print(g({ "ok": true }))
print(g({ "ok": false }))
"####, &["neg", "zero", "other", "yes", "no"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_records_14() {
    run_cases(&[
        // Array spread: copy via `[...a]` is independent from original (length differs after adding element).
        ("test_array_spread_copy_independence", r####"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
val a = [1, 2]
val e = [...a, 99]
print(toString(a))
print(toString(e))
print(toString(a.length()))
print(toString(e.length()))
"####, &["[1, 2]", "[1, 2, 99]", "2", "3"]),
        // #184: bindings from object patterns over a union keep their variant types when the return type
        // is inferred (fixed on master by #203; regression test).
        ("test_object_pattern_bindings_typed_with_inferred_return", r####"import { print } from "std/io"
import { map } from "std/iter"

type Sh = { "k": "c", "r": Int32 } | { "k": "s", "w": Int32, "h": Int32 }
val s: Sh = { "k": "c", "r": 3 }
val f = (x: Sh) =>
  return match x
    is { "k": "c", "r": r } => r
    is { "k": "s", "w": w, "h": h } => w
print(f(s) + 1)
val ar = [s].map(x =>
  match x
    is { "k": "c", "r": r } => r
    is { "k": "s", "w": w, "h": h } => w)
print(ar[0] + 1)
"####, &["4", "4"]),
    ]);
}

// D3a cross-module: an imported anon-param fn is now monomorphised per-layout in the importing
// module (D3 cross-module leg). The specialised body reads/writes at the CALLER's concrete record
// offsets, so mutation through the param IS visible in the caller — same as same-module D3a.
#[test]
fn test_d3a_cross_module_anon_param_shares() {
    // Two-module fixture: imported anon-param fn `stamp`, wider record arg `w`.
    // D3 cross-module: mutation through the param IS visible (same-module D3a behaviour).
    let dir = std::env::temp_dir().join(format!("lin_d3a_xmod_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("stamp.lin"),
        "export val stamp = (r: { \"v\": Int32 }) => r[\"v\"] = 99\n").unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ stamp }} from "{}/stamp"
type Wide = {{ "v": Int32, "extra": String }}
val main = () =>
  val w: Wide = {{ "v": 1, "extra": "x" }}
  stamp(w)
  return print("v=${{w["v"]}}")
main()
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    // D3 cross-module: mutation through the imported anon-param is now visible (shares, not copies).
    assert_eq!(output, vec!["v=99"]);
}

// D3a cross-module inner-closure symbol collision guard: when the imported anon-param fn contains
// an inner named closure, cross-module specialisation must call rename_inner_fns so the spec's
// inner closure gets a distinct LLVM symbol from the original's. Without the rename, both specs
// (original + layout-specialised clone) would register the same symbol `@inner`; codegen's
// get_function dedup would keep the first body for both → wrong closure body runs for one caller.
#[test]
fn test_d3a_cross_module_inner_closure_symbol_dedup() {
    let dir = std::env::temp_dir().join(format!("lin_d3a_xmod_inner_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    // `apply` has an inner named closure `adder` and an anon-structural param `r`.
    std::fs::write(dir.join("apply.lin"), concat!(
        "export val apply = (r: { \"v\": Int32 }, delta: Int32) =>\n",
        "  val adder = (x: Int32) => x + delta\n",
        "  r[\"v\"] = adder(r[\"v\"])\n",
    )).unwrap();
    let main = format!(r#"import {{ print }} from "std/io"
import {{ apply }} from "{}/apply"
type Wide = {{ "v": Int32, "extra": String }}
val main = () =>
  val w: Wide = {{ "v": 10, "extra": "x" }}
  apply(w, 5)
  return print("v=${{w["v"]}}")
main()
"#, dir.to_str().unwrap());
    let output = run(&main);
    let _ = std::fs::remove_dir_all(&dir);
    // Inner closure runs correctly in the specialised body (v = 10 + 5 = 15).
    assert_eq!(output, vec!["v=15"]);
}

// #724 item 4: an anon-param function reached both by a direct import and as a re-homed sibling of another import was
// registered under two slots and specialised twice at the same layout.
#[test]
fn test_anon_param_function_imported_and_rehomed_is_specialised_once() {
    let proj = TempProject::new("anon_spec_once", &[(
        "lib.lin",
        "export val b1 = (o: { \"b\": Int32 }): Int32 => o[\"b\"]\n\
         export val b2 = (o: { \"b\": Int32 }): Int32 => b1(o) + 1\n",
    )]);
    let main = format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ b1, b2 }} from "{}"
val w = {{ "b": 1, "a": "s" }}
print(toString(b2(w) + b1(w)))
"#,
        proj.path("lib")
    );
    assert_eq!(run(&main), vec!["3"]);

    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_anon_once_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_anon_once_{}", id));
    fs::write(&src_path, &main).unwrap();
    let out = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let ll = fs::read_to_string(bin_path.with_extension("ll")).unwrap_or_default();
    let _ = fs::remove_file(&src_path);
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(bin_path.with_extension("ll"));
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let defs = ll.lines().filter(|l| l.starts_with("define") && l.contains("@\"b1$S")).count();
    assert!(defs == 1 && !ll.contains("__g"), "b1 was specialised {defs} times:\n{}", ll);
}

// #724 items 1 and 2, #577 item 1: a call result that only passes the param through an unrelated call is not
// param-derived, and closures over an anon param inside returned values survive the specialisation.
#[test]
fn test_anon_param_specialisation_call_result_and_returned_closures() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
val k = (o: { "b": Int32 }, p: { "b": Int32 }) => p
val h = (o: { "b": Int32 }) => k(o, { "b": 9 })
print(toString(h({ "b": 5, "a": "s" })))
val bound = (o: { "b": Int32 }) =>
  val g = () => [o]
  return g
print(toString(bound({ "b": 1, "a": "s" })()[0]["b"]))
val inArr = (o: { "b": Int32 }) => [() => [o]]
print(toString(inArr({ "b": 2, "a": "s" })[0]()[0]["b"]))
val app = (o: { "b": Int32 }, f: ({ "b": Int32 }) => { "b": Int32 }) => f(o)
print(toString(app({ "b": 3, "a": "s" }, x => x)["b"]))
"##;
    let expected = vec![r#"{"b": 9}"#, "1", "2", "3"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// #714 items 1 and 2: pushing a record onto a recursive record's array field, and filtering an `(N | Null)[]` field.
#[test]
fn test_recursive_record_array_field_push_and_nullable_filter() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { for, filter } from "std/iter"
type Tree = { "v": Int32, "kids": Tree[] }
val t: Tree = { "v": 1, "kids": [{ "v": 2, "kids": [] }] }
val e: Tree = { "v": 9, "kids": [] }
push(t["kids"], e)
val ks = t["kids"]
print(toString(ks[1]["v"]))
type N = { "s": String, "ks": (N | Null)[] }
val ln = (s: String): N => { "s": s, "ks": [] }
val xs: (N | Null)[] = [ln("k0"), null, ln("k2"), ln("k3")]
val ys = xs.filter(x => x is Null || x["s"] != "k2")
print(toString(ys.length))
ys.for(x => print(if x is Null then "N" else x["s"]))
"##;
    let expected = vec!["9", "3", "k0", "N", "k3"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

const NULLABLE_OBJECT_PATTERN: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
type Node = { "v": Int64, "label": String, "next": Node | Null }
type Pt = { "x": Int64, "name": String | Null }
val sum = (n: Node | Null, acc: Int64): Int64 =>
  return match n
    is { "next": nx, "v": v } => sum(nx, acc + v)
    else => acc
val labels = (n: Node | Null, acc: String): String =>
  return match n
    has { "label": l, "next": nx } => labels(nx, "${acc}${l},")
    else => acc
val describe = (p: Pt | Null): String =>
  return match p
    is { "x": x, "name": _ } => "pt ${x}"
    is Null => "none"
    else => "other"
var head: Node | Null = null
range(0, 5).for(i =>
  val v: Int64 = i
  head = { "v": v, "label": "n${i}", "next": head }
)
print(toString(sum(head, 0)))
print(labels(head, ""))
print(describe(null))
print(describe({ "x": 7, "name": null }))
print(describe({ "x": 8, "name": "q" }))
"#;

#[test]
fn test_object_pattern_over_nullable_record_reads_fields_directly() {
    let expected = vec!["10", "n4,n3,n2,n1,n0,", "none", "pt 7", "pt 8"];
    assert_eq!(run_rc_exact(NULLABLE_OBJECT_PATTERN), expected);
}

#[test]
fn test_object_pattern_over_nullable_record_does_not_box_scrutinee() {
    let ir = build_ir(NULLABLE_OBJECT_PATTERN);
    assert!(!ir.contains("call ptr @lin_box_record"), "scrutinee was boxed:\n{ir}");
}

const NULLABLE_OBJECT_PATTERN_NAMED: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
type Node = { "v": Int64, "label": String, "next": Node | Null }
val second = (n: Node): String =>
  return match n["next"]
    is { "label": l, "v": v } => "${l}:${v}"
    else => "end"
val third = (n: Node): Int64 =>
  return match n["next"]
    is { "next": nx } =>
      match nx
        is { "v": v } => v
        else => -1
    else => -2
var head: Node = { "v": 0, "label": "n0", "next": null }
range(1, 6).for(i =>
  val v: Int64 = i
  head = { "v": v, "label": "n${i}", "next": head }
)
print(second(head))
print(second({ "v": 9, "label": "solo", "next": null }))
print(toString(third(head)))
print(toString(third({ "v": 9, "label": "solo", "next": null })))
"#;

#[test]
fn test_object_pattern_over_named_nullable_record_field_read() {
    let expected = vec!["n4:4", "end", "3", "-2"];
    assert_eq!(run(NULLABLE_OBJECT_PATTERN_NAMED), expected);
    assert_eq!(run_rc_exact(NULLABLE_OBJECT_PATTERN_NAMED), expected);
    if let Some(out) = run_asan_case_full(NULLABLE_OBJECT_PATTERN_NAMED, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_object_pattern_over_named_nullable_record_does_not_box_scrutinee() {
    let ir = build_ir(NULLABLE_OBJECT_PATTERN_NAMED);
    assert!(!ir.contains("call ptr @lin_box_record"), "scrutinee was boxed:\n{ir}");
}

#[test]
fn test_object_pattern_over_nullable_record_asan() {
    let expected = vec!["10", "n4,n3,n2,n1,n0,", "none", "pt 7", "pt 8"];
    if let Some(out) = run_asan_case_full(NULLABLE_OBJECT_PATTERN, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// #737 item 4: a record array handed to a view whose element layout differs (`{ "w": Int32 }[]` of a wider
// record, an `AnyVal` field over a typed one) was read at the view's offsets, so it printed the wrong field.
#[test]
fn test_record_array_view_with_a_different_element_layout() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
type Flat = { "v": Int32, "w": Int32 }
type Tree = { "v": Int32, "kids": Tree[] }
type Kids = { "v": Int32, "kids": Int32[] }
val narrow = (xs: { "w": Int32 }[]): String => toString(xs[0]["w"])
val anyKids = (xs: { "v": Int32, "kids": AnyVal }[]): String => toString(xs[0]["kids"])
val anyW = (xs: { "v": Int32, "w": AnyVal }[]): String => toString(xs[0]["w"])
val fs: Flat[] = [{ "v": 1, "w": 7 }]
val leaf: Tree = { "v": 2, "kids": [] }
val ts: Tree[] = [{ "v": 1, "kids": [leaf, leaf] }, leaf]
val ks: Kids[] = [{ "v": 1, "kids": [1, 2] }]
print(narrow(fs))
print(anyW(fs))
print(anyKids(ts))
print(anyKids(ks))
"##;
    let expected = vec![
        "7",
        "7",
        r#"[{"v": 2, "kids": []}, {"v": 2, "kids": []}]"#,
        "[1, 2]",
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// A write through an alias of an anon param (a join of the param with itself) reaches the caller's record.
#[test]
fn test_write_through_param_alias_reaches_the_caller_record() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
val f = (o: { "b": Int32 }, c: Boolean): Int32 =>
  val pick = if c then o else o
  pick["b"] = 100
  return o["b"]
val w = { "b": 1, "a": "s" }
print(f(w, true))
print(toString(w))
"##;
    let expected = vec!["100", r#"{"b": 100, "a": "s"}"#];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// A fresh record beside an inline record parameter joins into a union: a write through the join reaches the
// caller's record when the value is the parameter, a result array or a returned join keeps the caller's record, and
// pushing the fresh record into an array of the parameter has no type that holds both.
#[test]
fn test_fresh_record_beside_an_anon_param_joins_as_a_union() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
val f1 = (o: { "b": Int32 }) =>
  val z: { "b": Int32 } = { "b": 3 }
  return [o, z]
val f2 = (o: { "b": Int32 }) => [o, { "b": 5 }]
val f3 = (o: { "b": Int32 }, k: Int32) => match k
  is 0 => o
  else => { "b": 0 }
val w = { "b": 1, "a": "s" }
val r1 = f1(w)
r1[0]["b"] = 10
print(toString(w))
val r2 = f2(w)
r2[0]["b"] = 11
r2[1]["b"] = 12
print(toString(r2))
print(toString(w))
val r3 = f3(w, 0)
r3["b"] = 13
print(toString(w))
val r4 = f3(w, 1)
r4["b"] = 14
print(toString(r4))
print(toString(w))
"##;
    let expected = vec![
        r#"{"b": 10, "a": "s"}"#,
        r#"[{"b": 11, "a": "s"}, {"b": 12}]"#,
        r#"{"b": 11, "a": "s"}"#,
        r#"{"b": 13, "a": "s"}"#,
        r#"{"b": 14}"#,
        r#"{"b": 13, "a": "s"}"#,
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);

    let src = r##"import { print } from "std/io"
import { push } from "std/array"
val f4 = (o: { "b": Int32 }) =>
  val a = [o]
  val z: { "b": Int32 } = { "b": 8 }
  a.push(z)
  return a
print(f4({ "b": 1, "a": "s" }))
print(f4({ "b": 1 }))
"##;
    assert_eq!(run(src), vec![r#"[{"b": 1, "a": "s"}, {"b": 8}]"#, r#"[{"b": 1}, {"b": 8}]"#]);

    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
val f5 = (o: { "b": Int32 }) => [o, o]
val f6 = (o: { "b": Int32 }) =>
  var cur = o
  cur = o
  return cur
print(toString(f5({ "b": 1, "a": "s" })))
print(toString(f6({ "b": 1, "a": "s" })))
"##;
    let expected = vec![r#"[{"b": 1, "a": "s"}, {"b": 1, "a": "s"}]"#, r#"{"b": 1, "a": "s"}"#];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
}

// #724 item 5: both slots of `[o, o]` returned from an anon-layout specialisation are the same record.
#[test]
fn test_anon_spec_array_of_the_same_record_shares_it() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
val mk = (o: { "b": Int32 }) => [o, o]
val mk3 = (o: { "b": Int32 }, p: { "b": Int32 }) => [o, p, o]
val w = { "b": 1, "a": "s" }
val g = mk(w)
g[0]["b"] = 7
print(toString(g))
val h = mk3({ "b": 1, "a": "s" }, { "b": 2, "a": "t" })
h[2]["b"] = 9
print(toString(h))
"##;
    let expected = vec![
        r#"[{"b": 7, "a": "s"}, {"b": 7, "a": "s"}]"#,
        r#"[{"b": 9, "a": "s"}, {"b": 2, "a": "t"}, {"b": 9, "a": "s"}]"#,
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// A write through a join of an inline record parameter with a fresh record reaches the caller's record when the
// value is the parameter. A local annotated with a record type takes exactly those fields: a copy when the
// parameter's layout is wider, the same record when it is exactly that layout (as for a named type).
#[test]
fn test_write_through_param_and_fresh_join_reaches_the_caller_record() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
val f = (o: { "b": Int32 }, c: Boolean): Int32 =>
  val pick = if c then o else { "b": 5 }
  pick["b"] = 100
  return pick["b"]
val x = { "b": 1, "a": "s" }
print(f(x, true))
print(toString(x))
print(f(x, false))
print(toString(x))
val g = (o: { "b": Int32 }) =>
  val pick: { "b": Int32 } = o
  pick["b"] = 7
  return pick
val r = g(x)
r["b"] = 8
print(toString(r))
print(toString(x))
val dflt = (o: { "b": Int32 }, use: Boolean) => if use then o else { "b": 0 }
val d = dflt(x, true)
d["b"] = 21
print(toString(x))
"##;
    let expected = vec!["100", r#"{"b": 100, "a": "s"}"#, "100", r#"{"b": 100, "a": "s"}"#, r#"{"b": 8}"#, r#"{"b": 100, "a": "s"}"#, r#"{"b": 21, "a": "s"}"#];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
}

// A write through a slot of an array a function returns reaches the caller's record when the slot is the
// parameter, also when the array holds a fresh record beside it.
#[test]
fn test_write_through_result_array_slot_reaches_the_caller_record() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
val mk = (o: { "b": Int32 }) => [o, o]
val w = { "b": 1, "a": "s" }
val g = mk(w)
g[0]["b"] = 7
print(toString(g))
print(toString(w))
g[1]["b"] = 8
print(toString(w))
"##;
    let expected = vec![
        r#"[{"b": 7, "a": "s"}, {"b": 7, "a": "s"}]"#,
        r#"{"b": 7, "a": "s"}"#,
        r#"{"b": 8, "a": "s"}"#,
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
    let joined = r##"import { print } from "std/io"
import { toString } from "std/string"
val lit = (o: { "b": Int32 }) => [{ "b": 4 }, o]
val w = { "b": 1, "a": "s" }
val g = lit(w)
g[1]["b"] = 9
g[0]["b"] = 2
print(toString(g))
print(toString(w))
"##;
    let expected = vec![r#"[{"b": 2}, {"b": 9, "a": "s"}]"#, r#"{"b": 9, "a": "s"}"#];
    assert_eq!(run(joined), expected);
    assert_eq!(run_rc_exact(joined), expected);
}

// #983: the same inside a function body (a block-local binding), and a write through the record a specialisation
// returns unchanged reaches the caller's record.
#[test]
fn test_write_through_returned_param_reaches_the_caller_record() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
val id = (o: { "b": Int32 }) => o
val mk = (o: { "b": Int32 }) => [o, o]
val t = (): String =>
  val w = { "b": 1, "a": "s" }
  val r = id(w)
  r["b"] = 100
  val g = mk(w)
  g[1]["b"] = 101
  return "${toString(w)}${toString(g)}"
print(t())
val w = { "b": 1, "a": "s" }
val r = id(w)
r["b"] = 100
print(toString(w))
"##;
    let expected = vec![
        r#"{"b": 101, "a": "s"}[{"b": 101, "a": "s"}, {"b": 101, "a": "s"}]"#,
        r#"{"b": 100, "a": "s"}"#,
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

/// Sharing a caller's record with an anonymous (inline) record parameter must never put a value of
/// the wrong type or shape into the caller's record.
mod inline_param {
    #[allow(unused_imports)]
    use super::*;

const HDR: &str = r#"import { print } from "std/io"
import { length, push } from "std/array"
import { for } from "std/iter"
"#;

fn prog(body: &str) -> String {
    format!("{}{}", HDR, body)
}

const STRICT: &str = r#"
type Strict = { "v": String, "k": Int32 }
val s: Strict = { "v": "hello", "k": 1 }
val f = (a: { "v": Int32 | String }): Null =>
  a["v"] = 42
  return null
"#;

/// The build must fail with a diagnostic naming the function, the written field and both types.
fn assert_rejected(body: &str, needles: &[&str]) {
    let out = run_expect_err(&prog(body));
    for n in needles {
        assert!(out.contains(n), "expected the diagnostic to contain {n:?}, got:\n{out}");
    }
}

#[test]
fn inline_param_write_through_looser_field_is_rejected() {
    assert_rejected(
        &format!("{STRICT}\nf(s)\nprint(\"${{length(s[\"v\"])}}\")\n"),
        &["'f' writes a[\"v\"] as Int32 | String", "String", "annotate the parameter `a`"],
    );
}

#[test]
fn inline_param_write_through_looser_field_is_rejected_by_name_and_alias() {
    assert_rejected(&format!("{STRICT}\n[s].for(f)\n"), &["'f' writes a[\"v\"]"]);
    assert_rejected(&format!("{STRICT}\nval g = f\ng(s)\n"), &["'f' writes a[\"v\"]"]);
}

#[test]
fn inline_param_write_passed_on_to_another_function_is_rejected() {
    assert_rejected(
        &format!("{STRICT}\nval outer = (a: {{ \"v\": Int32 | String }}): Null => f(a)\nouter(s)\n"),
        &["'f' writes a[\"v\"]"],
    );
}

#[test]
fn inline_param_write_through_alias_closure_or_container_is_rejected() {
    for write in [
        "val b = a\n  b[\"v\"] = 42",
        "val set = () =>\n    a[\"v\"] = 42\n    return null\n  set()",
        "val arr = [a]\n  arr[0][\"v\"] = 42",
        "val o = { \"x\": a }\n  o[\"x\"][\"v\"] = 42",
        "val { \"v\": x, ...rest } = a\n  rest[\"v\"] = 42",
        "var b = a\n  b[\"v\"] = 42",
    ] {
        let body = format!(
            "type Strict = {{ \"v\": String, \"k\": Int32 }}\nval s: Strict = {{ \"v\": \"hello\", \"k\": 1 }}\nval outer = (a: {{ \"v\": Int32 | String }}): Null =>\n  {write}\n  return null\nouter(s)\n"
        );
        let out = run_expect_err(&prog(&body));
        assert!(out.contains("'outer' writes"), "{write}: {out}");
    }
}

#[test]
fn inline_param_write_then_return_the_param_is_rejected() {
    assert_rejected(
        &format!(
            "{STRICT}\nval outer = (a: {{ \"v\": Int32 | String }}) =>\n  a[\"v\"] = 42\n  return a\nouter(s)\n"
        ),
        &["'outer' writes a[\"v\"]"],
    );
}

#[test]
fn inline_param_replacing_a_wider_nested_record_is_rejected() {
    assert_rejected(
        r#"
type Acc = { "balance": Int32, "owner": String }
type Holder = { "in": Acc }
val h: Holder = { "in": { "balance": 1, "owner": "Ann" } }
val f = (a: { "in": { "balance": Int32 } }): Null =>
  a["in"] = { "balance": 5 }
  return null
f(h)
print("${length(h["in"]["owner"])}")
"#,
        &["'f' writes a[\"in\"] as { \"balance\": Int32 }", "\"owner\": String"],
    );
}

#[test]
fn inline_param_push_through_looser_array_is_rejected() {
    assert_rejected(
        r#"
type D = { "xs": String[], "k": Int32 }
val d: D = { "xs": ["a"], "k": 1 }
val f = (o: { "xs": (Int32 | String)[] }): Null =>
  push(o["xs"], 5)
  return null
f(d)
print("${length(d["xs"][1])}")
"#,
        &["'f' passes o[\"xs\"] to 'push'"],
    );
}

#[test]
fn inline_param_map_write_through_alias_is_rejected() {
    assert_rejected(
        r#"
type D = { "m": { String: String }, "k": Int32 }
val d: D = { "m": { "a": "b" }, "k": 1 }
val f = (o: { "m": { String: Int32 | String } }): Null =>
  val m = o["m"]
  m["z"] = 5
  return null
f(d)
print("${length(d["m"]["z"])}")
"#,
        &["'f' writes o[\"m\"][..] as Int32 | String"],
    );
}

#[test]
fn inline_param_forms_that_copy_stay_memory_safe() {
    let lambda = "((a: { \"v\": Int32 | String }): Null =>\n  a[\"v\"] = 42\n  return null)(s)";
    assert_rejected(&format!("{STRICT}\n{lambda}\n"), &["would not reach", "a[\"v\"]"]);
    for call in [
        "val box = { \"fn\": f }\nbox[\"fn\"](s)",
        "val arr = [f]\narr[0](s)",
        "val mkf = () => f\nmkf()(s)",
        "val app = (h: ({ \"v\": Int32 | String }) => Null, x: Strict): Null => h(x)\napp(f, s)",
    ] {
        let body = format!("{STRICT}\n{call}\nprint(\"${{length(s[\"v\"])}}\")\n");
        let err = run_expecting_fault(&prog(&body));
        assert!(err.contains("this record is a copy holding only `v`"), "{call}\n{err}");
    }
}

#[test]
fn inline_param_generic_callee_stays_memory_safe() {
    let body = r#"
type Strict = { "v": String, "k": Int32 }
val s: Strict = { "v": "hello", "k": 1 }
val gen = <T>(a: { "v": Int32 | String }, x: T): T =>
  a["v"] = 42
  return x
gen(s, 1)
print("${length(s["v"])}")
"#;
    let out = run_expect_err(&prog(body));
    assert!(out.contains("'gen' writes a[\"v\"] as Int32 | String"), "{out}");
}

#[test]
fn inline_param_write_to_identical_field_still_reaches_the_caller() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String, "tags": String[] }
val acc: Acc = { "balance": 100, "owner": "Ann", "tags": ["a"] }
val deposit = (a: { "balance": Int32, "tags": String[] }, n: Int32): Null =>
  a["balance"] = a["balance"] + n
  push(a["tags"], "d")
  return null
deposit(acc, 5)
deposit(acc, 6)
print("${acc["balance"]} ${acc["owner"]} ${length(acc["tags"])}")
"#;
    assert_eq!(run(&prog(body)), vec!["111 Ann 3"]);
}

#[test]
fn inline_param_write_beside_a_wider_nested_record_still_reaches_the_caller() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
type H = { "in": Acc, "n": Int32 }
val h: H = { "in": { "balance": 1, "owner": "Z" }, "n": 2 }
val rd = (a: { "in": { "balance": Int32 }, "n": Int32 }): Int32 =>
  a["n"] = 9
  return a["in"]["balance"] + a["n"]
print("${rd(h)} ${h["n"]} ${h["in"]["owner"]}")
"#;
    assert_eq!(run(&prog(body)), vec!["10 9 Z"]);
}

#[test]
fn inline_param_read_only_wider_nested_and_looser_records_are_shared() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
type Doc = { "title": String, "xs": String[], "in": Acc, "m": { String: Int32 } }
val d: Doc = { "title": "t", "xs": ["a", "b"], "in": { "balance": 7, "owner": "Ann" }, "m": { "k": 3 } }
val read = (a: {
  "title": Int32 | String,
  "xs": (Int32 | String)[],
  "in": { "balance": Int32 },
  "m": { String: Int32 | Null }
}): Int32 =>
  val i = a["in"]
  return length(a["xs"]) + i["balance"] + (a["m"]["k"] ?? 0)
print("${read(d)}")
print("${d["title"]}")
"#;
    assert_eq!(run(&prog(body)), vec!["12", "t"]);
}

#[test]
fn inline_param_returned_looser_param_without_writes_is_correct() {
    let body = r#"
type D = { "v": String, "k": Int32 }
val d: D = { "v": "hello", "k": 1 }
val id = (a: { "v": Int32 | String }) => a
val r = id(d)
print("${length(d["v"])}")
print("${r["v"]}")
"#;
    assert_eq!(run(&prog(body)), vec!["5", "hello"]);
}

#[test]
fn spread_after_a_field_a_hidden_field_cannot_override() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val f = (a: { "balance": Int32 }) => { "owner": 1, ...a }
val r = f(acc)
val n: Int32 = r["owner"] + 1
print("${n} ${r["balance"]}")
"#;
    assert_eq!(run(&prog(body)), vec!["2 100"]);
}

#[test]
fn spread_of_an_open_record_cannot_retype_an_earlier_field() {
    let body = r#"
val e: {} = { "a": "str", "b": 2 }
val r = { "a": 1, ...e }
val x: Int32 = r["a"]
print("${x}")
type Acc = { "balance": Int32, "owner": String }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val two = (o: { "balance": Int32 }) => { ...({ "owner": 3 }), ...o }
val t = two(acc)
val y: Int32 = t["owner"]
print("${y}")
"#;
    assert_eq!(run(&prog(body)), vec!["1", "3"]);
}

#[test]
fn spread_of_an_exact_record_after_a_field_still_overrides() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val r = { "owner": "Bob", "extra": 1, ...acc }
print("${r["owner"]} ${r["balance"]} ${r["extra"]}")
val lit = { "balance": 5 }
val q = { "balance": 1, ...lit }
print("${q["balance"]}")
"#;
    assert_eq!(run(&prog(body)), vec!["Ann 100 1", "5"]);
}

#[test]
fn spread_of_a_dynamic_value_after_a_field_gives_the_field_no_static_type() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val f = (v: AnyVal): AnyVal => { "kind": "x", ...v }
val g = <T>(v: T): AnyVal => { "kind": "x", ...v }
print("${f(acc)}")
print("${g(acc)}")
val j: AnyVal = { "a": "str", "kind": 7 }
val take = (x: AnyVal): AnyVal => x
val r1: AnyVal = { "kind": "x", ...j }
val r2 = take({ "kind": "x", ...j })
val arr: AnyVal[] = [{ "kind": "x", ...j }]
val nested: AnyVal = { "in": { "kind": "x", ...j } }
print("${r1} ${r2} ${arr} ${nested}")
"#;
    assert_eq!(
        run(&prog(body)),
        vec![
            r#"{"kind": "x", "balance": 100, "owner": "Ann"}"#,
            r#"{"kind": "x", "balance": 100, "owner": "Ann"}"#,
            r#"{"kind": 7, "a": "str"} {"kind": 7, "a": "str"} [{"kind": 7, "a": "str"}] {"in": {"kind": 7, "a": "str"}}"#,
        ]
    );
}

#[test]
fn spread_of_a_dynamic_value_cannot_make_an_earlier_field_a_mistyped_int() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val f = (v: AnyVal) =>
  val o = { "owner": 1, ...v }
  return o
val n: Int32 = f(acc)["owner"]
print("${n + 1}")
"#;
    let out = run_expect_err(&prog(body));
    assert!(out.contains("AnyVal value used as Int32 is String"), "{out}");
}

#[test]
fn inline_param_writing_and_returning_a_wider_nested_param_shares_it() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
type Holder = { "n": Int32, "in": Acc }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val h: Holder = { "n": 1, "in": acc }
val f = (a: { "n": Int32, "in": { "balance": Int32 } }) =>
  a["n"] = 5
  return a
val r = f(h)
print("${r} ${h["n"]}")
"#;
    assert_eq!(run(&prog(body)), vec![r#"{"n": 5, "in": {"balance": 100, "owner": "Ann"}} 5"#]);
}

#[test]
fn spread_of_a_dynamic_value_first_is_unchanged() {
    let body = r#"
val j: AnyVal = { "a": "str" }
val r = { ...j, "a": 1 }
print("${r["a"]}")
"#;
    assert_eq!(run(&prog(body)), vec!["1"]);
}

#[test]
fn inline_param_stored_into_a_global_array_is_shared_without_error() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
type Holder = { "n": Int32, "in": Acc }
type V = { "v": String }
type Box = { "items": V[] }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val h: Holder = { "n": 1, "in": acc }
val out: { "n": Int32, "in": { "balance": Int32 } }[] = []
val keep = (a: { "n": Int32, "in": { "balance": Int32 } }): Null => push(out, a)
keep(h)
print("${out}")
"#;
    assert_eq!(run(&prog(body)), vec![r#"[{"n": 1, "in": {"balance": 100}}]"#]);
}

#[test]
fn inline_param_reading_a_differently_typed_nested_record_or_array_frees_the_converted_value() {
    let program = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ length }} from "std/array"
type V = {{ "v": String }}
type Box = {{ "items": V[], "one": V }}
val b: Box = {{ "items": [{{ "v": "a" }}], "one": {{ "v": "hi" }} }}
val items = (a: {{ "items": {{ "v": Int32 | String }}[] }}): Int32 => length(a["items"])
val one = (a: {{ "one": {{ "v": Int32 | String }} }}): String =>
  val o = a["one"]
  return "${{o}}"
var t = 0
range(0, {n}).for(i => t = t + items(b) + length(one(b)))
print(t)
"#
        )
    };
    assert_eq!(run(&program(1)), vec!["12"]);
    assert_eq!(run_rc_exact(&program(1)), vec!["12"]);
    if std::env::var_os("LIN_SANITIZE").is_some() {
        return;
    }
    let small = live_allocs_with_leak_runtime(&program(100), "anon_conv_a");
    let big = live_allocs_with_leak_runtime(&program(1000), "anon_conv_b");
    assert_eq!(small, big, "a converted field read leaks per call");
}

#[test]
fn inline_param_stored_into_a_map_or_array_is_a_copy_the_write_does_not_reach_the_caller() {
    let program = |body: &str| {
        format!(
            r#"import {{ print }} from "std/io"
type Acc = {{ "balance": Int32, "owner": String }}
type Holder = {{ "n": Int32, "in": Acc }}
type View = {{ "n": Int32, "in": {{ "balance": Int32 }} }}
val cache: {{ String: View }} = {{}}
val slots: View[] = [{{ "n": 0, "in": {{ "balance": 0 }} }}]
val keep = (a: {{ "n": Int32, "in": {{ "balance": Int32 }} }}, key: String): Int32 =>
{body}
  return a["n"]
val h: Holder = {{ "n": 1, "in": {{ "balance": 100, "owner": "Ann" }} }}
print("${{keep(h, "k")}} ${{cache["k"]}} ${{slots[0]["n"]}} ${{h["in"]["owner"]}}")
"#
        )
    };
    assert_eq!(run(&program("  cache[key] = a")), vec![r#"1 {"n": 1, "in": {"balance": 100}} 0 Ann"#]);
    assert_eq!(run(&program("  slots[0] = a")), vec!["1 null 1 Ann"]);
    assert_eq!(run(&program("  val local: { String: View } = {}\n  local[key] = a\n  cache[key] = a")), vec![r#"1 {"n": 1, "in": {"balance": 100}} 0 Ann"#]);
    assert_eq!(run(&program("  slots[0] = a\n  val s = slots[0]\n  s[\"in\"] = { \"balance\": 5 }")), vec!["1 null 1 Ann"]);
}

#[test]
fn inline_param_stored_into_a_local_array_is_accepted() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
type Holder = { "n": Int32, "in": Acc }
type V = { "v": String }
type Box = { "items": V[] }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val h: Holder = { "n": 1, "in": acc }
val keep = (a: { "n": Int32, "in": { "balance": Int32 } }): Int32 =>
  val out: { "n": Int32, "in": { "balance": Int32 } }[] = []
  push(out, a)
  return length(out)
print("${keep(h)}")
"#;
    assert_eq!(run(&prog(body)), vec!["1"]);
}

#[test]
fn inline_param_stored_into_a_captured_array_is_accepted() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
type Holder = { "n": Int32, "in": Acc }
type V = { "v": String }
type Box = { "items": V[] }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val h: Holder = { "n": 1, "in": acc }
val mk = () =>
  val out: { "n": Int32, "in": { "balance": Int32 } }[] = []
  val keep = (a: { "n": Int32, "in": { "balance": Int32 } }): Null => push(out, a)
  keep(h)
  return length(out)
print("${mk()}")
"#;
    assert_eq!(run(&prog(body)), vec!["1"]);
}

#[test]
fn inline_param_stored_into_a_field_of_another_param_is_accepted() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
type Holder = { "n": Int32, "in": Acc }
type V = { "v": String }
type Box = { "items": V[] }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val h: Holder = { "n": 1, "in": acc }
type Sink = { "items": { "n": Int32, "in": { "balance": Int32 } }[] }
val sink: Sink = { "items": [] }
val keep = (s: Sink, a: { "n": Int32, "in": { "balance": Int32 } }): Null => push(s["items"], a)
keep(sink, h)
print("${length(sink["items"])}")
"#;
    assert_eq!(run(&prog(body)), vec!["1"]);
}

#[test]
fn inline_param_stored_in_an_array_literal_then_written_through_is_rejected() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
type Holder = { "n": Int32, "in": Acc }
type V = { "v": String }
type Box = { "items": V[] }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val h: Holder = { "n": 1, "in": acc }
val f = (a: { "v": Int32 | String }): Null =>
  val xs = [a]
  xs[0]["v"] = 42
  return null
val s: V = { "v": "hello" }
f(s)
print("${length(s["v"])}")
"#;
    let out = run_expect_err(&prog(body));
    assert!(out.contains("annotate the parameter `a`"), "{out}");
}

#[test]
fn inline_param_two_different_views_joined_by_if_are_not_trusted() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
type Holder = { "n": Int32, "in": Acc }
type V = { "v": String }
type Box = { "items": V[] }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val h: Holder = { "n": 1, "in": acc }
type A = { "v": Int32 | String, "w": String }
type B = { "v": String, "w": Int32 | String }
val x: A = { "v": 1, "w": "w" }
val y: B = { "v": "hello", "w": 1 }
val f = (a: { "v": Int32 | String, "w": Int32 | String }, b: { "v": Int32 | String, "w": Int32 | String }, c: Boolean): Null =>
  val t = if c then a else b
  t["v"] = 42
  return null
f(x, y, false)
print("${length(y["v"])}")
"#;
    let out = run_expect_err(&prog(body));
    assert!(out.contains("'f' writes through `a` in a way that cannot be proved safe"), "{out}");
}

#[test]
fn inline_param_write_through_array_callback_is_rejected() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
type Holder = { "n": Int32, "in": Acc }
type V = { "v": String }
type Box = { "items": V[] }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val h: Holder = { "n": 1, "in": acc }
val b: Box = { "items": [{ "v": "hello" }] }
val f = (a: { "items": { "v": Int32 | String }[] }): Null => a["items"].for(i => i["v"] = 42)
f(b)
print("${length(b["items"][0]["v"])}")
"#;
    let err = run_expect_err(&prog(body));
    assert!(err.contains("writes a[\"items\"][..][\"v\"] as Int32 | String"), "{err}");
}

#[test]
fn inline_param_write_through_array_at_is_memory_safe() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
type Holder = { "n": Int32, "in": Acc }
type V = { "v": String }
type Box = { "items": V[] }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val h: Holder = { "n": 1, "in": acc }
import { at } from "std/array"
val b: Box = { "items": [{ "v": "hello" }] }
val f = (a: { "items": { "v": Int32 | String }[] }): Null =>
  val i = a["items"].at(0)
  if i != null then i["v"] = 42
  return null
f(b)
print("${length(b["items"][0]["v"])}")
"#;
    assert_eq!(run(&prog(body)), vec!["5"]);
}

#[test]
fn inline_param_write_through_filtered_array_is_memory_safe() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
type Holder = { "n": Int32, "in": Acc }
type V = { "v": String }
type Box = { "items": V[] }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val h: Holder = { "n": 1, "in": acc }
import { filter } from "std/iter"
val b: Box = { "items": [{ "v": "hello" }] }
val f = (a: { "items": { "v": Int32 | String }[] }): Null =>
  val s = a["items"].filter(i => true)
  s[0]["v"] = 42
  return null
f(b)
print("${length(b["items"][0]["v"])}")
"#;
    assert_eq!(run(&prog(body)), vec!["5"]);
}

#[test]
fn spread_of_an_unknown_value_after_fields_explains_the_type_mismatch() {
    let body = r#"
type Acc = { "balance": Int32, "owner": String }
type Holder = { "n": Int32, "in": Acc }
type V = { "v": String }
type Box = { "items": V[] }
val acc: Acc = { "balance": 100, "owner": "Ann" }
val h: Holder = { "n": 1, "in": acc }
type T = { "kind": String, "n": Int32 }
val mk = <U>(v: U): T => { "kind": "x", "n": 1, ...v }
print("${mk({ "n": 2 })}")
"#;
    let out = run_expect_err(&prog(body));
    assert!(out.contains("put the spread first, or give the spread value a record type"), "{out}");
}
}

// #1021: an array or map field of a record passed to an inline record parameter is judged like an
// array argument: reading is fine, writing through the looser field type is refused.
#[test]
fn test_inline_record_parameter_with_looser_array_field() {
    let hdr = "import { print } from \"std/io\"\nimport { length, push } from \"std/array\"\n";
    let write = format!("{hdr}val s: {{ \"xs\": String[] }} = {{ \"xs\": [\"a\"] }}\nval f = (o: {{ \"xs\": (Int32 | String)[] }}): Null => push(o[\"xs\"], 1)\nf(s)\n");
    let msg = run_expect_err(&write);
    assert!(msg.contains("'push'"), "{msg}");
    let read = format!("{hdr}val s: {{ \"xs\": String[] }} = {{ \"xs\": [\"a\"] }}\nval f = (o: {{ \"xs\": (Int32 | String)[] }}): Int32 => length(o[\"xs\"])\nprint(f(s))\n");
    assert_eq!(run(&read), vec!["1"]);
}

#[test]
fn test_union_of_records_with_a_literal_branch_shares_the_other_record() {
    let src = r##"import { print } from "std/io"
type Base = { "balance": Int32 }
type Acc = { "balance": Int32, "owner": String }
val a: Acc = { "balance": 1, "owner": "o" }
val pick = (c: Boolean): Acc | Base => if c then a else { "balance": 2 }
val r = pick(true)
r["balance"] = 9
print("1 ${a["balance"]}")
val d: Acc | Base = if true then a else { "balance": 3 }
d["balance"] = 10
print("2 ${a["balance"]}")
val take = (x: Acc | Base): Null =>
  x["balance"] = 11
  return null
take(if true then a else { "balance": 4 })
print("3 ${a["balance"]}")
val holder: { "v": Acc | Base } = { "v": if true then a else { "balance": 5 } }
holder["v"]["balance"] = 12
print("4 ${a["balance"]}")
val arr: (Acc | Base)[] = [if true then a else { "balance": 6 }]
arr[0]["balance"] = 13
print("5 ${a["balance"]}")
val m = (c: Boolean): Acc | Base =>
  match c
    is true => a
    else => { "balance": 7 }
val q = m(true)
q["balance"] = 14
print("6 ${a["balance"]}")
val fresh = pick(false)
fresh["balance"] = 99
print("7 ${a["balance"]} ${fresh["balance"]}")
val literalFirst = (c: Boolean): Acc | Base => if c then { "balance": 5 } else a
val s = literalFirst(false)
s["balance"] = 15
print("8 ${a["balance"]}")
val nullable = (c: Boolean): Acc | Base | Null => if c then a else { "balance": 8 }
val t = nullable(true)
if t is Null then print("null") else t["balance"] = 16
print("9 ${a["balance"]}")
"##;
    assert_eq!(run(src), vec!["1 9", "2 10", "3 11", "4 12", "5 13", "6 14", "7 14 99", "8 15", "9 16"]);
}

#[test]
fn test_write_through_an_if_joining_a_named_record_and_a_narrower_literal() {
    let src = r##"import { print } from "std/io"
type A = { "b": Int32, "a": String }
val f = (o: A, c: Boolean): Int32 =>
  val pick = if c then o else { "b": 5 }
  pick["b"] = 100
  return o["b"]
val w: A = { "b": 1, "a": "s" }
val w2: A = { "b": 1, "a": "s" }
print(f(w2, false))
print(f(w, true))
print(f(w, false))
"##;
    assert_eq!(run(src), vec!["1", "100", "100"]);
}

/// Statements that store one value through an `AnyVal` name, and what the typed list or record the
/// name views then holds.
fn anyval_number_store(store: &str) -> String {
    format!(
        r##"import {{ print }} from "std/io"
import {{ push, set }} from "std/array"
type R = {{ "x": Int32, "f": Float64, "in": {{ "u": UInt8 }} }}
val one: R = {{ "x": 1, "f": 1.5, "in": {{ "u": 1 }} }}
val typed: R[] = [one]
val xs: Int32[] = [1, 2]
val us: UInt8[] = [1, 2]
val o: AnyVal = one
val view: AnyVal = typed
val ys: AnyVal = xs
val vs: AnyVal = us
{store}
"##
    )
}

#[test]
fn test_anyval_store_of_a_number_the_slot_cannot_hold_faults() {
    for store in [
        r#"val v: AnyVal = 2.5
o["x"] = v"#,
        r#"val v: AnyVal = 5000000000
o["x"] = v"#,
        r#"val v: AnyVal = 2.5
view[0]["x"] = v"#,
        r#"view[0] = { "x": 2.5, "f": 1.0, "in": { "u": 1 } }"#,
        r#"set(view, 0, { "x": 1, "f": 1.0, "in": { "u": 300 } })"#,
        r#"push(view, { "x": 5000000000, "f": 1.0, "in": { "u": 1 } })"#,
        r#"push(view, { "x": "s", "f": 1.0, "in": { "u": 1 } })"#,
        r#"push(view, { "f": 1.0, "in": { "u": 1 } })"#,
        r#"val v: AnyVal = 5000000000
ys[0] = v"#,
        r#"val v: AnyVal = -1
set(vs, 0, v)"#,
        r#"val v: AnyVal = 2.5
push(ys, v)"#,
        r#"val v: AnyVal = 300
push(vs, v)"#,
        r#"val v: AnyVal = "s"
push(ys, v)"#,
    ] {
        let err = run_expecting_fault(&anyval_number_store(store));
        let refused = ["is not of the field's type", "is not of the list's element type", "cannot store"];
        assert!(refused.iter().any(|m| err.contains(m)), "{store}: {err}");
    }
}

#[test]
fn test_anyval_store_of_a_number_the_slot_holds_exactly_converts() {
    let src = anyval_number_store(
        r#"val whole: AnyVal = 2.0
val seven: AnyVal = 7
o["x"] = whole
o["f"] = seven
print("${one["x"]} ${one["f"]}")
push(view, { "x": 3.0, "f": 4, "in": { "u": 255 } })
print("${typed[1]["x"]} ${typed[1]["f"]} ${typed[1]["in"]["u"]}")
push(ys, whole)
push(vs, seven)
ys[0] = seven
print("${xs} ${us}")"#,
    );
    assert_eq!(run(&src), vec!["2 7.0", "3 4.0 255", "[7, 2, 2] [1, 2, 7]"]);
}

#[test]
fn test_caught_anyval_number_store_fault_leaves_the_list_and_does_not_leak() {
    let prog = |rounds: u32| {
        format!(
            r##"import {{ print }} from "std/io"
import {{ push, set, length }} from "std/array"
import {{ async, await }} from "std/async"
import {{ range, for }} from "std/iter"
type R = {{ "x": Int32, "name": String }}
range(0, {rounds}).for(i =>
  val r = await(async(() =>
    val typed: R[] = [{{ "x": 1, "name": "n${{i}}" }}]
    val view: AnyVal = typed
    push(view, {{ "x": 2.5, "name": "m${{i}}" }})
    length(typed)
  ))
  val s = await(async(() =>
    val typed: R[] = [{{ "x": 1, "name": "n${{i}}" }}]
    val view: AnyVal = typed
    view[0] = {{ "x": 2.5, "name": "m${{i}}" }}
    length(typed)
  ))
  if i == 0 then print("${{r is Error}} ${{s is Error}}")
)
"##
        )
    };
    assert_eq!(run(&prog(1)), vec!["true true"]);
    if let Some(out) = run_asan_case(&prog(3), true, true) {
        assert_eq!(out, vec!["true true"]);
    }
    let few = live_allocs_with_leak_runtime(&prog(10), "anyval_store_fault_a");
    let many = live_allocs_with_leak_runtime(&prog(40), "anyval_store_fault_b");
    if let (Some(few), Some(many)) = (few, many) {
        assert_eq!(few, many, "live allocations grow with the number of caught faults");
    }
}

/// A second read of `m[k]` may reuse the first only when no difference could be seen: not across a
/// write, and not when the record read is kept.
#[test]
fn test_repeated_map_record_reads_see_every_write() {
    let src = r##"import { print } from "std/io"
import { range, for } from "std/iter"

type S = { "n": Int32 }
type W = { "n": Int32, "extra": String }

val poke = (w: W): Null =>
  w["n"] = w["n"] + 100

val run = (m: { String: S }, k: String, j: String, w: W): Null =>
  m[k]["n"] = (m[k]["n"] ?? 0) + 1
  print("${m[k]["n"] ?? 0} ${m[k]["n"] ?? 0}")
  val first = m[k]["n"] ?? 0
  val other = m[j]
  if other != null then other["n"] = 40
  print("${first} ${m[k]["n"] ?? 0}")
  poke(w)
  print("${m["w"]["n"] ?? 0}")
  w["n"] = 7
  val before = m["w"]
  w["n"] = 8
  val after = m["w"]
  if before != null then
    if after != null then print("${before["n"]} ${after["n"]}")
  range(0, 3).for(i =>
    val x = m[k]["n"] ?? 0
    m[k]["n"] = x + (m[k]["n"] ?? 0)
  )
  print("${m[k]["n"] ?? 0} ${m["missing"]["n"] ?? -1} ${m["missing"]["n"] ?? -2}")

val m: { String: S } = {}
val w: W = { "n": 1, "extra": "e" }
m["a"] = { "n": 1 }
m["w"] = w
run(m, "a", "a", w)
"##;
    let want = vec!["2 2", "2 40", "1", "1 1", "320 -1 -2"];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

// A `fromJson` result is in the target type's storage at every level, so a write through any name for
// it reaches the value itself, and none reaches the value it was decoded from (#1089).
#[test]
fn test_writes_to_a_from_json_result_are_kept() {
    let src = r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { length, push } from "std/array"
import { toJson, fromJson } from "std/json"
import { parseBody } from "std/http"

type Row = { "id": Int32, "name": String }
type Rows = Row[]
type Doc = { "rows": Row[], "one": Row, "n": Int32[], "f": Float64[], "s": String[], "note": String | Null }
type Groups = { String: Row[] }
type ById = { Int32: Row }
type Pair = [Row, Int32[]]
type Tree = { "v": Int32, "kids": Tree[] }
type Circle = { "kind": "circle", "r": Int32 }
type Square = { "kind": "square", "side": Int32 }
type Shape = Circle | Square
type Shapes = Shape[]
type Opt = { "rows": Row[] | Null, "lists": Int32[][] }
type Mixed = { "a": Row[] | String }
type RowList = Row[]

val parse = (s: String) => parseBody({ "body": s })
val add = (xs: Row[], id: Int32) => push(xs, { "id": id, "name": "added" })

val rowsIn = parse("[{\"id\":1,\"name\":\"a\",\"extra\":true}]")
val before = toJson(rowsIn)
val a = Row[].fromJson(rowsIn)
if a is Error then print(a)
else
  val alias = a
  val get = () => a[0]["id"]
  a[0]["id"] = 5
  push(alias, { "id": 2, "name": "b" })
  add(a, 3)
  print("${get()} ${length(a)} ${toJson(alias)}")
print(before == toJson(rowsIn))

val docText = "{\"rows\":[{\"id\":1,\"name\":\"a\"}],\"one\":{\"id\":2,\"name\":\"b\"},\"n\":[1,2],\"f\":[1,2.5],\"s\":[\"x\"]}"
val docIn = parse(docText)
val docBefore = toJson(docIn)
val d = Doc.fromJson(docIn)
if d is Error then print(d)
else
  d["rows"][0]["id"] = 10
  add(d["rows"], 11)
  d["one"]["name"] = "changed"
  push(d["n"], 3)
  d["f"][0] = 9.5
  push(d["s"], "y")
  d["note"] = "hello"
  print(toJson(d))
print(docBefore == toJson(docIn))

val g = Groups.fromJson(parse("{\"a\":[{\"id\":1,\"name\":\"a\"}]}"))
if g is Error then print(g)
else
  val first = g["a"]
  if first != null then
    first[0]["id"] = 7
  g["b"] = [{ "id": 8, "name": "new" }]
  val xs = g["a"]
  if xs != null then
    add(xs, 9)
  print(toJson(g))

val m = ById.fromJson(parse("{\"4\":{\"id\":1,\"name\":\"a\"}}"))
if m is Error then print(m)
else
  val r = m[4]
  if r != null then
    r["id"] = 44
  print(toJson(m))

val p = Pair.fromJson(parse("[{\"id\":1,\"name\":\"a\"},[1,2]]"))
if p is Error then print(p)
else
  p[0]["id"] = 12
  push(p[1], 3)
  print(toJson(p))

val t = Tree.fromJson(parse("{\"v\":1,\"kids\":[{\"v\":2,\"kids\":[{\"v\":3,\"kids\":[]}]}]}"))
if t is Error then print(t)
else
  t["kids"][0]["kids"][0]["v"] = 33
  push(t["kids"], { "v": 4, "kids": [] })
  print(toJson(t))

val area = (s: Shape): Int32 =>
  return match s
    is Circle => s["r"] * 3
    else => 0
val ss = Shapes.fromJson(parse("[{\"kind\":\"circle\",\"r\":2},{\"kind\":\"square\",\"side\":3}]"))
if ss is Error then print(ss)
else
  push(ss, { "kind": "circle", "r": 10 })
  var total = 0
  ss.for(s => total = total + area(s))
  print("${total} ${toJson(ss)}")

val o = Opt.fromJson(parse("{\"rows\":[{\"id\":1,\"name\":\"a\"}],\"lists\":[[1],[2]]}"))
if o is Error then print(o)
else
  val rs = o["rows"]
  if rs != null then
    add(rs, 2)
  push(o["lists"][0], 5)
  print(toJson(o))
val o2 = Opt.fromJson(parse("{\"lists\":[]}"))
print(toJson(o2))

val x = Mixed.fromJson(parse("{\"a\":[{\"id\":1,\"name\":\"a\"}]}"))
if x is Error then print(x)
else
  val inner = x["a"]
  if inner is RowList then
    inner[0]["id"] = 2
  print(toJson(x))

val again = Row[].fromJson(a)
if again is Error then print(again)
else
  again[0]["id"] = 100
  print(toJson(again))
  print(toJson(a))

val bad = Row[].fromJson(parse("[{\"id\":\"x\"}]"))
print(toJson(bad))
"##;
    let want = vec![
        r##"5 3 [{"id":5,"name":"a"},{"id":2,"name":"b"},{"id":3,"name":"added"}]"##,
        r##"true"##,
        r##"{"rows":[{"id":10,"name":"a"},{"id":11,"name":"added"}],"one":{"id":2,"name":"changed"},"n":[1,2,3],"f":[9.5,2.5],"s":["x","y"],"note":"hello"}"##,
        r##"true"##,
        r##"{"a":[{"id":7,"name":"a"},{"id":9,"name":"added"}],"b":[{"id":8,"name":"new"}]}"##,
        r##"{"4":{"id":44,"name":"a"}}"##,
        r##"[{"id":12,"name":"a"},[1,2,3]]"##,
        r##"{"v":1,"kids":[{"v":2,"kids":[{"v":33,"kids":[]}]},{"v":4,"kids":[]}]}"##,
        r##"36 [{"kind":"circle","r":2},{"kind":"square","side":3},{"kind":"circle","r":10}]"##,
        r##"{"rows":[{"id":1,"name":"a"},{"id":2,"name":"added"}],"lists":[[1,5],[2]]}"##,
        r##"{"rows":null,"lists":[]}"##,
        r##"{"a":[{"id":2,"name":"a"}]}"##,
        r##"[{"id":100,"name":"a"},{"id":2,"name":"b"},{"id":3,"name":"added"}]"##,
        r##"[{"id":5,"name":"a"},{"id":2,"name":"b"},{"id":3,"name":"added"}]"##,
        r##"{"type":"error","message":"expected an integer at $[0].id","path":"$[0].id"}"##,
    ];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

// The same for recursive records, whose definitions name themselves (#1089).
#[test]
fn test_writes_to_a_decoded_recursive_record_are_kept() {
    let src = r##"import { print } from "std/io"
import { push } from "std/array"
import { toJson, fromJson } from "std/json"
import { parseBody } from "std/http"
type Tree = { "v": Int32, "kids": Tree[] }
val n: Tree = { "v": 1, "kids": [{ "v": 2, "kids": [{ "v": 3, "kids": [] }] }] }
n["kids"][0]["kids"][0]["v"] = 33
print(toJson(n))
val t = Tree.fromJson(parseBody({ "body": "{\"v\":1,\"kids\":[{\"v\":2,\"kids\":[{\"v\":3,\"kids\":[]}]}]}" }))
if t is Error then print(t)
else
  t["kids"][0]["kids"][0]["v"] = 33
  print(toJson(t))
  val k = t["kids"][0]
  k["kids"][0]["v"] = 44
  print(toJson(t))
  val u: Tree = t
  u["kids"][0]["v"] = 22
  print(toJson(t))
type Node = { "v": Int32, "next": Node | Null }
val l = Node.fromJson(parseBody({ "body": "{\"v\":1,\"next\":{\"v\":2,\"next\":{\"v\":3}}}" }))
if l is Error then print(l)
else
  val second = l["next"]
  if second != null then
    second["v"] = 20
    val third = second["next"]
    if third != null then
      third["v"] = 30
  print(toJson(l))
type Trees = Tree[]
val ts = Trees.fromJson(parseBody({ "body": "[{\"v\":1,\"kids\":[{\"v\":2,\"kids\":[]}]}]" }))
if ts is Error then print(ts)
else
  ts[0]["kids"][0]["v"] = 200
  ts[0]["v"] = 100
  push(ts[0]["kids"], { "v": 3, "kids": [] })
  print(toJson(ts))
"##;
    let want = vec![
        r##"{"v":1,"kids":[{"v":2,"kids":[{"v":33,"kids":[]}]}]}"##,
        r##"{"v":1,"kids":[{"v":2,"kids":[{"v":33,"kids":[]}]}]}"##,
        r##"{"v":1,"kids":[{"v":2,"kids":[{"v":44,"kids":[]}]}]}"##,
        r##"{"v":1,"kids":[{"v":22,"kids":[{"v":44,"kids":[]}]}]}"##,
        r##"{"v":1,"next":{"v":20,"next":{"v":30,"next":null}}}"##,
        r##"[{"v":100,"kids":[{"v":200,"kids":[]},{"v":3,"kids":[]}]}]"##,
    ];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

// Reading a decoded list converts nothing: the allocations do not depend on how often it is read.
#[test]
fn test_reading_a_from_json_result_does_not_convert_it_each_time() {
    let program = |reads: u32| {
        format!(
            r##"import {{ print }} from "std/io"
import {{ range, for, map }} from "std/iter"
import {{ fromJson }} from "std/json"
type Row = {{ "id": Int32, "name": String }}
type Rows = Row[]
type Doc = {{ "rows": Rows }}
val input: AnyVal = {{ "rows": range(0, 100).map(i => {{ "id": i, "name": "n" }}) }}
val doc = Doc.fromJson(input)
if doc is Error then print(doc)
else
  var total = 0
  range(0, {reads}).for(i => total = total + doc["rows"][i % 100]["id"])
  print(total > 0)
"##
        )
    };
    let few = leak_counts_with_leak_runtime_env(&program(10), "decode_reads_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&program(1000), "decode_reads_b", &[]);
    if std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_some() {
        assert!(few.is_some() && many.is_some(), "LIN_REQUIRE_LEAKCOUNT_RUNTIME is set but the leak-count runtime is not built");
    }
    if let (Some(few), Some(many)) = (few, many) {
        assert_eq!(few, many, "each read of a decoded list allocated");
    }
}

const IS_RECORD_LIST_PRELUDE: &str = r##"import { print } from "std/io"
import { push } from "std/array"
import { map, for } from "std/iter"
import { toJson } from "std/json"
import { parseBody } from "std/http"
import { async, await, frozen } from "std/async"
type P = { "id": Int32 }
type L = P[]
type AL = AnyVal[]
type Doc = { "rows": L }
type ByName = { String: L }
type Outer = { "id": Int32, "kids": L }
type Outers = Outer[]
type MaybeRows = { "rows": L | Null }
val load = (s: String): AnyVal =>
  val r = parseBody({ "body": s })
  return match r
    is Error => null
    else => r
val row = (): P => { "id": 9 }
val pushIt = (l: L): Null => push(l, row())
val setIt = (l: L): Null => l[0]["id"] = 8
"##;

// A list `is` accepted stays one list under every name, however deep it sits (issue #1089).
#[test]
fn test_writes_to_a_list_of_records_narrowed_by_is_are_shared() {
    let body = r##"
val top = (v: AnyVal, other: AnyVal): Null =>
  match v
    is L =>
      pushIt(v)
      setIt(v)
      v[1]["id"] = 7
      val add = () => push(v, row())
      add()
    else => print("not L")
  print("top ${toJson(v)} ${toJson(other)}")
val shared = load("[{\"id\":1},{\"id\":2}]")
top(shared, shared)

val nested = (s: String): Null =>
  val d = load(s)
  match d
    is Doc =>
      push(d["rows"], row())
      pushIt(d["rows"])
      d["rows"][0]["id"] = 5
    else => print("not Doc")
  print("doc ${toJson(d)}")
nested("{\"rows\":[{\"id\":1}]}")

val byName = (s: String): Null =>
  val m = load(s)
  match m
    is ByName =>
      val a = m["a"]
      if a != null then pushIt(a)
    else => print("not ByName")
  print("map ${toJson(m)}")
byName("{\"a\":[{\"id\":1}]}")

val deep = (s: String): Null =>
  val os = load(s)
  match os
    is Outers =>
      push(os[0]["kids"], row())
      os[0]["kids"][0]["id"] = 20
      push(os, { "id": 3, "kids": [] })
    else => print("not Outers")
  print("deep ${toJson(os)}")
deep("[{\"id\":1,\"kids\":[{\"id\":2}]}]")

val maybe = (s: String): Null =>
  val u = load(s)
  match u
    is MaybeRows =>
      val r = u["rows"]
      if r != null then pushIt(r)
    else => print("not MaybeRows")
  print("union ${toJson(u)}")
maybe("{\"rows\":[{\"id\":1}]}")

val held = (s: String): Null =>
  val v = load(s)
  val first = match v
    is AL => v[0]
    else => null
  match v
    is L => pushIt(v)
    else => print("not L")
  match first
    is P => first["id"] = 50
    else => print("not P")
  print("held ${toJson(v)}")
held("[{\"id\":1}]")

val ifForm = (s: String): Null =>
  val v = load(s)
  if v is L then
    push(v, row())
    v[0]["id"] = 6
  print("if ${toJson(v)}")
ifForm("[{\"id\":1}]")
"##;
    let out = run(&format!("{IS_RECORD_LIST_PRELUDE}{body}"));
    assert_eq!(
        out.join("\n"),
        r##"top [{"id":8},{"id":7},{"id":9},{"id":9}] [{"id":8},{"id":7},{"id":9},{"id":9}]
doc {"rows":[{"id":5},{"id":9},{"id":9}]}
map {"a":[{"id":1},{"id":9}]}
deep [{"id":1,"kids":[{"id":20},{"id":9}]},{"id":3,"kids":[]}]
union {"rows":[{"id":1},{"id":9}]}
held [{"id":50},{"id":9}]
if [{"id":6},{"id":9}]"##
    );
}

// A list that cannot be converted keeps its storage, and a push to it faults rather than being lost.
#[test]
fn test_push_to_a_list_of_records_that_is_a_copy_faults() {
    let body = r##"
val attempt = (v: AnyVal): Null =>
  match v
    is L => pushIt(v)
    else => print("not L")
val extra = load("[{\"id\":1,\"x\":true}]")
match extra
  is L =>
    extra[0]["id"] = extra[0]["id"] + 6
    print("extra ${extra[0]["id"]}")
  else => print("not L")
val a = await(async(() =>
  val v = load("[{\"id\":1,\"x\":true}]")
  attempt(v)
  return toJson(v)
))
print("${a}")
val constant: AnyVal = frozen(load("[{\"id\":1}]"))
val b = await(async(() =>
  attempt(constant)
  return 1
))
print("${b}")
val empty: AnyVal = frozen(load("[]"))
val c = await(async(() =>
  attempt(empty)
  return 1
))
print("${c}")
val replace = (l: L): Null => l[0] = row()
val d = await(async(() =>
  val v = load("[{\"id\":1,\"x\":true}]")
  match v
    is L => replace(v)
    else => null
  return 1
))
print("${d}")
val e = await(async(() =>
  val v = load("[{\"id\":1,\"x\":true}]")
  if v is L then pushIt(v)
  return 1
))
print("${e}")
print("after ${toJson(extra)} ${toJson(constant)}")
"##;
    let out = run(&format!("{IS_RECORD_LIST_PRELUDE}{body}"));
    assert_eq!(out[0], "extra 7");
    for line in &out[1..6] {
        assert!(line.contains("cannot write to this copy"), "{out:?}");
    }
    assert_eq!(out[6], r##"after [{"id":7,"x":true}] [{"id":1}]"##);
}

// Testing a converted list again, and reading it, copies nothing.
#[test]
fn test_reading_a_list_of_records_narrowed_by_is_does_not_copy_it() {
    let program = |rows: usize| {
        let body = vec![format!("{{\\\"id\\\":1}}"); rows].join(",");
        format!(
            r##"{IS_RECORD_LIST_PRELUDE}
import {{ range }} from "std/iter"
val read = (v: AnyVal): Null =>
  var total = 0
  range(0, 100).for(i =>
    match v
      is L => total = total + v[i % 2]["id"]
      else => null
  )
  print(total)
val body = load("[{body}]")
read(body)
read(body)
"##
        )
    };
    let few = leak_counts_with_leak_runtime_env(&program(2), "is_reads_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&program(200), "is_reads_b", &[]);
    if std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_some() {
        assert!(few.is_some() && many.is_some(), "LIN_REQUIRE_LEAKCOUNT_RUNTIME is set but the leak-count runtime is not built");
    }
    if let (Some(few), Some(many)) = (few, many) {
        // Parsing allocates per row; a copy per read would add two hundred times as much.
        assert!(many.1 < few.1 + 200 * 25, "reading a narrowed list copied it: {few:?} {many:?}");
    }
}

// A record read out of an inline or generic record parameter is the stored record (issue #1108).
// Runs `src` with `$T` as a one-letter type name, which reads like a type parameter, and as a longer one.
fn check_shared(src: &str, want: &[&str]) {
    for name in ["R", "Rec"] {
        let src = src.replace("$T", name);
        assert_eq!(run(&src), want, "{name}");
        assert_eq!(run_rc_exact(&src), want, "{name}");
        if let Some(out) = run_asan_case(&src, true, true) {
            assert_eq!(out, want, "{name}");
        }
    }
}

// A record field of an inline or generic record parameter is the caller's record, however it is read,
// whatever the length of the declared type's name (#1108).
#[test]
fn test_nested_record_read_from_an_inline_or_generic_record_parameter_is_shared() {
    check_shared(
        r##"import { print } from "std/io"
type $T = { "n": Int32, "s": String }
type H = { "p": $T }
val inlineD = (h: { "p": $T }): $T =>
  val { "p": x } = h
  return x
val inlineR = (h: { "p": $T }): $T => h["p"]
val gD = <T>(h: { "p": T }): T =>
  val { "p": x } = h
  return x
val gR = <T>(h: { "p": T }): T => h["p"]
val c = (h: { "p": $T }): Null => h["p"] = { "n": 70, "s": "z" }
val r: $T = { "n": 1, "s": "a" }
val h: H = { "p": r }
val a = inlineD(h)
a["n"] = 2
print(r["n"])
val b = inlineR(h)
b["n"] = 3
print(r["n"])
val x = gD(h)
x["n"] = 4
print(r["n"])
val d = gR(h)
d["n"] = 5
print(r["n"])
c(h)
print(h["p"]["n"])
"##,
        &["2", "3", "4", "5", "70"],
    );
}

#[test]
fn test_nested_records_reached_through_inline_and_generic_parameters_are_shared() {
    check_shared(
        r##"import { print } from "std/io"
import { push } from "std/array"
import { toJson } from "std/json"
type $T = { "n": Int32, "s": String }
type H = { "p": $T }
type Outer = { "h": H }
type Opt = { "p": $T | Null }
type Lst = { "p": $T[] }
type M = { "p": { String: $T } }
val gd = <T>(h: { "p": T }): T =>
  val { "p": x } = h
  return x
val gi = <T>(h: { "p": T }): T => h["p"]
val id = (h: { "p": $T }): $T =>
  val { "p": x } = h
  return x
val ii = (h: { "p": $T }): $T => h["p"]
val bump = (r: $T) => r["n"] = r["n"] + 1

val r: $T = { "n": 0, "s": "a" }
val h: H = { "p": r }
bump(gd(h))
bump(gi(h))
bump(id(h))
bump(ii(h))
print("vars ${r["n"]}")
bump(gd({ "p": r }))
bump(gi({ "p": r }))
bump(id({ "p": r }))
bump(ii({ "p": r }))
print("literals ${r["n"]}")

val o: Outer = { "h": h }
val nested = <T>(x: { "h": { "p": T } }): T => x["h"]["p"]
val nestedI = (x: { "h": H }): $T => x["h"]["p"]
bump(nested(o))
bump(nested({ "h": { "p": r } }))
bump(nestedI(o))
bump(nestedI({ "h": h }))
val whole = gi(o["h"])
bump(gi({ "p": o })["h"]["p"])
print("nested ${r["n"]}")

val opt: Opt = { "p": r }
val x = gi(opt)
if x != null then bump(x)
val y = gd(opt)
if y != null then bump(y)
val on = (q: { "p": $T | Null }) =>
  val { "p": z } = q
  if z != null then
    bump(z)
    return null
on(opt)
on({ "p": r })
print("nullable ${r["n"]}")

val l: $T[] = [r]
val lst: Lst = { "p": l }
push(gi(lst), { "n": 100, "s": "b" })
push(gd({ "p": l }), { "n": 101, "s": "c" })
bump(gi(lst)[0])
bump(gd({ "p": l })[0])
print("list ${r["n"]} ${toJson(l)}")

val m: { String: $T } = { "k": r }
val mm: M = { "p": m }
val got = gi(mm)["k"]
if got != null then bump(got)
gi({ "p": m })["z"] = { "n": 7, "s": "z" }
print("map ${r["n"]} ${toJson(m)}")

val hid = (q: { "p": { "n": Int32 } }): Null => q["p"]["n"] = q["p"]["n"] + 10
hid({ "p": r })
print("inline nested shape ${r["n"]}")
"##,
        &["vars 4", "literals 8", "nested 13", "nullable 17", "list 19 [{\"n\":19,\"s\":\"a\"},{\"n\":100,\"s\":\"b\"},{\"n\":101,\"s\":\"c\"}]", "map 20 {\"k\":{\"n\":20,\"s\":\"a\"},\"z\":{\"n\":7,\"s\":\"z\"}}", "inline nested shape 30"],
    );
}

// A record literal built for a record parameter holds the records it is given, not copies (#1108).
#[test]
fn test_a_record_literal_argument_holds_the_records_it_is_given() {
    check_shared(
        r##"import { print } from "std/io"
type $T = { "n": Int32, "s": String }
type H = { "p": $T }
val named = (h: H) => h["p"]
val gen = <T>(h: { "p": T }) => h["p"]
val scal = (h: { "p": $T, "q": Int32 }) => h["p"]
val r: $T = { "n": 1, "s": "a" }
val a = named({ "p": r })
a["n"] = 2
print(r["n"])
val b = gen({ "p": r })
b["n"] = 3
print(r["n"])
val c = scal({ "p": r, "q": 1 })
c["n"] = 4
print(r["n"])
val w = { "p": r }
w["p"]["n"] = 5
print(r["n"])
"##,
        &["2", "3", "4", "5"],
    );
    check_shared(
        r##"import { print } from "std/io"
type $T = { "n": Int32, "s": String }
type Wide = { "n": Int32, "s": String, "e": Int32 }
val wr = (h: { "p": $T }) =>
  h["p"]["n"] = h["p"]["n"] + 1
val w: Wide = { "n": 1, "s": "w", "e": 0 }
wr({ "p": w })
print(w["n"])
val hw = { "p": w }
wr(hw)
print(w["n"])
print(hw["p"]["n"])
"##,
        &["2", "3", "3"],
    );
}

// A type parameter wins over a type of the same name (#1108).
#[test]
fn test_a_type_parameter_wins_over_a_type_of_the_same_name() {
    let src = r##"import { print } from "std/io"
type R = { "n": Int32, "s": String }
val get = <R>(h: { "p": R }): R => h["p"]
val bare = <R>(x: R): R => x
val pair = <R>(h: { "p": R, "q": R }): R[] => [h["p"], h["q"]]
print(get({ "p": 5 }) + 1)
print(get({ "p": "text" }))
print(bare(true))
print(pair({ "p": 1, "q": 2 }))
val r: R = { "n": 1, "s": "a" }
get({ "p": r })["n"] = 2
print(r["n"])
val outer = <R>(v: R) =>
  val inner = (h: { "p": R }): R => h["p"]
  return inner({ "p": v })
print(outer(7) + 1)
print(outer("z"))
"##;
    assert_eq!(run(src), vec!["6", "text", "true", "[1, 2]", "2", "8", "z"]);
}

// Every record field of a literal is kept, whatever its other generic fields hold (#1108).
#[test]
fn test_a_literal_with_other_generic_fields_still_holds_its_records() {
    check_shared(
        r##"import { print } from "std/io"
type $T = { "n": Int32, "s": String }
val one = <A>(h: { "a": A }): A => h["a"]
val two = <A, B>(h: { "a": A, "b": B }): A => h["a"]
val mix = <A>(h: { "a": A, "b": Int32 }): A => h["a"]
val t = (name: String, f: ($T) => $T): Null =>
  val r: $T = { "n": 1, "s": "a" }
  val o = f(r)
  o["n"] = 2
  print("${name} ${r["n"]}")
t("one", r => one({ "a": r }))
t("two, number", r => two({ "a": r, "b": 1 }))
t("two, string", r => two({ "a": r, "b": "x" }))
t("two records", r => two({ "a": r, "b": r }))
t("mixed", r => mix({ "a": r, "b": 1 }))
"##,
        &["one 2", "two, number 2", "two, string 2", "two records 2", "mixed 2"],
    );
}

#[test]
fn test_nested_record_parameter_calls_check_in_linear_time() {
    for params in ["(h: { \"p\": R }): R", "<T>(h: { \"p\": T }): T"] {
        let nest = (0..24).fold("r".to_string(), |inner, _| format!("f({{ \"p\": {inner} }})"));
        let src = format!(
            "import {{ print }} from \"std/io\"\ntype R = {{ \"n\": Int32 }}\nval f = {params} => h[\"p\"]\nval r: R = {{ \"n\": 1 }}\nval o = {nest}\no[\"n\"] = 2\nprint(r[\"n\"])\n"
        );
        let start = std::time::Instant::now();
        assert_eq!(run(&src), ["2"], "{params}");
        let took = start.elapsed();
        assert!(took.as_secs() < 30, "24 nested calls took {took:?}");
    }
}

// A write to the record's own field through a generic record parameter reaches the caller's record
// (#1114).
#[test]
fn test_writes_through_a_generic_record_parameter_reach_the_record() {
    check_shared(
        r##"import { print } from "std/io"
type $T = { "n": Int32, "s": String }
type O = { "p": $T, "q": Int32 }
val set = <T>(h: { "p": T, "q": Int32 }): Null =>
  h["q"] = h["q"] + 1
  return null
val deep = <T>(x: { "h": { "p": T, "q": Int32 } }): Null =>
  set(x["h"])
  x["h"]["q"] = x["h"]["q"] + 10
  return null
val o: O = { "p": { "n": 1, "s": "a" }, "q": 1 }
set(o)
print(o["q"])
deep({ "h": o })
print(o["q"])
val w = { "p": "x", "q": 1, "extra": true }
set(w)
print(w["q"])
"##,
        &["2", "13", "2"],
    );
}

// A function calling itself with its parameter wrapped in another record needs a new layout at every
// level: the deeper levels share one copy of the function (#1114).
#[test]
fn test_recursion_with_a_wrapped_record_parameter() {
    check_shared(
        r##"import { print } from "std/io"
val generic = <T>(h: { "p": T, "q": Int32 }, n: Int32): Int32 =>
  h["q"] = h["q"] + 1
  if n == 0 then
    return h["q"]
  return generic({ "p": h, "q": 0 }, n - 1)
val inline = (h: { "q": Int32 }, n: Int32): Int32 =>
  h["q"] = h["q"] + 1
  if n == 0 then
    return h["q"]
  return inline({ "p": h, "q": 0 }, n - 1)
val even = <T>(h: { "p": T, "q": Int32 }, n: Int32): Int32 =>
  h["q"] = h["q"] + 1
  if n == 0 then
    return h["q"]
  return odd({ "p": h, "q": 0 }, n - 1)
val odd = <U>(h: { "p": U, "q": Int32 }, n: Int32): Int32 =>
  if n == 0 then
    return h["q"]
  return even({ "p": h, "q": 0 }, n - 1)
val wrap = <T>(x: T, n: Int32): Int32 => if n == 0 then 7 else wrap({ "p": x }, n - 1)
val a = { "p": 1, "q": 0 }
print(generic(a, 2000))
print(a["q"])
val b = { "p": 1, "q": 0 }
print(inline(b, 2000))
print(b["q"])
print(wrap(1, 2000))
val c = { "p": 1, "q": 0 }
print(even(c, 2000))
print(c["q"])
"##,
        &["1", "1", "1", "1", "7", "1", "1"],
    );
}

// A generic record parameter called with more layouts than the specialisation budget shares one copy
// of the function for the rest, and every write still reaches its record (#1114).
#[test]
fn test_a_generic_record_parameter_called_with_many_layouts_is_bounded() {
    let mut src = String::from(
        r#"import { print } from "std/io"
val set = <T>(h: { "q": Int32, "p": T }): Null =>
  h["q"] = h["q"] + 1
  return null
var sum = 0
"#,
    );
    for i in 0..80 {
        src.push_str(&format!(
            "val v{i} = {{ \"p\": 1, \"q\": {i}, \"x{i}\": 0 }}\nset(v{i})\nsum = sum + v{i}[\"q\"]\n"
        ));
    }
    src.push_str("print(sum)\n");
    let (stderr, out) = run_with_spec_budget(&src, "4");
    assert!(stderr.contains("exceeded the specialization budget of 4"), "{stderr}");
    assert_eq!(out, vec!["3240"]);
}

// Mutual recursion that wraps the parameter in a list and in a record, and a self-call with the two
// type parameters swapped (#1114).
#[test]
fn test_wrapping_and_swapping_recursion_through_generic_record_parameters() {
    check_shared(
        r##"import { print } from "std/io"
val g = <T>(h: { "p": T }, n: Int32): Int32 => if n == 0 then 9 else k({ "p": [h] }, n - 1)
val k = <T>(h: { "p": T }, n: Int32): Int32 => if n == 0 then 10 else g({ "p": { "v": h } }, n - 1)
val two = <A, B>(h: { "a": A, "b": B }, n: Int32): Int32 =>
  if n == 0 then 11 else two({ "a": h["b"], "b": h["a"] }, n - 1)
print(g({ "p": 1 }, 51))
print(two({ "a": 1, "b": "s" }, 2001))
"##,
        &["10", "11"],
    );
}

// Destructuring an inline or generic record parameter reads each field at its declared type, whatever
// the type the caller's record holds it at (#1114).
#[test]
fn test_destructuring_a_record_parameter_in_a_loop() {
    check_shared(
        r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
type R = { "n": Int32, "s": String }
type Node = { "v": Int32, "next": Node | Null, "s": String }
type H = { "r": R, "s": String, "o": R | Null }
val tail: Node = { "v": 2, "next": null, "s": "b" }
val node: Node = { "v": 1, "next": tail, "s": "a" }
val h: H = { "r": { "n": 1, "s": "a" }, "s": "s${1}", "o": { "n": 4, "s": "d" } }
val follow = <T>({ next }: { "v": Int32, "next": T, "s": String }): T => next
val nextInline = ({ next }: { "v": Int32, "next": Node | Null, "s": String }): Node | Null => next
val several = <T>({ r, s, o }: { "r": T, "s": String, "o": R | Null }) => "${r} ${s} ${o}"
val nested = <T>({ "r": { "n": m, "s": t }, k }: { "r": R, "k": T }) => "${m} ${t} ${k}"
val wider = ({ s, o }: { "s": String | Null, "o": { "n": Int32 } | Null }) => "${s} ${o}"
val widerVal = <T>(q: { "s": String | Int32, "k": T }) =>
  val { s, k } = q
  return "${s} ${k}"
var last = ""
range(0, 50).for(i =>
  val inLambda = ({ s, r }: { "s": String, "r": R }) => "${s} ${r["n"]}"
  last = "${follow(node)}; ${nextInline(node)}; ${several(h)}; ${nested({ "r": h["r"], "k": "k${i}" })}"
  last = "${last}; ${wider(h)}; ${widerVal({ "s": "w${i}", "k": i })}; ${inLambda(h)}; ${[h].map(inLambda)}"
)
print(last)
"##,
        &[concat!(
            r#"{"v": 2, "next": null, "s": "b"}; {"v": 2, "next": null, "s": "b"}; "#,
            r#"{"n": 1, "s": "a"} s1 {"n": 4, "s": "d"}; 1 a k49; s1 {"n": 4}; w49 49; s1 1; ["s1 1"]"#
        )],
    );
}

// A destructured nullable record field is the record, whether the argument is a literal or a typed
// value (#1114).
#[test]
fn test_destructuring_a_nullable_record_field_keeps_the_record() {
    check_shared(
        r##"import { print } from "std/io"
type $T = { "x": Int32 }
val f = ({ v }: { "v": $T | Null }): $T | Null => v
print(f({ "v": { "x": 3 } }))
val q: { "v": $T | Null } = { "v": { "x": 4 } }
print(f(q))
"##,
        &[r#"{"x": 3}"#, r#"{"x": 4}"#],
    );
}

const FROM_JSON_ERROR_PRELUDE: &str = r#"import { print } from "std/io"
import { fromJson } from "std/json"
import { readJson } from "std/fs"
type Config = { "host": String, "port": Int32 }
type Loose = { "host": String | Null, "port": Int32 | Null }
type Ports = { String: Int32 }
type Tagged = { "type": String, "id": Int32 }
type Note = { "type": String, "message": String }
type MaybeConfig = Config | Null
type NumberOrPorts = Int32 | Ports
type Either = Config | Tagged
type NoteOrConfig = Config | Note
val missing = () => readJson("/nonexistent/lin-config.json")
val message = (r: AnyVal) => if r is Error then r["message"] else "not an error"
val cause: AnyVal = message(missing())
"#;

#[test]
fn test_from_json_gives_a_load_error_back_unchanged() {
    let src = [FROM_JSON_ERROR_PRELUDE, r#"val same = (r: AnyVal) => print(message(r) == cause)
same(Config.fromJson(missing()))
same(fromJson(Config, missing()))
same(Loose.fromJson(missing()))
same(Ports.fromJson(missing()))
same(Config[].fromJson(missing()))
same(MaybeConfig.fromJson(missing()))
same(NumberOrPorts.fromJson(missing()))
same(AnyVal.fromJson(missing()))
same(Int32.fromJson(missing()))
same(Tagged.fromJson(missing()))
same(Either.fromJson(missing()))
val made: Error = { "type": "error", "message": "made" }
print(message(Config.fromJson(made)))
"#].concat();
    let mut want = vec!["true"; 11];
    want.push("made");
    assert_eq!(run(&src), want);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_from_json_reads_error_shaped_data_into_a_target_with_a_type_field() {
    let src = [FROM_JSON_ERROR_PRELUDE, r#"val data: AnyVal = { "type": "error", "message": "boom", "id": 7 }
val t = Tagged.fromJson(data)
if t is Tagged then print(t["id"]) else print("lost")
val n = NoteOrConfig.fromJson(data)
if n is Note then print(n["message"]) else print("lost")
val bad: AnyVal = { "host": "h" }
print(message(Config.fromJson(bad)))
val ok = Config.fromJson({ "host": "h", "port": 80 })
if ok is Error then print("failed") else print(ok["port"])
"#].concat();
    assert_eq!(run(&src), vec!["7", "boom", "missing required field \"port\" at $", "80"]);
}

#[test]
fn test_from_json_of_a_load_error_does_not_leak() {
    assert_no_per_call_leak(
        |n| [FROM_JSON_ERROR_PRELUDE, &format!(r#"import {{ range, for }} from "std/iter"
range(0, {n}).for(i =>
  Config.fromJson(missing())
  Config[].fromJson(missing())
  Ports.fromJson(missing())
  Tagged.fromJson(missing())
  Int32.fromJson(missing())
)
print("done")
"#)].concat(),
        "from_json_load_error",
    );
}

#[test]
fn test_changing_the_shape_of_a_record_held_as_anyval_names_from_json() {
    let added = run_expect_err(r#"type P = { "a": Int32 }
val p: P = { "a": 1 }
val v: AnyVal = p
v["b"] = 2
"#);
    assert!(added.contains("cannot add the field `b`") && added.contains("`T.fromJson(value)`"), "{added}");
    let kind = run_expect_err(r#"type P = { "a": Int32 }
val p: P = { "a": 1 }
val v: AnyVal = p
v["a"] = "one"
"#);
    assert!(kind.contains("record field `a`") && kind.contains("it takes Int32, not a String"), "{kind}");
}

// A local bound to a nested record of a record parameter is the caller's record, also when the
// caller's record has more fields than the parameter declares (#1135).
#[test]
fn test_a_write_through_a_local_bound_to_a_narrower_nested_record_reaches_it() {
    check_shared(
        r##"import { print } from "std/io"
type W = { "r": { "n": Int32, "z": Int32 } }
val put = (h: { "r": { "n": Int32 } }): Null =>
  val r = h["r"]
  r["n"] = 50
  return null
val des = (h: { "r": { "n": Int32 } }): Null =>
  val { r } = h
  r["n"] = 51
  return null
val par = ({ r }: { "r": { "n": Int32 } }): Null =>
  r["n"] = 52
  return null
val wr = (r: { "n": Int32 }) => r["n"] = 53
val call = (h: { "r": { "n": Int32 } }): Null =>
  wr(h["r"])
  return null
val w: W = { "r": { "n": 1, "z": 2 } }
put(w)
print(w["r"])
des(w)
print(w["r"])
par(w)
print(w["r"])
call(w)
print(w["r"])
"##,
        &[r#"{"n": 50, "z": 2}"#, r#"{"n": 51, "z": 2}"#, r#"{"n": 52, "z": 2}"#, r#"{"n": 53, "z": 2}"#],
    );
}

#[test]
fn test_aliases_and_closures_of_a_narrower_nested_record_write_the_record() {
    check_shared(
        r##"import { print } from "std/io"
import { keys } from "std/object"
import { range, for, map } from "std/iter"
type W = { "r": { "n": Int32, "s": String, "z": Int32 }, "k": Int32 }
val bumpI = (x: { "n": Int32 }) => x["n"] = x["n"] + 1
val show = <T>(h: { "r": { "n": Int32, "s": String }, "k": T }): String =>
  val r = h["r"]
  val alias = r
  alias["n"] = alias["n"] + 1
  val inc = () => r["n"] = r["n"] + 1
  inc()
  range(0, 3).for(i => r["n"] = r["n"] + 1)
  if h["r"]["n"] > 0 then
    val again = h["r"]
    again["n"] = again["n"] + 1
    bumpI(again)
    bumpI(alias)
  return "${r} ${keys(alias)} ${r["n"]} ${[r].map(x => x["s"])} ${r == { "n": r["n"], "s": r["s"] }}"
val reader = (h: { "r": { "n": Int32, "s": String } }): { "n": Int32, "s": String } =>
  val r = h["r"]
  return r
val des = ({ r }: { "r": { "n": Int32, "s": String } }): String =>
  val other = r
  other["n"] = other["n"] + 1
  bumpI(r)
  return "${r} ${other}"
val w: W = { "r": { "n": 0, "s": "s${1}", "z": 9 }, "k": 1 }
var last = ""
range(0, 100).for(i => last = "${show(w)} | ${reader(w)} | ${des(w)}")
print(last)
print(w)
val l: W[] = [w]
l.for(x => print(show(x)))
"##,
        &[
            r#"{"n": 998, "s": "s1"} ["n", "s"] 998 ["s1"] true | {"n": 998, "s": "s1"} | {"n": 1000, "s": "s1"} {"n": 1000, "s": "s1"}"#,
            r#"{"r": {"n": 1000, "s": "s1", "z": 9}, "k": 1}"#,
            r#"{"n": 1008, "s": "s1"} ["n", "s"] 1008 ["s1"] true"#,
        ],
    );
}

// Field order is no part of a record's type: a record written in another order than a parameter or
// variable declares is read at the right fields and written in place (#1145).
#[test]
fn test_a_record_in_another_field_order_is_read_and_written_in_place() {
    check_shared(
        r##"import { print } from "std/io"
import { keys } from "std/object"
type $T = { "flag": Boolean, "s": String, "n": Int32, "big": Int64, "in": { "p": Int32, "q": String } }
val dump = (r: $T): String => "${r["flag"]} ${r["s"]} ${r["n"]} ${r["big"]} ${r["in"]["p"]} ${r["in"]["q"]}"
val bump = (r: $T): Null =>
  r["n"] = r["n"] + 1
  r["in"]["p"] = r["in"]["p"] + 1
  return null
val gen = <A>(h: { "r": { "x": A, "s": String, "n": Int32 } }): String => "${h["r"]["x"]} ${h["r"]["s"]} ${h["r"]["n"]}"
val inline = (h: { "r": { "s": String, "n": Int32 } }): Null =>
  h["r"]["n"] = h["r"]["n"] + 10
  return null
val o = { "in": { "q": "qq", "p": 5 }, "big": 10000000000, "n": 1, "s": "str", "flag": true }
val t: $T = o
bump(t)
print(dump(o))
val l: $T[] = [o]
bump(l[0])
print(dump(o))
val m: { String: $T } = {}
m["k"] = o
val g = m["k"]
if g != null then bump(g)
val u: $T | String = o
if u is $T then bump(u)
val a: AnyVal = o
if a is $T then bump(a)
print(dump(o))
print(o)
print(keys(o))
print(gen({ "r": { "n": 1, "s": "x", "x": 5 } }))
val w = { "r": { "n": 1, "s": "x" } }
inline(w)
print(w)
"##,
        &[
            "true str 2 10000000000 6 qq",
            "true str 3 10000000000 7 qq",
            "true str 6 10000000000 10 qq",
            r#"{"in": {"q": "qq", "p": 10}, "big": 10000000000, "n": 6, "s": "str", "flag": true}"#,
            r#"["in", "big", "n", "s", "flag"]"#,
            "5 x 1",
            r#"{"r": {"n": 11, "s": "x"}}"#,
        ],
    );
}

// A record prints and serialises in the order it was created with, however it is stored: in a list,
// a frozen list, on another thread, through another module's type. `keys`, `entries` and a spread
// follow the type it is read at (#1145).
#[test]
fn test_a_record_keeps_its_own_field_order_wherever_it_is_stored() {
    let lib = TempProject::new("field_order", &[(
        "lib.lin",
        "export type T = { \"n\": Int32, \"m\": Int32 }\n\
         export val bump = (t: T): Null =>\n  t[\"n\"] = t[\"n\"] + 1\n  return null\n",
    )]);
    let src = format!(
        r##"import {{ print }} from "std/io"
import {{ concat, map }} from "std/iter"
import {{ push, set, sortBy }} from "std/array"
import {{ keys, entries }} from "std/object"
import {{ toString }} from "std/string"
import {{ toJson }} from "std/json"
import {{ async, await, frozen }} from "std/async"
import {{ T, bump }} from "{}"
val o = {{ "m": 5, "n": 6 }}
val t: T = o
bump(t)
print(o)
print(t.toString())
print(toJson(t))
print(keys(t))
print(entries(t))
print({{ ...t }})
print(t == {{ "n": 7, "m": 5 }})
val a = {{ "n": 1, "m": 2 }}
val xs: T[] = [a]
xs.push(o)
print(xs)
print(xs[1])
xs.set(0, o)
print(xs.concat([a]))
print(xs.sortBy(x => x["n"]))
print(frozen(xs))
val mixed: T[] = [{{ "n": 1, "m": 2 }}]
val b = {{ "m": 3, "n": 4 }}
mixed.push(b)
val f = frozen(mixed)
print(f)
print(f[1])
val c = {{ "m": 8, "n": 9 }}
val zs: T[] = [c]
val p = async(() => zs)
print(await(p))
"##,
        lib.path("lib")
    );
    let want = [
        r#"{{"m": 5, "n": 7}}"#,
        r#"{{"m": 5, "n": 7}}"#,
        r#"{{"m":5,"n":7}}"#,
        r#"["n", "m"]"#,
        r#"[["n", 7], ["m", 5]]"#,
        r#"{{"n": 7, "m": 5}}"#,
        "true",
        r#"[{{"n": 1, "m": 2}}, {{"m": 5, "n": 7}}]"#,
        r#"{{"m": 5, "n": 7}}"#,
        r#"[{{"m": 5, "n": 7}}, {{"m": 5, "n": 7}}, {{"n": 1, "m": 2}}]"#,
        r#"[{{"m": 5, "n": 7}}, {{"m": 5, "n": 7}}]"#,
        r#"[{{"m": 5, "n": 7}}, {{"m": 5, "n": 7}}]"#,
        r#"[{{"n": 1, "m": 2}}, {{"m": 3, "n": 4}}]"#,
        r#"{{"m": 3, "n": 4}}"#,
        r#"[{{"m": 8, "n": 9}}]"#,
    ]
    .map(|line| line.replace("{{", "{").replace("}}", "}"));
    assert_eq!(run(&src), want);
    assert_eq!(run_rc_exact(&src), want);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_writes_through_a_reordered_type_reach_the_original() {
    let cases: [(&str, &[&str]); 2] = [
        (
            r##"import { print } from "std/io"
import { map, for, range } from "std/iter"
type P = { "x": Int32, "y": Int32 }
type Q = { "y": Int32, "x": Int32 }
val mk = (i: Int32): P => { "x": i, "y": i + 1 }
val ps: P[] = range(0, 3).map(i => mk(i))
val bump = (q: Q): Null =>
  q["x"] = q["x"] + 100
  return null
val one = mk(7)
bump(one)
print(one)
bump(ps[1])
print(ps)
val q: Q = ps[2]
q["y"] = 55
print(ps[2]["y"])
val keep = ps.map(p => p)
val qs: Q[] = keep
qs[0]["x"] = 9
print(keep[0]["x"])
print(ps[0]["x"])
"##,
            &[r#"{"x": 107, "y": 8}"#, r#"[{"x": 0, "y": 1}, {"x": 101, "y": 2}, {"x": 2, "y": 3}]"#, "55", "9", "9"],
        ),
        (
            r##"import { print } from "std/io"
type Node = { "v": Int32, "next": Node | Null }
type Node2 = { "next": Node2 | Null, "v": Int32 }
val list: Node = { "v": 1, "next": { "v": 2, "next": null } }
val setLast = (n: Node2): Null =>
  val next = n["next"]
  if next == null then n["v"] = 99 else setLast(next)
  return null
setLast(list)
print(list)
val n = list["next"]
if n != null then print(n["v"])
"##,
            &[r#"{"v": 1, "next": {"v": 99, "next": null}}"#, "99"],
        ),
    ];
    for (src, want) in cases {
        assert_eq!(run(src), want);
        assert_eq!(run_rc_exact(src), want);
        if let Some(out) = run_asan_case(src, true, true) {
            assert_eq!(out, want);
        }
    }
}

// A field typed as an integer literal is as wide as the integer that stores it (#1152): a lone
// literal got a 1-byte slot and was written as an i32 or i64 over its neighbours.
#[test]
fn test_integer_literal_fields_have_the_slot_of_their_storage() {
    let src = r#"import { print } from "std/io"
import { push } from "std/array"
import { fromJson, toJson } from "std/json"
import { frozen } from "std/async"
type W = { "b": Boolean, "ver": 1, "n": Int32 }
val w: W = { "b": true, "ver": 1, "n": 77 }
print(w)
type N = { "ver": 1, "a": Boolean, "c": Boolean, "d": Boolean, "e": UInt8 }
val n: N = { "ver": 1, "a": true, "c": true, "d": true, "e": 9 }
print(n)
print(n["ver"] == 1)
type V = { "b": Boolean, "id": 5000000000, "n": Int32 }
val vs: V[] = [{ "b": true, "id": 5000000000, "n": 1 }]
vs.push(vs[0])
vs[0]["n"] = 5
print(vs)
print(vs[0] == vs[1])
print(frozen(vs)[1]["id"])
val j: AnyVal = { "n": 9, "id": 5000000000, "b": true }
val v = V.fromJson(j)
print(toJson(v))
type U = { "b": Boolean, "id": 1 | 5000000000, "n": Int32 }
val u: U = { "b": true, "id": 5000000000, "n": 77 }
u["id"] = 1
print(u)
u["id"] = 5000000000
print(u)
type S = { "type": "a", "b": Boolean, "ver": 1, "id": 5000000000, "n": UInt8 } | { "type": "b", "ver": 2, "m": UInt8 }
val mk = (i: Int32): S => if i == 0 then { "type": "a", "b": true, "ver": 1, "id": 5000000000, "n": 7 } else { "type": "b", "ver": 2, "m": 8 }
print(mk(0))
print(mk(1))
type At = { "x": Int32, "y": Float64 }
type X = { "b": Boolean, "f": Float64[], "os": At | Null, "kind": "a" | "b", "ver": 1, "type": String | Null }
val x: AnyVal = { "os": { "x": -3, "y": 1000.0 }, "kind": "a", "ver": 1, "type": null, "b": true, "f": [2.5] }
print(X.fromJson(x))
"#;
    let want = [
        r#"{"b": true, "ver": 1, "n": 77}"#,
        r#"{"ver": 1, "a": true, "c": true, "d": true, "e": 9}"#,
        "true",
        r#"[{"b": true, "id": 5000000000, "n": 5}, {"b": true, "id": 5000000000, "n": 5}]"#,
        "true",
        "5000000000",
        r#"{"b":true,"id":5000000000,"n":9}"#,
        r#"{"b": true, "id": 1, "n": 77}"#,
        r#"{"b": true, "id": 5000000000, "n": 77}"#,
        r#"{"type": "a", "b": true, "ver": 1, "id": 5000000000, "n": 7}"#,
        r#"{"type": "b", "ver": 2, "m": 8}"#,
        r#"{"b": true, "f": [2.5], "os": {"x": -3, "y": 1000.0}, "kind": "a", "ver": 1, "type": null}"#,
    ];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

// A list of wider records reaching a `| Null` or `| String` list of narrower ones is rebuilt, not
// indexed at the narrow layout's offsets (#1152). `LIN_VERIFY_LAYOUT` checks every static read.
#[test]
fn test_a_list_of_wider_records_behind_a_union_is_read_at_its_own_offsets() {
    let src = r#"import { print } from "std/io"
type Acc = { "id": Float64, "balance": Int32, "owner": String }
type B = { "balance": Int32 }
val a: Acc = { "id": 1.5, "balance": 100, "owner": "Ann" }
val arr: Acc[] = [a]
val named = (p: B[] | Null): Int32 =>
  if p is Null then return 0
  return p[0]["balance"]
val inline = (p: { "balance": Int32 }[] | Null): Int32 =>
  if p is Null then return 0
  return p[0]["balance"]
val other = (p: B[] | String): Int32 =>
  if p is String then return 0
  return p[0]["balance"]
val fields: { "r": Acc }[] = [{ "r": a }]
val nested = (p: { "r": B }[] | Null): Int32 =>
  if p is Null then return 0
  return p[0]["r"]["balance"]
val same: B[] = [{ "balance": 5 }]
print(named(arr))
print(inline(arr))
print(other(arr))
print(nested(fields))
print(named(same))
"#;
    let want = ["100", "100", "100", "100", "5"];
    assert_eq!(run_env(src, &[("LIN_VERIFY_LAYOUT", "1")]), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_object_rest_holds_every_other_field_of_the_value() {
    let src = r##"import { print } from "std/io"
import { for } from "std/iter"
type Two = { "a": Int32, "b": Int32 }
val full = { "a": 1, "b": 2, "secret": "s" }
val inline = ({ a, ...others }: { "a": Int32, "b": Int32 }) => others
val named = ({ a, ...others }: Two) => others
val viaVal = () =>
  val { a, ...others } = full
  return others
val viaNamedVal = () =>
  val narrow: Two = full
  val { a, ...others } = narrow
  return others
val viaMatch = (v: AnyVal) =>
  match v
    is { a, ...others } => return others
    else => return null
[inline(full), viaVal(), viaMatch(full), named(full), viaNamedVal()].for(others =>
  print(others["secret"])
  print(others["b"])
  print(others["a"])
  print(others["nope"])
)
"##;
    let mut want: Vec<&str> = std::iter::repeat_n(["s", "2", "null", "null"], 3).flatten().collect();
    want.extend(std::iter::repeat_n(["null", "2", "null", "null"], 2).flatten());
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
}

#[test]
fn test_an_anyval_arm_against_a_declared_record_is_refused() {
    let prelude = "type R = { \"status\": Int32 }\nval other = (): AnyVal => { \"status\": 200 }\nval no: R = { \"status\": 404 }\n";
    for body in [
        "val handle = (b: Boolean): R =>\n  return if b then other() else no\n",
        "val handle = (b: Boolean): R =>\n  return match b\n    is true => other()\n    else => no\n",
    ] {
        let err = run_expect_err(&format!("{prelude}{body}"));
        for wanted in ["Expected type R, got AnyVal", "R.fromJson(v)", "match v is R"] {
            assert!(err.contains(wanted), "{wanted}: {err}");
        }
    }
}

// A checked `AnyVal` may hold a packed list of any record layout, which no static type relates to
// the target's: it is projected by name unless its descriptor is the target's (#1133, #1145).
#[test]
fn test_a_packed_list_held_as_an_anyval_is_read_at_the_targets_offsets() {
    let layouts = [
        (r#"{ "n": Int32, "s": String }"#, r#"{ "n": 1, "s": "a" }"#),
        (r#"{ "id": Float64, "n": Int32, "s": String }"#, r#"{ "id": 1.5, "n": 1, "s": "a" }"#),
        (r#"{ "s": String, "n": Int32 }"#, r#"{ "s": "a", "n": 1 }"#),
        (r#"{ "n": UInt8, "s": String }"#, r#"{ "n": 1, "s": "a" }"#),
        (r#"{ "n": Int64, "s": String }"#, r#"{ "n": 1, "s": "a" }"#),
        (r#"{ "n": Int32 | Null, "s": String }"#, r#"{ "n": 1, "s": "a" }"#),
        (r#"{ "n": AnyVal, "s": String }"#, r#"{ "n": 1, "s": "a" }"#),
        (r#"{ "n": 1, "s": String }"#, r#"{ "n": 1, "s": "a" }"#),
    ];
    for (ty, value) in layouts {
        let src = format!(
            r##"import {{ print }} from "std/io"
type R = {{ "n": Int32, "s": String }}
type Rs = R[]
type S = {ty}
val src: S[] = [{value}]
val y: AnyVal = src
val show = (r: R[]) => print("${{r[0]["n"]}} ${{r[0]["s"]}}")
val plain: R[] = y
show(plain)
val opt: R[] | Null = y
if opt != null then show(opt)
val matched = (v: AnyVal) =>
  match v
    is Rs => show(v)
    else => print("no")
matched(y)
show(y)
"##
        );
        let want = ["1 a"; 4];
        assert_eq!(run_env(&src, &[("LIN_VERIFY_LAYOUT", "1")]), want, "{ty}");
        assert_eq!(run_rc_exact(&src), want, "{ty}");
        if let Some(out) = run_asan_case(&src, true, true) {
            assert_eq!(out, want, "{ty}");
        }
    }
}

#[test]
fn test_a_union_of_record_types_equals_a_matching_record() {
    let out = run(r#"
import { print } from "std/io"
import { error } from "std/object"
import { indexOf, unique, length } from "std/array"
type P = { "x": Int32, "s": String }
type R = { "s": String, "x": Int32 }
type Q = { "w": Int32 }
val pq = (i: Int32): P | Q =>
  if i < 0 then return { "w": i }
  return { "x": i, "s": "v" }
val pe = (i: Int32): P | Error =>
  if i < 0 then return error("neg")
  return { "x": i, "s": "v" }
val pqn = (i: Int32): P | Q | Null =>
  if i < 0 then return null
  if i == 0 then return { "w": i }
  return { "x": i, "s": "v" }
val lit: P = { "x": 1, "s": "v" }
val reordered: R = { "s": "v", "x": 1 }
val w: Q = { "w": 0 }
val other: P = { "x": 2, "s": "v" }
print("${pq(1) == lit} ${lit == pq(1)} ${pq(1) != lit} ${lit != pq(1)}")
print("${pe(1) == lit} ${reordered == pe(1)} ${pe(1) == other} ${pe(-1) == error("neg")}")
print("${pqn(1) == lit} ${w == pqn(0)} ${pqn(0) == lit} ${pqn(-1) == null}")
print("${pq(1) == pe(1)} ${pe(1) == pqn(1)} ${pq(1) == pq(2)}")
val us: (P | Q)[] = [pq(1), pq(2)]
val es: (P | Error)[] = [pe(1), pe(-1)]
val ps: P[] = [lit, other]
print("${us.indexOf(other)} ${es.indexOf(lit)} ${ps.indexOf(pe(2))} ${[pq(1), lit, reordered].unique().length()}")
val held: { "u": P | Q } = { "u": pq(1) }
print("${us == ps} ${ps == us} ${held["u"] == lit} ${held == { "u": lit }}")
"#);
    assert_eq!(
        out,
        [
            "true true false false",
            "true true false true",
            "true true false true",
            "true true false",
            "1 0 1 1",
            "true true true true",
        ]
    );
}

#[test]
fn test_equal_records_and_maps_share_a_hash_whatever_their_field_order() {
    let out = run(r#"
import { print } from "std/io"
import { hash } from "std/encoding"
import { unique, length } from "std/array"
type P = { "x": Int32, "s": String, "tags": String[] }
type R = { "tags": String[], "s": String, "x": Int32 }
val p: P = { "x": 1, "s": "a", "tags": ["t"] }
val r: R = { "tags": ["t"], "s": "a", "x": 1 }
val m: AnyVal = { "s": "a", "tags": ["t"], "x": 1 }
val anyP: AnyVal = p
val anyR: AnyVal = r
print("${hash(p) == hash(r)} ${hash(p) == hash(m)} ${hash([p]) == hash([r])}")
print([anyP, anyR, m].unique().length())
"#);
    assert_eq!(out, ["true true true", "1"]);
}

// A walk of a record list hints the cache at an element some places ahead. The hint reads a pointer
// from the list, so it must stay inside it at every length, for a list that grows during the walk and
// for the inline form `frozen()` builds, which holds no pointers.
#[test]
fn test_walking_a_record_list_of_any_length() {
    assert_union_case(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, for, filter, reduce, some, find, while } from "std/iter"
import { sum, push, sortBy, length } from "std/array"
import { frozen } from "std/async"
type P = { "x": Int32, "name": String }
val make = (n: Int32): P[] => range(0, n).map(i => { "x": i, "name": "n${i}" }).sortBy(p => (p["x"] * 7) % 41)
val walks = (xs: P[]): String =>
  var seen = 0
  xs.for(p => seen = seen + p["x"])
  var i = 0
  var counted = 0
  while(() =>
    if i >= xs.length() then return false
    counted = counted + xs[i]["x"]
    i = i + 1
    return true
  )
  val offset = range(0, xs.length() / 2).reduce(0, (a, k) => a + xs[k + xs.length() / 2]["x"])
  val big = xs.filter(p => p["x"] > 3).length()
  return "${xs.reduce(0, (a, p) => a + p["x"])} ${xs.map(p => length(p["name"])).sum()} ${seen} ${counted} ${big} ${xs.some(p => p["x"] == 39)}"
range(0, 5).for(k =>
  val n = [0, 1, 16, 17, 40][k]
  print(walks(make(n)))
  val f = frozen(make(n))
  print(walks(f))
)
val grows = make(20)
grows.for(p => if p["x"] < 20 then push(grows, { "x": p["x"] + 100, "name": "late" }))
print("${grows.length()} ${grows.reduce(0, (a, p) => a + p["x"])}")
val long = make(140000)
var last = 0
long.for(p => last = last + p["x"] % 10)
val byIndex = (xs: P[]): Int32 => range(0, xs.length()).reduce(0, (a, i) => a + xs[i]["x"] % 10)
print("${long.length()} ${long.reduce(0, (a, p) => a + p["x"] % 10)} ${last} ${byIndex(long)} ${long.map(p => length(p["name"])).sum()}")
var visited = 0
long.for(p =>
  visited = visited + 1
  if p["x"] < 200000 && p["x"] % 100 == 0 then push(long, { "x": p["x"] + 200000, "name": "late" })
)
print("${visited} ${long.length()}")
"#,
        &[
            "0 0 0 0 0 false",
            "0 0 0 0 0 false",
            "0 2 0 0 0 false",
            "0 2 0 0 0 false",
            "120 38 120 120 12 false",
            "120 38 120 120 12 false",
            "136 41 136 136 13 false",
            "136 41 136 136 13 false",
            "780 110 780 780 36 true",
            "780 110 780 780 36 true",
            "40 2380",
            "140000 630000 630000 630000 868890",
            "140000 141400",
        ],
    );
}

#[test]
fn test_record_walks_prefetch_and_other_reads_do_not() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, reduce, while } from "std/iter"
import { length } from "std/array"
type P = { "x": Int32 }
val reduced = (xs: P[]): Int32 => xs.reduce(0, (a, p) => a + p["x"])
val ranged = (xs: P[]): Int32 => range(1, xs.length()).reduce(0, (a, i) => a + xs[i]["x"])
val looped = (xs: P[]): Int32 =>
  var i = 0
  var t = 0
  while(() =>
    t = t + xs[i]["x"]
    i = i + 1
    return i < xs.length()
  )
  return t
val stored: P[] = [{ "x": 3 }]
val reread = (n: Int32): Int32 => range(0, n).reduce(0, (a, i) => a + stored[i]["x"])
val random = (xs: P[], k: Int32): Int32 => xs[k]["x"]
val numbers = (xs: Int32[]): Int32 => xs.reduce(0, (a, x) => a + x)
val rows: P[] = [{ "x": 1 }, { "x": 2 }]
print("${reduced(rows)} ${ranged(rows)} ${looped(rows)} ${random(rows, 1)} ${numbers([1, 2])} ${reread(1)}")
"#,
    );
    for walk in ["reduced", "ranged", "looped"] {
        let f = ir_function(&ir, walk);
        assert!(f.contains("@llvm.prefetch"), "{walk} does not prefetch:\n{f}");
    }
    for other in ["random", "numbers", "reread"] {
        let f = ir_function(&ir, other);
        assert!(!f.contains("@llvm.prefetch"), "{other} prefetches:\n{f}");
    }
}
#[test]
fn test_a_walk_looking_records_up_in_a_map_starts_later_lookups() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { for } from "std/iter"
type O = { "k": Int32, "name": String }
type C = { "label": String }
val join = (os: O[], m: { Int32: C }) =>
  os.for(o =>
    val c = m[o["k"]]
    if c != null then print("${c["label"]} ${o["name"]}")
  )
val fixed = (os: O[], m: { Int32: C }, k: Int32) =>
  os.for(o =>
    val c = m[k]
    if c != null then print("${c["label"]} ${o["name"]}")
  )
val rows: O[] = [{ "k": 1, "name": "a" }]
val m: { Int32: C } = {}
m[1] = { "label": "x" }
join(rows, m)
fixed(rows, m, 1)
"#,
    );
    let join = ir_function(&ir, "join");
    assert!(join.contains("@__lin_prefetch_lookup_stub"), "no lookup hint:\n{join}");
    assert!(join.contains("@__lin_prefetch_fields_stub"), "no field hint:\n{join}");
    let fixed = ir_function(&ir, "fixed");
    assert!(!fixed.contains("@__lin_prefetch_lookup_stub"), "lookup hint for a key that is not the element's:\n{fixed}");
}

#[test]
fn test_a_record_put_into_a_union_with_error_is_shared() {
    let out = run(r#"
import { print } from "std/io"
type Point = { "x": Int32, "tags": Int32[] }
val p: Point = { "x": 1, "tags": [5, 6] }
val u: Point | Error = p
p["x"] = 99
print(u)
if u is Point then
  u["tags"] = [12]
print(p)
val describe = (v: Point | Error): String =>
  if v is Error then return "error"
  return "${v["x"]} ${v["tags"]}"
print(describe(u))
"#);
    assert_eq!(out, [r#"{"x": 99, "tags": [5, 6]}"#, r#"{"x": 99, "tags": [12]}"#, "99 [12]"]);
}

#[test]
fn test_a_record_in_a_union_with_error_keeps_the_field_types_it_was_declared_with() {
    let out = run(r#"
import { print } from "std/io"
type R = { "k": String | Null, "n": Int32 }
val clear = (u: R | Error): R | Error =>
  if u is R then
    u["k"] = null
  return u
val mk = (): R | Error => return { "k": "a${1}", "n": 1 }
val lit: R | Error = { "k": "b${1}", "n": 2 }
print(clear(mk()))
print(clear(lit))
"#);
    assert_eq!(out, [r#"{"k": null, "n": 1}"#, r#"{"k": null, "n": 2}"#]);
}

#[test]
fn test_a_write_through_an_error_narrowed_record_reaches_the_union() {
    let out = run(r#"
import { print } from "std/io"
import { push } from "std/array"
type Msg = { "type": String, "message": String }
val u: Msg | Error = { "type": "error", "message": "one" }
if u is Error then
  val e: Error = u
  e["message"] = "bound"
  print(u)
var errs: Error[] = []
if u is Error then push(errs, u)
errs[0]["message"] = "listed"
print(u)
"#);
    assert_eq!(out, [r#"{"type": "error", "message": "bound"}"#, r#"{"type": "error", "message": "listed"}"#]);
}

#[test]
fn test_a_record_is_shared_with_every_union_it_is_put_into() {
    let members = [
        "Error", "Null", "String", "Int32", "Boolean", "Float64", "Int32[]", "R[]", "{ String: Int32 }",
        "{ String: String }", "Other", "Error | Null", "Error | String", "Error | Other",
    ];
    for member in members {
        let out = run(&format!(
            r#"
import {{ print }} from "std/io"
import {{ toJson }} from "std/json"
type R = {{ "x": Int32, "y": Int32 }}
type Other = {{ "n": String }}
type U = R | {member}
val p: R = {{ "x": 1, "y": 2 }}
val u: U = p
p["x"] = 99
print(u)
if u is R then u["y"] = 7
print(p)
val back: R = {{ "x": 99, "y": 7 }}
print(u == back)
print(toJson(u))
"#
        ));
        assert_eq!(out, [r#"{"x": 99, "y": 2}"#, r#"{"x": 99, "y": 7}"#, "true", r#"{"x":99,"y":7}"#], "R | {member}");
    }
}

#[test]
fn test_a_record_stored_in_a_place_typed_as_a_union_is_shared() {
    let places = [
        ("variable", "val u: U = p", "u"),
        ("module var", "g = p", "g"),
        ("captured var", "var u: U = \"\"\n  val put = (): Null => u = p\n  put()", "u"),
        ("map literal", "val m: { String: U } = { \"k\": p }", "m[\"k\"]"),
        ("computed key", "val m: { String: U } = { \"${1}\": p }", "m[\"1\"]"),
        ("map store", "val m: { String: U } = {}\n  m[\"k\"] = p", "m[\"k\"]"),
        ("integer map store", "val m: { Int32: U } = {}\n  m[1] = p", "m[1]"),
        ("nested map store", "val m: { String: { String: U } } = {}\n  m[\"a\"][\"k\"] = p", "m[\"a\"][\"k\"]"),
        (
            "optional map store",
            "var o: { String: U } | Null = null\n  o = {}\n  val m: { String: U } = o ?? {}\n  m[\"k\"] = p",
            "m[\"k\"]",
        ),
        ("map spread", "val a: { String: U } = { \"k\": p }\n  val m: { String: U } = { ...a }", "m[\"k\"]"),
        ("mapValues", "val a: { String: U } = { \"k\": p }\n  val m = mapValues(a, v => v)", "m[\"k\"]"),
        ("fromEntries", "val es: [String, U][] = [[\"k\", p]]\n  val m = fromEntries(es)", "m[\"k\"]"),
        ("generic store", "val v: U = p\n  val m = keep({}, v)", "m[\"k\"]"),
        ("record field", "val b: Box = { \"f\": p }", "b[\"f\"]"),
        ("record field store", "val b: Box = { \"f\": \"\" }\n  b[\"f\"] = p", "b[\"f\"]"),
        ("tuple literal", "val t: [U, Int32] = [p, 1]", "t[0]"),
        ("tuple store", "val t: [U, Int32] = [\"\", 1]\n  t[0] = p", "t[0]"),
        ("list literal", "val xs: U[] = [p]", "xs[0]"),
        ("list push", "val xs: U[] = []\n  push(xs, p)", "xs[0]"),
        ("list store", "val xs: U[] = [\"\"]\n  xs[0] = p", "xs[0]"),
        ("list set", "val xs: U[] = [\"\"]\n  set(xs, 0, p)", "xs[0]"),
        ("return", "val u = same(p)", "u"),
        ("default", "val u = orElse(p)", "u"),
    ];
    let mut source = String::from(
        r#"
import { print } from "std/io"
import { push, set } from "std/array"
import { fromEntries, mapValues } from "std/object"
type R = { "x": Int32 }
type U = R | String
type Box = { "f": U }
var g: U = ""
val same = (p: R): U => p
val orElse = (p: R, u: U = p): U => u
val keep = <T>(m: { String: T }, v: T): { String: T } =>
  m["k"] = v
  return m
"#,
    );
    for (i, (name, store, read)) in places.iter().enumerate() {
        source.push_str(&format!(
            r#"
val place{i} = (p: R): Null =>
  {store}
  val got = {read}
  if got is R then got["x"] = 55
  val there = p["x"]
  p["x"] = 56
  val again = {read}
  if again is R then print("{name} ${{there}} ${{again["x"]}}")
place{i}({{ "x": 1 }})
"#
        ));
    }
    let want: Vec<String> = places.iter().map(|(name, ..)| format!("{name} 55 56")).collect();
    assert_eq!(run(&source), want);
}

/// A record is shared with a union of records however the members type its fields: a write the record's
/// own field can hold lands in it, and one it cannot hold faults.
#[test]
fn test_a_record_is_shared_whatever_other_members_say_about_its_fields() {
    let head = r#"
import { print } from "std/io"
type User = { "name": String | Null }
type Wide = { "name": String, "age": Int32 }
type Named = { "name": String }
type Person = Wide
type Either = Wide | Null
val keep = <T>(t: T): T | User => t
val wd: Wide = { "name": "Al", "age": 1 }
"#;
    let shared = [
        "val f = (w: Wide | User): Null =>\n  if w is Wide then w[\"name\"] = \"Hu\"\nf(wd)",
        "val f = (w: Wide | User): Null =>\n  if w is Named then w[\"name\"] = \"Hu\"\nf(wd)",
        "val f = (w: Person | User): Null =>\n  if w is Named then w[\"name\"] = \"Hu\"\nf(wd)",
        "val u: Either | User = wd\nif u is Named then u[\"name\"] = \"Hu\"",
        "val u = keep(wd)\nif u is Named then u[\"name\"] = \"Hu\"",
        "val m: { String: Wide | User } = {}\nm[\"k\"] = wd\nval u = m[\"k\"]\nif u is Named then u[\"name\"] = \"Hu\"",
    ];
    for body in shared {
        let out = run(&format!("{head}{body}\nprint(wd)\n"));
        assert_eq!(out, [r#"{"name": "Hu", "age": 1}"#], "{body}");
    }
    let err = run_expecting_fault(&format!(
        "{head}val f = (w: Wide | User): Null =>\n  if w is User then w[\"name\"] = null\nf(wd)\n"
    ));
    assert!(err.contains("is not of the field's type"), "{err}");
}

/// Every way of putting `w` into a place typed `{U}` and then writing its `k` through it.
const WRITES_THROUGH_A_UNION: [(&str, &str); 11] = [
    ("top level", "val w: W = make()\nval u: {U} = w\nif u is P then u[\"k\"] = null\nprint(w[\"k\"])\n"),
    ("in a function", "val f = (w: W): Null =>\n  val u: {U} = w\n  if u is P then u[\"k\"] = null\n  print(w[\"k\"])\nf(make())\n"),
    ("match arm", "val w: W = make()\nval u: {U} = w\nmatch u\n  is P => u[\"k\"] = null\n  else => print(0)\nprint(w[\"k\"])\n"),
    ("alias", "val w: W = make()\nval u: {U} = w\nif u is P then\n  val v = u\n  v[\"k\"] = null\nprint(w[\"k\"])\n"),
    ("parameter", "val g = (u: {U}): Null =>\n  if u is P then u[\"k\"] = null\nval w: W = make()\ng(w)\nprint(w[\"k\"])\n"),
    ("list element", "val w: W = make()\nval xs: ({U})[] = [w]\nval u = xs[0]\nif u is P then u[\"k\"] = null\nprint(w[\"k\"])\n"),
    ("pushed element", "val w: W = make()\nval xs: ({U})[] = []\npush(xs, w)\nval u = xs[0]\nif u is P then u[\"k\"] = null\nprint(w[\"k\"])\n"),
    ("map value", "val w: W = make()\nval m: { String: {U} } = { \"k\": w }\nval u = m[\"k\"]\nif u is P then u[\"k\"] = null\nprint(w[\"k\"])\n"),
    ("map store", "val w: W = make()\nval m: { String: {U} } = {}\nm[\"k\"] = w\nval u = m[\"k\"]\nif u is P then u[\"k\"] = null\nprint(w[\"k\"])\n"),
    ("record field", "type B = { \"f\": {U} }\nval w: W = make()\nval b: B = { \"f\": w }\nval u = b[\"f\"]\nif u is P then u[\"k\"] = null\nprint(w[\"k\"])\n"),
    ("returned", "val same = (w: W): {U} => w\nval w: W = make()\nval u = same(w)\nif u is P then u[\"k\"] = null\nprint(w[\"k\"])\n"),
];

fn writing_through_a_union(w: &str, make: &str, union: &str, body: &str) -> String {
    format!(
        "import {{ print }} from \"std/io\"\nimport {{ push }} from \"std/array\"\ntype W = {w}\ntype P = {{ \"k\": String | Null }}\ntype Q = {{ \"n\": Int32 }}\nval make = (): W => {make}\n{}",
        body.replace("{U}", union)
    )
}

#[test]
fn test_a_record_with_extra_fields_is_shared_with_a_union() {
    for union in ["P | Q", "P | String", "P | Error"] {
        for (form, body) in WRITES_THROUGH_A_UNION {
            let source = writing_through_a_union(r#"{ "k": String | Null, "x": Int32 }"#, r#"{ "k": "a", "x": 1 }"#, union, body);
            assert_eq!(run(&source), ["null"], "{union}, {form}");
        }
    }
}

#[test]
fn test_a_record_field_holds_the_record_itself_whatever_the_union() {
    let out = run(r#"
import { print } from "std/io"
type P = { "k": String }
type U = P | { String: Int32 }
type Box = { "g": U }
val v: P = { "k": "a" }
val bx: Box = { "g": v }
val u = bx["g"]
if u is P then u["k"] = "b"
print(v)
print(bx)
"#);
    assert_eq!(out, [r#"{"k": "b"}"#, r#"{"g": {"k": "b"}}"#]);
}

#[test]
fn test_every_write_through_a_copy_made_for_a_union_is_refused() {
    for union in ["P | { String: String }"] {
        // A record field holds the record itself, so a write through it is not lost.
        for (form, body) in WRITES_THROUGH_A_UNION.into_iter().filter(|(form, _)| *form != "record field") {
            let err = run_expect_err(&writing_through_a_union(r#"{ "k": String }"#, r#"{ "k": "a" }"#, union, body));
            assert!(err.contains("cop"), "{union}, {form}: {err}");
            assert!(err.contains("would not reach") || err.contains("may not reach"), "{union}, {form}: {err}");
        }
    }
}

#[test]
fn test_a_record_stored_as_any_val_is_shared() {
    let places = [
        ("variable", "val a: AnyVal = p", "a"),
        ("literal field", "val a: AnyVal = { \"f\": p }", "a[\"f\"]"),
        ("nested literal", "val a: AnyVal = { \"f\": { \"g\": p } }", "a[\"f\"][\"g\"]"),
        ("map literal", "val a: { String: AnyVal } = { \"k\": p }", "a[\"k\"]"),
        ("map store", "val a: { String: AnyVal } = {}\n  a[\"k\"] = p", "a[\"k\"]"),
        ("integer map store", "val a: { Int32: AnyVal } = {}\n  a[1] = p", "a[1]"),
        ("list literal", "val a: AnyVal[] = [p]", "a[0]"),
        ("list of literals", "val a: AnyVal[] = [{ \"f\": p }]", "a[0][\"f\"]"),
        ("list store", "val a: AnyVal[] = [\"\"]\n  a[0] = p", "a[0]"),
        ("store through any", "val a: AnyVal = [\"\"]\n  a[0] = p", "a[0]"),
        ("pushed literal", "val a: AnyVal[] = []\n  push(a, { \"f\": p })", "a[0][\"f\"]"),
        ("argument literal", "val a = same({ \"f\": p })", "a[\"f\"]"),
    ];
    let mut source = String::from(
        "import { print } from \"std/io\"\nimport { push } from \"std/array\"\ntype R = { \"x\": Int32 }\nval same = (v: AnyVal): AnyVal => v\n",
    );
    for (i, (name, store, read)) in places.iter().enumerate() {
        source.push_str(&format!(
            r#"
val place{i} = (p: R): Null =>
  {store}
  val got = {read}
  got["x"] = 55
  val there = p["x"]
  p["x"] = 56
  print("{name} ${{there}} ${{{read}}}")
place{i}({{ "x": 1 }})
"#
        ));
    }
    let want: Vec<String> = places.iter().map(|(name, ..)| format!(r#"{name} 55 {{"x": 56}}"#)).collect();
    assert_eq!(run(&source), want);
}

#[test]
fn test_a_record_stored_as_any_val_keeps_its_fields() {
    let err = run_expecting_fault(
        r#"
type R = { "x": Int32 }
val p: R = { "x": 1 }
val m: { String: AnyVal } = {}
m["k"] = p
val got = m["k"]
got["y"] = 2
"#,
    );
    assert!(err.contains("cannot add the field `y` to a record"), "{err}");
}

#[test]
fn test_a_generic_is_test_for_a_map_checks_the_values() {
    let out = run(r#"
import { print } from "std/io"
type M = { String: Int32 }
type N = { Int32: Int32 }
val expr = <T>(v: AnyVal, d: T): Boolean => v is T
val arm = <T>(v: AnyVal, d: T): Boolean =>
  match v
    is T => return true
    else => return false
val words: { Int32: String } = { 1: "s" }
val bad: AnyVal = { "a": 1, "b": "x" }
val good: AnyVal = { "a": 1 }
val wrong: AnyVal = words
val d: M = { "z": 1 }
val n: N = { 1: 1 }
print("${bad is M} ${expr(bad, d)} ${arm(bad, d)}")
print("${good is M} ${expr(good, d)} ${arm(good, d)}")
print("${wrong is N} ${expr(wrong, n)} ${arm(wrong, n)}")
"#);
    assert_eq!(out, ["false false false", "true true true", "false false false"]);
}

// An element that had to be copied when a list was converted faults on every kind of write, so no
// write is lost.
#[test]
fn test_a_write_to_a_record_copied_from_a_list_narrowed_by_is_faults() {
    const PRELUDE: &str = r##"import { print } from "std/io"
import { push } from "std/array"
import { for } from "std/iter"
type In = { "n": Int32 }
type P = { "id": Int32, "s": String, "tags": Int32[], "in": In }
type Ps = P[]
type Grid = P[][]
val row = (): AnyVal => { "id": 1, "s": "a", "tags": [1], "in": { "n": 1 }, "x": true }
"##;
    let writes = [
        r#"l[0]["id"] = 5"#,
        "val p = l[0]\n  p[\"id\"] = 5",
        "val a: AnyVal = l[0]\n  a[\"id\"] = 5",
        "val p = l[0]\n  p[\"s\"] = \"${p[\"s\"]}b\"",
        "val p = l[0]\n  p[\"tags\"] = [...p[\"tags\"], 2]",
        r#"l[0]["in"]["n"] = 5"#,
        "val i = l[0][\"in\"]\n  i[\"n\"] = 5",
        r#"l.for(e => e["id"] = 5)"#,
    ];
    for write in writes {
        let src = format!(
            "{PRELUDE}val f = (l: Ps): Null =>\n  {write}\n  print(\"written\")\n  return null\nval v: AnyVal = [row()]\nif v is Ps then\n  f(v)\n"
        );
        let out = run_expect_err(&src);
        assert!(out.contains("this record was copied"), "{write}: {out}");
    }
    let src = format!(
        r##"{PRELUDE}val f = (g: Grid): Null =>
  g[0][0]["id"] = 5
  return null
val v: AnyVal = [[row()]]
if v is Grid then
  f(v)
"##
    );
    assert!(run_expect_err(&src).contains("this record was copied"));
}

// A copied record reads like any other, its spread is writable, shared containers stay shared, and
// records that did not have to be copied stay writable.
#[test]
fn test_a_record_copied_from_a_list_narrowed_by_is_reads_as_any_record() {
    let src = r##"import { print } from "std/io"
import { push } from "std/array"
import { toJson } from "std/json"
import { async, await } from "std/async"
type P = { "id": Int32, "tags": Int32[] }
type Ps = P[]
val f = (l: Ps): Null =>
  val p = l[0]
  print(p)
  print(p.toJson())
  print(p == { "id": 1, "tags": [1] })
  val c = { ...p }
  c["id"] = 9
  print(c)
  p["tags"].push(2)
  print(await(async(() =>
    p["id"] = 3
    return p["id"]
  )))
  return null
val v: AnyVal = [{ "id": 1, "tags": [1], "x": true }]
if v is Ps then
  f(v)
print(v)
val own: AnyVal = [{ "id": 1, "tags": [] }]
if own is Ps then
  own[0]["id"] = 4
print(own)
val decoded = Ps.fromJson(v)
if decoded is Ps then
  decoded[0]["id"] = 7
  print(decoded)
"##;
    let want = [
        r#"{"id": 1, "tags": [1]}"#,
        r#"{"id":1,"tags":[1]}"#,
        "true",
        r#"{"id": 9, "tags": [1]}"#,
        "3",
        r#"[{"id": 1, "tags": [1, 2], "x": true}]"#,
        r#"[{"id": 4, "tags": []}]"#,
        r#"[{"id": 7, "tags": [1, 2]}]"#,
    ];
    if let Some(out) = run_asan_case(src, false, false) {
        assert_eq!(out, want);
    }
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

const COMPUTED_KEY_RECORD: &str = r#"type In = { "x": Int32 }
type Ints = Int32[]
type Shape = { "kind": "sq", "s": Int32 } | { "kind": "ci", "r": Int32 }
type R = { "n": Int32, "f": Float64, "b": Boolean, "s": String, "a": Int32[], "in": In, "opt": Int32 | Null, "u": Int32 | String, "rs": In[], "m": { String: Int32 }, "sh": Shape, "g": (Int32) => Int32, "big": Int64, "maybe": In | Null, "t": [Int32, String] }
val dbl = (x: Int32): Int32 => x * 2
val keys: String[] = ["n", "f", "b", "s", "a", "in", "opt", "u", "rs", "m", "sh", "big", "maybe", "t", "nope"]
"#;

/// Every consumer of a computed-key read, over records of each kind of field, with a string key and
/// with an integer key, on a record and on a `R | Null` receiver.
#[test]
fn test_record_computed_key_read_consumers() {
    let types = [
    (r#"In"#, r#"{ "x": 1 }"#, r#"{ "x": 2 }"#, r#"{"x": 1}"#, r#"{"x": 2}"#),
    (r#"In | Null"#, r#"{ "x": 1 }"#, r#"null"#, r#"{"x": 1}"#, r#"null"#),
    (r#"Shape"#, r#"{ "kind": "ci", "r": 1 }"#, r#"{ "kind": "sq", "s": 2 }"#, r#"{"kind": "ci", "r": 1}"#, r#"{"kind": "sq", "s": 2}"#),
    (r#"Int32"#, r#"1"#, r#"2"#, r#"1"#, r#"2"#),
    (r#"String"#, r#""one""#, r#""two""#, r#"one"#, r#"two"#),
    (r#"In[]"#, r#"[{ "x": 1 }]"#, r#"[]"#, r#"[{"x": 1}]"#, r#"[]"#),
    (r#"In | String"#, r#"{ "x": 1 }"#, r#""two""#, r#"{"x": 1}"#, r#"two"#),
    ];
    for (ty, a, b, shown_a, shown_b) in types {
        let opt = if ty.contains("Null") { ty.to_string() } else { format!("{ty} | Null") };
        for (keys, key, fields, key0, key1) in [
            ("", "String", ["a", "b"], r#""a""#, r#""b""#),
            ("type K = 0 | 1", "K", ["0", "1"], "0", "1"),
        ] {
            let res = if key == "K" { ty.to_string() } else { opt.clone() };
            let record = if key == "K" { format!("{{ K: {ty} }}") } else { format!(r#"{{ "a": {ty}, "b": {ty} }}"#) };
            let [f0, f1] = fields;
            let out = run(&format!(
                r#"import {{ print }} from "std/io"
import {{ push }} from "std/array"
import {{ async, await }} from "std/async"
type In = {{ "x": Int32 }}
type Shape = {{ "kind": "sq", "s": Int32 }} | {{ "kind": "ci", "r": Int32 }}
{keys}
type R = {record}
type W = {{ "f": {res} }}
val s: R = {{ "{f0}": {a}, "{f1}": {b} }}
val k0: {key} = {key0}
val k1: {key} = {key1}
val show = (v: {res}): String => "${{v}}"
val returned = (k: {key}): {res} => s[k]
val captured = (): () => String =>
  val v = s[k0]
  return () => "${{v}}"
val narrowed = (r: R | Null): Null =>
  if r != null then print("${{r[k1]}}")
val optional = (r: R | Null): Null => print("${{r[k0]}}")
val top = s[k0]
print("${{top}}")
print("${{returned(k0)}}")
print(show(s[k1]))
print(captured()())
val xs: ({res})[] = [s[k0]]
xs.push(s[k1])
print("${{xs[0]}} ${{xs[1]}}")
val m: {{ String: {res} }} = {{}}
m["x"] = s[k0]
val w: W = {{ "f": s[k1] }}
print("${{m["x"]}} ${{w["f"]}}")
print("${{await(async(() => s[k0]))}}")
match s[k1]
  is Null => print("null")
  else => print("some")
narrowed(s)
optional(s)
optional(null)
"#
            ));
            let matched = if shown_b == "null" { "null" } else { "some" };
            let pair = format!("{shown_a} {shown_b}");
            let want = [shown_a, shown_a, shown_b, shown_a, &pair, &pair, shown_a, matched, shown_b, shown_a];
            let want: Vec<&str> = want.into_iter().chain((key == "String").then_some("null")).chain((key == "K").then_some("null")).collect();
            assert_eq!(out, want, "{ty} by {key}");
        }
    }
}

/// A computed-key read of a record yields every kind of field, a missing key is null, and a
/// container read this way is the record's own, not a copy.
#[test]
fn test_record_computed_key_read() {
    let out = run(&format!(r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ push }} from "std/array"
import {{ for, range }} from "std/iter"
{COMPUTED_KEY_RECORD}
val r: R = {{ "n": 1, "f": 2.5, "b": true, "s": "str", "a": [1, 2], "in": {{ "x": 3 }}, "opt": null, "u": "u", "rs": [{{ "x": 4 }}], "m": {{ "k": 1 }}, "sh": {{ "kind": "ci", "r": 2 }}, "g": dbl, "big": 5000000000, "maybe": {{ "x": 9 }}, "t": [1, "one"] }}
keys.for(k => print("${{r[k]}}"))
val nested: String = "in"
match r[nested]
  is In => r[nested]["x"] = 30
  else => print("no")
val maybe: String = "maybe"
val m = r[maybe]
match m
  is In => m["x"] = 90
  else => print("no")
val list: String = "a"
val a = r[list]
match a
  is Ints => a.push(3)
  else => print("no")
print("${{r["in"]["x"]}} ${{r["maybe"]}} ${{r["a"]}}")

type Days = {{ "0": Int32, "1": String }}
val days: Days = {{ "0": 10, "1": "one" }}
range(0, 3).for(i => print("${{days[i]}}"))
"#));
    assert_eq!(out, vec![
        "1", "2.5", "true", "str", "[1, 2]", r#"{"x": 3}"#, "null", "u", r#"[{"x": 4}]"#, r#"{"k": 1}"#,
        r#"{"kind": "ci", "r": 2}"#, "5000000000", r#"{"x": 9}"#, r#"[1, "one"]"#, "null",
        r#"30 {"x": 90} [1, 2, 3]"#, "10", "one", "null",
    ]);
}

/// Computed-key reads of heap fields leave nothing behind.
#[test]
fn test_record_computed_key_read_does_not_leak() {
    let prog = |n: u32| format!(r#"import {{ print }} from "std/io"
import {{ for, range }} from "std/iter"
{COMPUTED_KEY_RECORD}
var seen = 0
type K = 0 | 1
type Digits = {{ K: Int32 }}
val one: K = 1
val narrowed = (r: R | Null, k: String): Null =>
  if r != null then
    if r[k] != null then seen = seen + 1
val optional = (r: R | Null, k: String): Null =>
  if r[k] != null then seen = seen + 1
val digit = (r: Digits | Null): Null =>
  if r[one] != null then seen = seen + 1
range(0, {n}).for(i =>
  val r: R = {{ "n": i, "f": 2.5, "b": true, "s": "s${{i}}", "a": [i], "in": {{ "x": i }}, "opt": i, "u": "u${{i}}", "rs": [{{ "x": i }}], "m": {{ "k": i }}, "sh": {{ "kind": "ci", "r": i }}, "g": dbl, "big": 5000000000, "maybe": {{ "x": i }}, "t": [i, "t${{i}}"] }}
  keys.for(k =>
    val v = r[k]
    if v != null then seen = seen + 1)
  narrowed(r, "s")
  optional(r, "in")
  digit({{ "0": i, "1": i }}))
print(seen > 0)
"#);
    assert_no_per_call_leak(prog, "record_computed_key");
}

/// Writing through an `AnyVal` receiver, whatever it turns out to hold, neither leaks nor frees the
/// value written: a literal or a named value of each representation, into a record, a map, or
/// something with no fields.
#[test]
fn test_anyval_receiver_write_ownership() {
    let prog = |n: u32| format!(
        r#"import {{ print }} from "std/io"
import {{ for, range }} from "std/iter"
type In = {{ "x": Int32 }}
type Shape = {{ "kind": "sq", "s": Int32 }} | {{ "kind": "ci", "r": Int32 }}
type R = {{ "s": String, "l": Int32[], "in": In, "m": {{ String: Int32 }}, "sh": AnyVal }}
var last = ""
range(0, {n}).for(i =>
  val r: R = {{ "s": "a${{i}}", "l": [i], "in": {{ "x": i }}, "m": {{ "k": i }}, "sh": 0 }}
  val entries: {{ String: AnyVal }} = {{ "s": 0 }}
  val record: AnyVal = r
  val map: AnyVal = entries
  val none: AnyVal = "nothing"
  val text: String = "c${{i}}"
  val inner: In = {{ "x": i + 1 }}
  val shape: Shape = {{ "kind": "ci", "r": i }}
  record["s"] = "b${{i}}"
  record["s"] = text
  record["l"] = [i, i]
  record["in"] = {{ "x": i + 2 }}
  record["in"] = inner
  record["m"] = {{ "k": i + 1 }}
  record["sh"] = shape
  map["s"] = "b${{i}}"
  map["in"] = inner
  map["sh"] = shape
  none["s"] = text
  none["in"] = inner
  none["sh"] = shape
  none["l"] = [i]
  last = "${{record}} ${{map["sh"]}} ${{text}} ${{inner}} ${{shape}}")
print(last)
"#
    );
    let i = 2;
    assert_eq!(
        run(&prog(i + 1)),
        vec![r#"{"s": "c2", "l": [2, 2], "in": {"x": 3}, "m": {"k": 3}, "sh": {"kind": "ci", "r": 2}} {"kind": "ci", "r": 2} c2 {"x": 3} {"kind": "ci", "r": 2}"#]
    );
    assert_no_per_call_leak(prog, "anyval_receiver_write");
}

// Every place a record can flow into a union, as statements leaving the union value in `u`. `U`, `Box`
// and the helpers ending `_U` are declared per union; `v` is the record and `w` another of its type.
const PLACES_SHARING_OR_COPYING: [(&str, &str); 33] = [
    ("annotated val", "val u: U = v"),
    ("var", "var g: U = w\n  g = v\n  val u = g"),
    ("captured var", "var g: U = w\n  val put = (): Null => g = v\n  put()\n  val u = g"),
    ("module value returned", "val u = get_U()"),
    ("argument", "val id = (x: U): U => x\n  val u = id(v)"),
    ("returned parameter", "val ret = (p: V): U => p\n  val u = ret(v)"),
    ("returned branch", "val ret = (p: V, c: Boolean): U => if c then p else w\n  val u = ret(v, length([1]) == 1)"),
    ("if value", "val u: U = if length([1]) == 1 then v else w"),
    ("match value", "val u: U = match length([1])\n    is 1 => v\n    else => w"),
    ("or else", "val o: V | Null = if length([1]) == 1 then v else null\n  val u: U = o ?? w"),
    ("list literal", "val xs: U[] = [v]\n  val u = xs[0]"),
    ("list store", "val xs: U[] = [w]\n  xs[0] = v\n  val u = xs[0]"),
    ("push", "val xs: U[] = []\n  push(xs, v)\n  val u = xs[0]"),
    ("set", "val xs: U[] = [w]\n  set(xs, 0, v)\n  val u = xs[0]"),
    ("list spread", "val a: U[] = [v]\n  val xs: U[] = [...a]\n  val u = xs[0]"),
    ("tuple store", "val t: [U, Int32] = [w, 1]\n  t[0] = v\n  val u = t[0]"),
    ("map literal", "val m: { String: U } = { \"q\": v }\n  val u = m[\"q\"]"),
    ("computed key", "val m: { String: U } = { \"${1}\": v }\n  val u = m[\"1\"]"),
    ("map store", "val m: { String: U } = {}\n  m[\"q\"] = v\n  val u = m[\"q\"]"),
    ("integer map store", "val m: { Int32: U } = {}\n  m[1] = v\n  val u = m[1]"),
    ("map spread", "val a: { String: U } = { \"q\": v }\n  val m: { String: U } = { ...a }\n  val u = m[\"q\"]"),
    ("record field", "val bx: Box = { \"g\": v }\n  val u = bx[\"g\"]"),
    ("field store", "val bx: Box = { \"g\": w }\n  bx[\"g\"] = v\n  val u = bx[\"g\"]"),
    ("nested field", "val bx: { \"h\": Box } = { \"h\": { \"g\": v } }\n  val u = bx[\"h\"][\"g\"]"),
    ("field in list", "val xs: Box[] = [{ \"g\": v }]\n  val u = xs[0][\"g\"]"),
    ("record spread", "val a: Box = { \"g\": v }\n  val bx: Box = { ...a }\n  val u = bx[\"g\"]"),
    ("narrower spread", "val a = { \"g\": v }\n  val bx: Box = { ...a }\n  val u = bx[\"g\"]"),
    ("record parameter", "val get = (b: Box): U => b[\"g\"]\n  val u = get({ \"g\": v })"),
    ("record returned", "val mk = (p: V): Box => { \"g\": p }\n  val u = mk(v)[\"g\"]"),
    ("tuple literal", "val t: [U, Int32] = [v, 1]\n  val u = t[0]"),
    ("list of records spread", "val a = [v]\n  val xs: U[] = [...a]\n  val u = xs[0]"),
    ("lambda result", "val xs = map([v], p => { \"g\": p })\n  val u = xs[0][\"g\"]"),
    ("generic result", "val u: U = keep_U(v)"),
];

// The places where a union that has to copy the record does not: a field, or a value already of a type
// that holds it, keeps the record itself.
const UNIONS_OF_A_RECORD: [&str; 10] = [
    "P | Int32",
    "P | String | Null",
    "P | Int32[]",
    "P | Boolean",
    "P | Error",
    "P | { Int32: Int32 }",
    "P | { \"k\": Int32 }",
    "P | { \"k\": String, \"j\": Int32 }",
    "P | ((Int32) => Int32)",
    "P | { String: String }",
];

fn matrix_of_places(cases: &[(usize, &str, &str)], last: impl Fn(usize) -> String) -> String {
    let mut source = String::from(
        "import { print } from \"std/io\"\nimport { push, set, length } from \"std/array\"\nimport { map } from \"std/iter\"\n\
         type P = { \"k\": String }\ntype V = { \"k\": String }\n",
    );
    for (i, union) in UNIONS_OF_A_RECORD.iter().enumerate() {
        source += &format!(
            "type U{i} = {union}\ntype Box{i} = {{ \"g\": U{i} }}\nval held{i}: V = {{ \"k\": \"a\" }}\n\
             val get_U{i} = (): U{i} => held{i}\nval keep_U{i} = <T>(t: T): T | U{i} => t\n",
        );
    }
    for (n, (union, place, body)) in cases.iter().enumerate() {
        let body = body
            .replace("_U", &format!("_U{union}"))
            .replace("U[]", "%[]")
            .replace("[U,", "[%,")
            .replace(": U", ": %")
            .replace('%', &format!("U{union}"))
            .replace("Box", &format!("Box{union}"))
            .replace("val u", &format!("val u{n}"));
        // The module value the getter hands back stands in for `v` there.
        let v = if *place == "module value returned" { format!("held{union}") } else { "{ \"k\": \"a\" }".to_string() };
        source += &format!("val case{n} = (): Null =>\n  val v: V = {v}\n  val w: V = {{ \"k\": \"a\" }}\n  {body}\n{}", last(n));
        source += &format!("case{n}()\n");
    }
    source
}

#[test]
fn test_a_union_shares_a_record_in_every_place_it_flows() {
    let cases: Vec<(usize, &str, &str)> = (0..UNIONS_OF_A_RECORD.len())
        .flat_map(|union| PLACES_SHARING_OR_COPYING.iter().map(move |(place, body)| (union, *place, *body)))
        .collect();
    let program = matrix_of_places(&cases, |n| {
        format!("  v[\"k\"] = \"zz\"\n  val seen = if u{n} is P then u{n}[\"k\"] else \"not P\"\n  print(\"{n} ${{seen}}\")\n")
    });
    let out = run(&program);
    assert_eq!(out.len(), cases.len());
    for (n, (union, place, _)) in cases.iter().enumerate() {
        assert_eq!(out[n], format!("{n} zz"), "{}, {place}", UNIONS_OF_A_RECORD[*union]);
    }
}

/// A record read in place is still the record it was bound to after its list slot is written (#1212).
#[test]
fn test_a_record_read_from_a_list_survives_writes_to_its_slot() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { some, every, find, range, map, for, reduce, filter, while } from "std/iter"
import { set, push, sort, reverse, length, sortBy } from "std/array"
import { async, await } from "std/async"

type In = { "n": Int32 }
type R = { "id": Int32, "name": String, "inner": In }
val mk = (i: Int32): R => { "id": i, "name": "n${i}", "inner": { "n": i * 10 } }
val fresh = (): R[] => [mk(1), mk(2), mk(3)]
val show = (label: String, p: R): Null => print("${label} ${p["id"]} ${p["name"]} ${p["inner"]["n"]}")

val bySet = (xs: R[]) =>
  val p = xs[0]
  set(xs, 0, mk(100))
  show("set", p)

val byIndex = (xs: R[]) =>
  val p = xs[0]
  xs[0] = mk(100)
  print("index ${p["id"]} ${p["name"]}")

val byPush = (xs: R[]) =>
  val p = xs[0]
  range(0, 200).for(i => push(xs, mk(i)))
  xs[0] = mk(100)
  print("push ${p["id"]} ${p["name"]}")

val bySort = (xs: R[]) =>
  val p = xs[0]
  sort(xs, (a, b) => b["id"] - a["id"])
  print("sort ${p["id"]} ${p["name"]}")

val byReverse = (xs: R[]) =>
  val p = xs[0]
  val r = reverse(xs)
  set(xs, 0, r[0])
  print("reverse ${p["id"]} ${p["name"]}")

val bySwap = (xs: R[]) =>
  val a = xs[0]
  val b = xs[1]
  set(xs, 0, b)
  set(xs, 1, a)
  print("swap ${a["id"]} ${b["id"]} ${xs[0]["id"]} ${xs[1]["id"]}")

type Box = { "list": R[] }
val byField = (xs: R[]) =>
  val box: Box = { "list": xs }
  val p = xs[0]
  set(box["list"], 0, mk(100))
  print("field ${p["id"]} ${p["name"]}")

val byParam = (xs: R[], ys: R[]) =>
  val p = xs[0]
  set(ys, 0, mk(100))
  print("param ${p["id"]} ${p["name"]}")

val byCapture = (xs: R[]) =>
  val write = () => set(xs, 0, mk(100))
  val p = xs[0]
  write()
  print("capture ${p["id"]} ${p["name"]}")

val overwrite = (ys: R[]) => set(ys, 0, mk(100))

val byCall = (xs: R[]) =>
  val p = xs[0]
  overwrite(xs)
  print("call ${p["id"]} ${p["name"]}")

val byAnyVal = (xs: R[]) =>
  val any: AnyVal = xs
  val p = xs[0]
  push(any, mk(5))
  xs[0] = mk(100)
  print("anyval ${p["id"]} ${p["name"]}")

val byVar = (): Null =>
  var xs = fresh()
  val p = xs[0]
  xs = [mk(100)]
  print("var ${p["id"]} ${p["name"]} ${xs[0]["id"]}")

val byLocal = (): Null =>
  val xs = [mk(1), mk(2)]
  val p = xs[0]
  set(xs, 0, mk(100))
  print("local ${p["id"]} ${p["name"]}")

val returned = (xs: R[]): R =>
  val p = xs[0]
  val id = p["id"]
  set(xs, 0, mk(100))
  print("returned-id ${id}")
  return p

val captured = (xs: R[]) =>
  val p = xs[0]
  set(xs, 0, mk(100))
  val get = () => p["id"]
  print("closure ${get()} ${p["name"]}")

val storedBefore = (xs: R[]) =>
  val p = xs[0]
  val get = () => p["id"]
  set(xs, 0, mk(100))
  print("closure-before ${get()}")

val identity = (xs: R[]) =>
  val p = xs[0]
  p["id"] = 5
  print("identity ${xs[0]["id"]}")
  val q = xs[1]
  set(xs, 1, mk(100))
  q["id"] = 7
  print("identity-old ${q["id"]} ${xs[1]["id"]}")
  val r = xs[2]
  xs[2]["id"] = 9
  print("identity-slot ${r["id"]}")

val branches = (xs: R[], c: Boolean) =>
  val p = xs[0]
  if c then set(xs, 0, mk(100))
  print("branch ${p["id"]} ${p["name"]}")

val loopWrite = (xs: R[]) =>
  val p = xs[0]
  range(0, 3).for(i =>
    print("loop ${p["id"]}")
    set(xs, 0, mk(100 + i))
  )

val whileLoop = (xs: R[]) =>
  var i = 0
  while(() =>
    if i >= 2 then return false
    val p = xs[i]
    set(xs, i, mk(100))
    print("while ${p["id"]} ${p["name"]}")
    i = i + 1
    return true
  )

val nested = (xs: R[]) =>
  val q = xs[0]["inner"]
  set(xs, 0, mk(100))
  print("nested ${q["n"]}")

val lists = (xss: R[][]) =>
  val p = xss[0][0]
  set(xss, 0, [mk(100)])
  print("rows ${p["id"]} ${p["name"]}")

val cbFor = (xs: R[]) => xs.for(p =>
  set(xs, 0, mk(100))
  print("for ${p["id"]} ${p["name"]}")
)
val cbMap = (xs: R[]) => print(toString(xs.map(p =>
  set(xs, 0, mk(100))
  return p["id"]
)))
val cbSome = (xs: R[]) => print(toString(xs.some(p =>
  set(xs, 0, mk(100))
  return p["id"] == 1
)))
val cbEvery = (xs: R[]) => print(toString(xs.every(p =>
  set(xs, 0, mk(100))
  return p["id"] != 100
)))
val cbReduce = (xs: R[]) => print(toString(xs.reduce(0, (a, p) =>
  set(xs, 0, mk(100))
  return a + p["id"]
)))
val cbNested = (xs: R[]) => xs.for(p =>
  range(0, 2).for(i =>
    print("nest ${p["id"]}")
    set(xs, 0, mk(100 + i))
  )
)
val cbChain = (xs: R[]) => print(toString(xs.filter(p => p["id"] < 3).map(p =>
  set(xs, 0, mk(100))
  return p["id"]
)))
val cbPushOther = (xs: R[]) =>
  val out: Int32[] = []
  xs.for(p => push(out, p["id"]))
  print(toString(out))
val viaThread = (xs: R[]) =>
  val p = xs[0]
  val t = async(() => 1)
  val n = await(t)
  set(xs, 0, mk(100))
  print("await ${p["id"]} ${p["name"]}")

bySet(fresh())
byIndex(fresh())
byPush(fresh())
bySort(fresh())
byReverse(fresh())
bySwap(fresh())
byField(fresh())
val same = fresh()
byParam(same, same)
byCapture(fresh())
byCall(fresh())
byAnyVal(fresh())
byVar()
byLocal()
show("returned", returned(fresh()))
captured(fresh())
storedBefore(fresh())
identity(fresh())
branches(fresh(), true)
loopWrite(fresh())
whileLoop(fresh())
nested(fresh())
lists([fresh()])
cbFor(fresh())
cbMap(fresh())
cbSome(fresh())
cbEvery(fresh())
cbReduce(fresh())
cbNested(fresh())
cbChain(fresh())
cbPushOther(fresh())
viaThread(fresh())
"#;
    let want = [
        r#"set 1 n1 10"#,
        r#"index 1 n1"#,
        r#"push 1 n1"#,
        r#"sort 1 n1"#,
        r#"reverse 1 n1"#,
        r#"swap 1 2 2 1"#,
        r#"field 1 n1"#,
        r#"param 1 n1"#,
        r#"capture 1 n1"#,
        r#"call 1 n1"#,
        r#"anyval 1 n1"#,
        r#"var 1 n1 100"#,
        r#"local 1 n1"#,
        r#"returned-id 1"#,
        r#"returned 1 n1 10"#,
        r#"closure 1 n1"#,
        r#"closure-before 1"#,
        r#"identity 5"#,
        r#"identity-old 7 100"#,
        r#"identity-slot 9"#,
        r#"branch 1 n1"#,
        r#"loop 1"#,
        r#"loop 1"#,
        r#"loop 1"#,
        r#"while 1 n1"#,
        r#"while 2 n2"#,
        r#"nested 10"#,
        r#"rows 1 n1"#,
        r#"for 1 n1"#,
        r#"for 2 n2"#,
        r#"for 3 n3"#,
        r#"[1, 2, 3]"#,
        r#"true"#,
        r#"true"#,
        r#"6"#,
        r#"nest 1"#,
        r#"nest 1"#,
        r#"nest 2"#,
        r#"nest 2"#,
        r#"nest 3"#,
        r#"nest 3"#,
        r#"[1, 2]"#,
        r#"[1, 2, 3]"#,
        r#"await 1 n1"#,
    ];
    assert_eq!(run_rc_strict(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_a_record_read_is_in_place_until_its_list_is_written() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, for } from "std/iter"
import { push, set } from "std/array"
type R = { "id": Int32 }
val ids = (xs: R[], out: Int32[]): Null => xs.for(p => push(out, p["id"]))
val bump = (xs: R[], out: Int32[]): Null =>
  val p = xs[0]
  val id = p["id"]
  set(out, 0, id + p["id"])
val rows: R[] = range(0, 10).map(i => { "id": i })
val out: Int32[] = [0]
bump(rows, out)
ids(rows, out)
print(toString(out))
"#,
    );
    for name in ["@ids(", "@bump("] {
        let body: Vec<&str> = ir
            .lines()
            .skip_while(|l| !(l.starts_with("define") && l.contains(name)))
            .take_while(|l| *l != "}")
            .collect();
        assert!(!body.is_empty(), "{name} was not found:\n{ir}");
        assert!(!body.iter().any(|l| l.contains("@lin_sealed_alloc")), "{name} copies the record:\n{}", body.join("\n"));
    }
}

const SPREAD_OF_RECORDS: &str = r#"
import { print } from "std/io"
import { range, reduce, map } from "std/iter"
import { keys } from "std/object"
import { push } from "std/array"
type N = { "k": Int32 }
type P = { "x": Int32, "name": String, "tags": String[], "n": N, "o": Int32 | Null }
type Q = { "x": Int32, "extra": String }
val mk = (i: Int32): P => { "x": i, "name": "p${i}", "tags": ["t${i}"], "n": { "k": i }, "o": null }
val poke = (w: P): Int32 =>
  w["name"] = "poked"
  w["x"] = 99
  return 7
val after = (w: P): P => { ...w, "x": poke(w) }
val before = (w: P): P => { "x": poke(w), ...w }
val p = mk(1)
print("${after(p)} ${p["name"]}")
print("${before(mk(2))}")
val p3 = mk(3)
val c = { ...p3, "o": 5 }
p3["n"]["k"] = 30
push(p3["tags"], "more")
print("${c}")
val n: N = { "k": 4 }
val d = { ...p3, "n": n }
n["k"] = 40
print("${d["n"]["k"]}")
val q: Q = { "x": 8, "extra": "q" }
print("${{ ...q, ...mk(6) }}")
print("${keys({ "zz": 1, ...q, "aa": 2 })}")
var v: P = mk(7)
val i = { ...v, "x": (v = mk(8))["x"] }
print("${i["name"]} ${i["x"]} ${v["name"]}")
val acc = range(0, 200).reduce(mk(0), (acc, r) => { ...acc, "x": acc["x"] + r, "name": "n${r}" })
print("${acc["x"]} ${acc["name"]}")
val named = range(0, 50).map(k => mk(k)).map(w => { ...w, "name": "${w["name"]}!" })
print("${named[49]["name"]}")
"#;

#[test]
fn test_a_spread_of_records_reads_each_field_where_the_spread_is_written() {
    let expected = [
        r#"{"x": 7, "name": "p1", "tags": ["t1"], "n": {"k": 1}, "o": null} poked"#,
        r#"{"x": 99, "name": "poked", "tags": ["t2"], "n": {"k": 2}, "o": null}"#,
        r#"{"x": 3, "name": "p3", "tags": ["t3", "more"], "n": {"k": 30}, "o": 5}"#,
        "40",
        r#"{"x": 6, "extra": "q", "name": "p6", "tags": ["t6"], "n": {"k": 6}, "o": null}"#,
        r#"["zz", "x", "extra", "aa"]"#,
        "p7 8 p8",
        "19900 n199",
        "p49!",
    ];
    assert_eq!(run(SPREAD_OF_RECORDS), expected);
    if let Some(out) = run_asan_case(SPREAD_OF_RECORDS, true, true) {
        assert_eq!(out, expected);
    }
}

/// The record a spread builds is written field by field, not merged through a map.
#[test]
fn test_a_spread_of_records_builds_the_record_without_a_map() {
    let ir = build_ir(
        r#"
import { print } from "std/io"
import { map } from "std/iter"
type P = { "x": Int32, "name": String }
val named = (p: P): P => { ...p, "x": p["x"] + 1 }
val moved = (ps: P[]): P[] => ps.map(w => { ...w, "name": "m" })
val q = { ...named({ "x": 1, "name": "a" }), "extra": 2 }
print("${moved([named(q)])[0]["x"]} ${q["extra"]}")
"#,
    );
    assert!(!ir.contains("call void @lin_map_merge"), "a spread of records went through a map");
    // Overriding a nullable field, with a value, null or the recursive record itself.
    let ir = build_ir(
        r#"
import { print } from "std/io"
type P = { "x": Int32, "o": Int32 | Null, "next": P | Null }
val set = (p: P): P => { ...p, "o": 5 }
val clear = (p: P): P => { ...p, "o": null }
val link = (p: P, q: P): P => { ...p, "next": q }
val p: P = { "x": 1, "o": null, "next": null }
print("${set(p)} ${clear(set(p))} ${link(p, p)}")
"#,
    );
    assert!(!ir.contains("call void @lin_map_merge"), "a nullable override went through a map");
    // A reducer that adds a key to a map still takes the old map over instead of copying it.
    let ir = build_ir(
        r#"
import { print } from "std/io"
import { reduce } from "std/iter"
val words = ["a", "b", "a"].reduce({}, (m: { String: Int32 }, k) => { ...m, [k]: (m[k] ?? 0) + 1 })
print("${words}")
"#,
    );
    assert!(ir.contains("@lin_map_take"), "a map accumulator is no longer grown in place");
}

// #1204: a record given to a literal beside a spread, or under a computed key, is the same record.
#[test]
fn test_a_record_given_beside_a_spread_is_shared() {
    let src = r##"import { print } from "std/io"
type V = { "k": Int32 }
type U = { "u": String }
type W = { "x": Int32, "g": V }
type Wu = { "x": Int32, "g": V | U }
type Wn = { "x": Int32, "g": V | Null }
type Wa = { "x": Int32, "g": AnyVal }
type Wl = { "x": Int32, "g": V[] }
type M = { String: V }
val a: W = { "x": 1, "g": { "k": 1 } }
val typed = (v: V): Null =>
  val s: W = { ...a, "g": v }
  v["k"] = 9
  print(s)
  s["g"]["k"] = 10
  print(v)
typed({ "k": 2 })
val inferred = (p: W, v: V): Null =>
  val s = { ...p, "g": v }
  v["k"] = 9
  print(s)
  s["g"]["k"] = 10
  print(v)
inferred(a, { "k": 2 })
val union = (p: Wu, v: V): Null =>
  val s: Wu = { ...p, "g": v }
  v["k"] = 9
  print(s)
  val g = s["g"]
  if g has { "k" } then g["k"] = 10
  print(v)
union({ "x": 1, "g": { "u": "a" } }, { "k": 2 })
val nullable = (p: Wn, v: V): Null =>
  val s: Wn = { ...p, "g": v }
  v["k"] = 9
  print(s)
  val g = s["g"]
  if g != null then g["k"] = 10
  print(v)
nullable({ "x": 1, "g": null }, { "k": 2 })
val any = (p: Wa, v: V): Null =>
  val s: Wa = { ...p, "g": v }
  v["k"] = 9
  print(s)
  s["g"]["k"] = 10
  print(v)
any({ "x": 1, "g": 1 }, { "k": 2 })
val list = (p: Wl, v: V, l: V[]): Null =>
  val s: Wl = { ...p, "g": l }
  v["k"] = 9
  print(s)
  s["g"][0]["k"] = 10
  print(v)
  val s2: Wl = { ...p, "g": [v] }
  v["k"] = 11
  print(s2)
val lv: V = { "k": 2 }
list({ "x": 1, "g": [] }, lv, [lv])
val mapf = (m: M, v: V): Null =>
  val s: M = { ...m, "g": v }
  val key = "c"
  val t: M = { ...m, [key]: v }
  v["k"] = 9
  print(s)
  print(t)
mapf({ "a": { "k": 1 } }, { "k": 2 })
val acc = (v: V): Null =>
  var m: M = {}
  m = { ...m, "g": v }
  m = { ...m, ["c"]: v }
  var w: W = { "x": 1, "g": { "k": 0 } }
  w = { ...w, "g": v }
  v["k"] = 9
  print(m)
  print(w)
acc({ "k": 2 })
val top: V = { "k": 2 }
val ts: W = { ...a, "g": top }
val tn = { ...a, "g": { ...a, "g": top } }
top["k"] = 9
print(ts)
print(tn)
"##;
    let want = [
        r#"{"x": 1, "g": {"k": 9}}"#,
        r#"{"k": 10}"#,
        r#"{"x": 1, "g": {"k": 9}}"#,
        r#"{"k": 10}"#,
        r#"{"x": 1, "g": {"k": 9}}"#,
        r#"{"k": 10}"#,
        r#"{"x": 1, "g": {"k": 9}}"#,
        r#"{"k": 10}"#,
        r#"{"x": 1, "g": {"k": 9}}"#,
        r#"{"k": 10}"#,
        r#"{"x": 1, "g": [{"k": 9}]}"#,
        r#"{"k": 10}"#,
        r#"{"x": 1, "g": [{"k": 11}]}"#,
        r#"{"a": {"k": 1}, "g": {"k": 9}}"#,
        r#"{"a": {"k": 1}, "c": {"k": 9}}"#,
        r#"{"g": {"k": 9}, "c": {"k": 9}}"#,
        r#"{"x": 1, "g": {"k": 9}}"#,
        r#"{"x": 1, "g": {"k": 9}}"#,
        r#"{"x": 1, "g": {"x": 1, "g": {"k": 9}}}"#,
    ];
    if let Some(out) = run_asan_case(src, false, false) {
        assert_eq!(out, want);
    }
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_a_record_given_beside_a_spread_is_counted() {
    let src = r##"import { print } from "std/io"
import { for, range } from "std/iter"
import { push } from "std/array"
type V = { "k": Int32, "n": String }
type W = { "x": Int32, "g": V }
type Wv = { "k": Int32, "n": String, "extra": Int32 }
val mk = (i: Int32): V => { "k": i, "n": "s${i}" }
val a: W = { "x": 1, "g": mk(1) }
val show = (w: W): Null => print(w)
val build = (p: W, v: V): W => { ...p, "g": v }
val v = mk(2)
val anyv: AnyVal = { ...a, "g": v }
val opt: W | Null = { ...a, "g": v }
val r = build(a, v)
show({ ...a, "g": v })
v["k"] = 9
print(anyv)
print(opt)
print(r)
anyv["g"]["k"] = 10
print(v)
val wide: Wv = { "k": 3, "n": "w", "extra": 5 }
val pw: W = { "x": 1, "g": wide }
val sw: W = { ...a, "g": wide }
wide["k"] = 4
print(pw)
print(sw)
val loop = (n: Int32): Int32 =>
  var acc: W = { "x": 0, "g": mk(0) }
  var keep: W[] = []
  range(0, n).for(i =>
    val e = mk(i)
    acc = { ...acc, "g": e }
    keep.push({ ...acc, "x": i })
    e["k"] = e["k"] + 100
  )
  print(keep)
  return acc["g"]["k"]
print(loop(3))
"##;
    let want = [
        r#"{"x": 1, "g": {"k": 2, "n": "s2"}}"#,
        r#"{"x": 1, "g": {"k": 9, "n": "s2"}}"#,
        r#"{"x": 1, "g": {"k": 9, "n": "s2"}}"#,
        r#"{"x": 1, "g": {"k": 9, "n": "s2"}}"#,
        r#"{"k": 10, "n": "s2"}"#,
        r#"{"x": 1, "g": {"k": 3, "n": "w"}}"#,
        r#"{"x": 1, "g": {"k": 3, "n": "w"}}"#,
        r#"[{"x": 0, "g": {"k": 100, "n": "s0"}}, {"x": 1, "g": {"k": 101, "n": "s1"}}, {"x": 2, "g": {"k": 102, "n": "s2"}}]"#,
        r#"102"#,
    ];
    if let Some(out) = run_asan_case(src, false, false) {
        assert_eq!(out, want);
    }
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_readers_of_a_generic_wrapper_holding_a_record() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { keys, values, entries } from "std/object"
import { for, map } from "std/iter"
import { push } from "std/array"
import { async, await } from "std/async"
type P = { "x": Int32, "name": String }
type N = { "x": Int32 }
val wrap = <T>(x: T): { "v": T } => { "v": x }
val get = <T>(w: { "v": T }): T => w["v"]
val narrow = (w: { "v": N }): Null =>
  val n = w["v"]
  print(n)
  n["x"] = n["x"] + 1
val open = (w: AnyVal): Null =>
  print(w)
  if w has { "v" } then print(w["v"])
val g = (): Null =>
  val a: P = { "x": 1, "name": "p" }
  val w = wrap(a)
  narrow(w)
  open(w)
  print(get(w))
  print(w == { "v": a })
  print(toString(w))
  print(w.keys())
  print(w.values())
  print(w.entries())
  match w
    has { "v": { "x": x } } => print(x)
    else => print("no")
  val ww = wrap(wrap(a))
  ww["v"]["v"]["x"] = 50
  print(a)
  print(ww)
  val l: { "v": P }[] = []
  l.push(w)
  l[0]["v"]["x"] = 60
  print(a)
  val j: AnyVal = w
  if j has { "v": { "name": "p" } } then print("has")
  print(await(async(() => wrap(a))))
  var acc = wrap(a)
  for([1, 2, 3], i => acc = wrap({ "x": i, "name": "i" }))
  print(acc)
  val v2: P = w["v"]
  v2["name"] = "q"
  print(a)
  val r = { "v": a }
  print(r)
  a["x"] = 8
  print(r)
g()
val top: P = { "x": 1, "name": "t" }
val tw = wrap(top)
top["x"] = 3
print(tw)
val nul = (a: P | Null): Null =>
  val w = wrap(a)
  if a != null then a["x"] = 2
  print(w)
nul({ "x": 1, "name": "n" })
nul(null)
"##;
    let want = [
        r#"{"x": 1}"#,
        r#"{"v": {"x": 1, "name": "p"}}"#,
        r#"{"x": 1, "name": "p"}"#,
        r#"{"x": 1, "name": "p"}"#,
        r#"true"#,
        r#"{"v": {"x": 1, "name": "p"}}"#,
        r#"["v"]"#,
        r#"[{"x": 1, "name": "p"}]"#,
        r#"[["v", {"x": 1, "name": "p"}]]"#,
        r#"1"#,
        r#"{"x": 50, "name": "p"}"#,
        r#"{"v": {"v": {"x": 50, "name": "p"}}}"#,
        r#"{"x": 60, "name": "p"}"#,
        r#"has"#,
        r#"{"v": {"x": 60, "name": "p"}}"#,
        r#"{"v": {"x": 3, "name": "i"}}"#,
        r#"{"x": 60, "name": "q"}"#,
        r#"{"v": {"x": 60, "name": "q"}}"#,
        r#"{"v": {"x": 8, "name": "q"}}"#,
        r#"{"v": {"x": 3, "name": "t"}}"#,
        r#"{"v": {"x": 2, "name": "n"}}"#,
        r#"{"v": null}"#,
    ];
    if let Some(out) = run_asan_case(src, false, false) {
        assert_eq!(out, want);
    }
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

/// Order of evaluation, sharing, field types and sources of each kind, for literals that spread.
const SPREAD_KINDS: &str = r#"
import { print } from "std/io"
import { range, reduce, map, for } from "std/iter"
import { push } from "std/array"
import { async, await } from "std/async"
type N = { "k": Int32 }
type A = { "x": Int32, "n": N, "l": Int32[], "m": { String: Int32 }, "f": (Int32) => Int32 }
type H = { "h": Int32 }
val f = () =>
  print("f")
  return { "a": 1, "b": 2 }
val g = () =>
  print("g")
  return 10
val h = () =>
  print("h")
  return { "b": 20, "c": 30 }
print("${{ ...f(), "x": g(), ...h() }}")
print("${{ "b": g(), ...h() }}")
print("${{ ...h(), "b": g(), "b": g() + 1 }}")
val mk = (i: Int32): A => { "x": i, "n": { "k": i }, "l": [i], "m": { "a": i }, "f": (z: Int32) => z + i }
val src = mk(1)
val c = { ...src, "x": 2 }
c["n"]["k"] = 100
push(c["l"], 100)
c["m"]["a"] = 100
c["x"] = 3
print("${src["x"]} ${src["n"]} ${src["l"]} ${src["m"]} ${c["f"](1)} ${c["f"] == src["f"]} ${c["n"] == src["n"]}")
var p: A = mk(0)
range(0, 1000).for(i => p = { ...p, "x": p["x"] + 1 })
print("${p["x"]} ${p["l"]}")
type U = { "u": Int32 | String, "o": Int32 | Null, "w": Int64, "r": N | Null, "j": AnyVal, "uv": N | H, "fl": Float64 }
val base: U = { "u": 1, "o": null, "w": 1, "r": null, "j": 1, "uv": { "h": 1 }, "fl": 1.0 }
val n: N = { "k": 7 }
val over = (b: U, rec: N): U => { ...b, "u": "s", "o": 5, "w": 3000000000, "r": rec, "j": rec, "uv": rec, "fl": 2.0 }
val o = over(base, n)
n["k"] = 8
print("${o}")
print("${base}")
val o2: U = { ...o, "o": null, "r": null, "u": 2 }
print("${o2}")
val keep: U = { ...o, "w": 4000000000 }
n["k"] = 9
print("${keep} ${o}")
type Wide = { "x": Int32, "extra": N }
val w: Wide = { "x": 5, "extra": { "k": 5 } }
type Narrow = { "x": Int32 }
val nar: Narrow = { ...w, "x": 6 }
print("${nar}")
val both = { ...w, ...n }
w["extra"]["k"] = 55
print("${both}")
val un = (s: A | Wide) => { ...s, "x": 9 }
print("${un(w)}")
val fromMap: { String: Int32 } = { "x": 1 }
print("${{ ...fromMap, "y": 2 }}")
val any: AnyVal = { "x": 1, "z": 2 }
print("${{ ...any, "x": 3 }} ${{ ...w, ...any }}")
type Tree = { "l": Tree | Null, "v": Int32 }
val leaf: Tree = { "l": null, "v": 1 }
val t: Tree = { ...leaf, "l": leaf }
val t2 = range(0, 100).reduce(t, (acc, i) => { ...acc, "v": i })
val t3: Tree = { ...t2, "l": t2 }
leaf["v"] = 42
print("${t3}")
val gen = <T>(v: T) => { ...v, "added": 1 }
print("${gen(w)} ${gen(n)}")
val wrap = <T>(v: T): { "v": T } => { ...{ "v": v } }
val gw = wrap(n)
n["k"] = 10
print("${gw}")
val threaded = (v: Wide) =>
  val spread = { ...v, "x": 71 }
  val bg = async(() => { ...spread, "x": 70 })
  val bg2 = async(() => spread["x"] + spread["extra"]["k"])
  print("${await(bg)} ${await(bg2)}")
  return { ...await(bg), "x": 72 }
print("${threaded(w)}")
val acc = range(0, 100).reduce({ "a": 0 }, (acc, i) => { ...acc, "a": acc["a"] + i })
print("${acc}")
val words = ["a", "b", "a"].reduce({}, (m: { String: Int32 }, k) => { ...m, [k]: (m[k] ?? 0) + 1 })
print("${words}")
"#;

#[test]
fn test_a_spread_literal_keeps_order_sharing_and_field_types() {
    let expected = [
        r#"f"#,
        r#"g"#,
        r#"h"#,
        r#"{"a": 1, "b": 20, "x": 10, "c": 30}"#,
        r#"g"#,
        r#"h"#,
        r#"{"b": 20, "c": 30}"#,
        r#"h"#,
        r#"g"#,
        r#"g"#,
        r#"{"b": 11, "c": 30}"#,
        r#"1 {"k": 100} [1, 100] {"a": 100} 2 true true"#,
        r#"1000 [0]"#,
        r#"{"u": "s", "o": 5, "w": 3000000000, "r": {"k": 8}, "j": {"k": 8}, "uv": {"k": 8}, "fl": 2.0}"#,
        r#"{"u": 1, "o": null, "w": 1, "r": null, "j": 1, "uv": {"h": 1}, "fl": 1.0}"#,
        r#"{"u": 2, "o": null, "w": 3000000000, "r": null, "j": {"k": 8}, "uv": {"k": 8}, "fl": 2.0}"#,
        r#"{"u": "s", "o": 5, "w": 4000000000, "r": {"k": 9}, "j": {"k": 9}, "uv": {"k": 9}, "fl": 2.0} {"u": "s", "o": 5, "w": 3000000000, "r": {"k": 9}, "j": {"k": 9}, "uv": {"k": 9}, "fl": 2.0}"#,
        r#"{"x": 6}"#,
        r#"{"x": 5, "extra": {"k": 55}, "k": 9}"#,
        r#"{"x": 9, "extra": {"k": 55}}"#,
        r#"{"x": 1, "y": 2}"#,
        r#"{"x": 3, "z": 2} {"x": 1, "extra": {"k": 55}, "z": 2}"#,
        r#"{"l": {"l": {"l": null, "v": 42}, "v": 99}, "v": 99}"#,
        r#"{"x": 5, "extra": {"k": 55}, "added": 1} {"k": 9, "added": 1}"#,
        r#"{"v": {"k": 10}}"#,
        r#"{"x": 70, "extra": {"k": 55}} 126"#,
        r#"{"x": 72, "extra": {"k": 55}}"#,
        r#"{"a": 4950}"#,
        r#"{"a": 2, "b": 1}"#,
    ];
    assert_eq!(run(SPREAD_KINDS), expected);
    // Under AddressSanitizer with leak detection and the exact ownership verifier.
    if let Some(out) = run_asan_case(SPREAD_KINDS, true, true) {
        assert_eq!(out, expected);
    }
}

/// Spread literals whose record is converted to another layout, or holds a recursive record.
const SPREAD_CONVERTED: &str = r#"
import { print } from "std/io"
import { map } from "std/iter"
type V = { "k": Int32 }
type G = { "g": V, "x": Int32 }
type Box = { "g": V | { String: String }, "x": Int32 }
type Bn = { "g": V | Null, "x": Int32 }
type Ba = { "g": AnyVal, "x": Int32 }
val show = (l: String, b: AnyVal, v: V) => print("${l} ${b} ${v}")
val a: G = { "g": { "k": 0 }, "x": 1 }
val v1: V = { "k": 1 }
val xs: Box[] = [v1].map(p => { ...a, "g": p })
v1["k"] = 100
show("lambda box", xs, v1)
val v2: V = { "k": 2 }
val ys = [v2].map((p: V): Box => { ...a, "g": p })
v2["k"] = 200
show("lambda ret box", ys, v2)
val v3: V = { "k": 3 }
val zs = [v3].map((p: V): Bn => { ...a, "g": p })
v3["k"] = 300
show("lambda ret null", zs, v3)
val v4: V = { "k": 4 }
val ws = [v4].map((p: V): Ba => { ...a, "g": p })
v4["k"] = 400
show("lambda ret any", ws, v4)
val v5: V = { "k": 5 }
val f = (p: V, c: Boolean): Box => if c then { ...a, "g": p } else { ...a, "x": 2 }
val bx = f(v5, true)
v5["k"] = 500
show("if branch", bx, v5)
val v6: V = { "k": 6 }
val pre = { ...a, "g": v6 }
val g2: Bn = { ...pre }
v6["k"] = 600
show("respread", g2, v6)
type T = { "l": T | Null, "v": Int32 }
val leaf: T = { "l": null, "v": 1 }
val t: T = { ...leaf, "l": leaf }
val u: T = { ...t, "l": null }
leaf["v"] = 9
print("${t} ${u}")
"#;

#[test]
fn test_a_record_in_a_spread_literal_is_shared_where_it_is_converted() {
    let expected = [
        r#"lambda box [{"g": {"k": 100}, "x": 1}] {"k": 100}"#,
        r#"lambda ret box [{"g": {"k": 200}, "x": 1}] {"k": 200}"#,
        r#"lambda ret null [{"g": {"k": 300}, "x": 1}] {"k": 300}"#,
        r#"lambda ret any [{"g": {"k": 400}, "x": 1}] {"k": 400}"#,
        r#"if branch {"g": {"k": 500}, "x": 1} {"k": 500}"#,
        r#"respread {"g": {"k": 600}, "x": 1} {"k": 600}"#,
        r#"{"l": {"l": null, "v": 9}, "v": 1} {"l": null, "v": 1}"#,
    ];
    assert_eq!(run(SPREAD_CONVERTED), expected);
    // Under AddressSanitizer with leak detection and the exact ownership verifier.
    if let Some(out) = run_asan_case(SPREAD_CONVERTED, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_find_over_records_keeps_the_record_its_predicate_tested() {
    let program = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, for, find } from "std/iter"
import { push, set, length } from "std/array"
type R = { "id": Int32, "name": String }
val mk = (i: Int32): R => { "id": i, "name": "n${i}" }
val rows = (): R[] => range(0, 5).map(i => mk(i))
val show = (r: R | Null): String =>
  return match r
    is Null => "null"
    else => "${r["id"]} ${r["name"]}"
val plain = (xs: R[], n: Int32) =>
  print("plain ${show(xs.find(p => p["id"] == n))}")
val byIndex = (xs: R[]) =>
  print("index ${show(xs.find((p, i) => i == 3 && p["name"] == "n3"))}")
val replacing = (xs: R[]) =>
  val f = xs.find(p =>
    set(xs, p["id"] % 5, mk(p["id"] + 100))
    return p["id"] >= 2
  )
  print("replaced ${show(f)} ${xs[2]["id"]}")
val replacedThenRead = (xs: R[]) =>
  val f = xs.find(p =>
    val id = p["id"]
    set(xs, id % 5, mk(id + 100))
    return id == 2 && p["name"] == "n2"
  )
  print("after ${show(f)}")
val growing = (xs: R[]) =>
  val f = xs.find(p =>
    if xs.length() < 40 then push(xs, mk(xs.length()))
    return p["id"] == 9
  )
  print("grown ${show(f)} ${xs.length()}")
val kept = (): R | Null =>
  val xs = rows()
  return xs.find(p => p["id"] == 4)
plain(rows(), 2)
plain(rows(), 9)
byIndex(rows())
replacing(rows())
replacedThenRead(rows())
growing(rows())
print(show(kept()))
"#;
    assert_eq!(
        run_rc_strict(program),
        [
            "plain 2 n2",
            "plain null",
            "index 3 n3",
            "replaced 2 n2 102",
            "after 2 n2",
            "grown null 10",
            "4 n4",
        ]
    );
    run_asan_case(program, true, true);
}

#[test]
fn test_find_over_records_reads_in_place() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, flatMap, filter, find, for, take } from "std/iter"
type R = { "id": Int32 }
val rows: R[] = range(0, 10).map(i => { "id": i })
val lookup = (xs: R[], n: Int32): R | Null => xs.find(p => p["id"] == n)
val found = lookup(rows, 3)
print(toString(found))
"#,
    );
    let body: Vec<&str> = ir
        .lines()
        .skip_while(|l| !(l.starts_with("define") && l.contains("@lookup(")))
        .take_while(|l| *l != "}")
        .collect();
    assert!(!body.is_empty(), "@lookup was not found:\n{ir}");
    let body = body.join("\n");
    assert!(body.contains("sarr_fld"), "the predicate is not handed the record in place:\n{body}");
}

// A field written beside a spread is checked as the field of the record the literal is wanted as.
const WRITTEN_BESIDE_A_SPREAD: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
type N = { "id": Int32, "m": { String: Int32 }, "w": Int64, "f": Float64, "xs": Float64[], "o": Int64 | Null }
type H = { "inner": N, "n": Int32 }
type U = { "tag": Int32, "w": Int64 }
type V = { "name": String, "f": Float64 }
type G<X> = { "v": X, "w": Int64 }
type T = { "w": Int64 | String, "o": Int64 | Boolean }

val n: N = { "id": 1, "m": { "a": 1 }, "w": 1, "f": 1.0, "xs": [1.5], "o": null }
val ret = (p: N): N => { ...p, "w": 3, "o": 4 }
val show = (p: N): String => "${p["w"]} ${p["f"]}"
val generic = <X>(p: G<X>, x: X): G<X> => { ...p, "v": x, "w": 2 }
val cond = (x: Boolean): N => if x then { ...n, "w": 13 } else { ...n, "w": 14 }

print(toString({ ...n, "w": 2 }))
val a: N = { ...n, "w": 2 }
val b: N = { ...n, "f": 2 }
val c: N = { ...n, "xs": [1, 2] }
val d: N = { ...n, "m": { "z": 2 } }
val e: N = { ...n, "m": {} }
print(toString(a))
print(toString(b))
print(toString(c))
print(toString(d))
print(toString(e))
print(toString(ret(n)))
print(show({ ...n, "w": 4, "f": 4 }))
val h: H = { "inner": n, "n": 0 }
val nested: H = { ...h, "inner": { ...h["inner"], "w": 9 } }
print(toString(nested["inner"]["w"]))
val list: N[] = [{ ...n, "w": 5 }, { ...n, "f": 6 }]
print("${list[0]["w"]} ${list[1]["f"]}")
val byName: { String: N } = { "k": { ...n, "w": 7 } }
print(toString(byName["k"]))
val literal: N = { ...n, ...{ "w": 8, "f": 8 } }
print(toString(literal))
val hidden: N = { "w": 2, ...n }
print(toString(hidden))
val nullable: N | Null = { ...n, "w": 10 }
val either: N | String = { ...n, "w": 11 }
print(toString(nullable))
print(toString(either))
val u: U = { "tag": 1, "w": 1 }
val oneOf: U | V = { ...u, "w": 12 }
print(toString(oneOf))
print(toString(generic({ "v": "s", "w": 1 }, "t")))
val t: T = { "w": 1, "o": true }
val t2: T = { ...t, "w": 2, "o": 3 }
print(toString(t2))
print(toString(cond(true)))
type A = { "t": "a", "k": Tagged | Null, "w": Int64 }
type B = { "t": "b", "k": Tagged | Null, "w": Int64 }
type C = { "t": "c", "k": Tagged | Null, "w": Int64 }
type Tagged = A | B | C
val tagged: A = { "t": "a", "k": null, "w": 1 }
val kept: Tagged = { ...tagged, "w": 2 }
val retagged: Tagged = { ...tagged, "t": "b", "w": 3, "k": { ...tagged, "w": 4 } }
val third: Tagged = { ...tagged, "t": "c", "w": 5 }
print(toString(kept))
print(toString(retagged))
print(toString(third))
"#;

#[test]
fn test_a_field_written_beside_a_spread_takes_the_expected_type() {
    let rest = r#""xs": [1.5], "o": null}"#;
    let n = |m: &str, w: i32, f: &str| format!(r#"{{"id": 1, "m": {m}, "w": {w}, "f": {f}, {rest}"#);
    let a = r#"{"a": 1}"#;
    let expected = [
        n(a, 2, "1.0"),
        n(a, 2, "1.0"),
        n(a, 1, "2.0"),
        n(a, 1, "1.0").replace("[1.5]", "[1.0, 2.0]"),
        n(r#"{"z": 2}"#, 1, "1.0"),
        n("{}", 1, "1.0"),
        n(a, 3, "1.0").replace("null", "4"),
        "4 4.0".to_string(),
        "9".to_string(),
        "5 6.0".to_string(),
        n(a, 7, "1.0"),
        n(a, 8, "8.0"),
        n(a, 1, "1.0"),
        n(a, 10, "1.0"),
        n(a, 11, "1.0"),
        r#"{"tag": 1, "w": 12}"#.to_string(),
        r#"{"v": "t", "w": 2}"#.to_string(),
        r#"{"w": 2, "o": 3}"#.to_string(),
        n(a, 13, "1.0"),
        r#"{"t": "a", "k": null, "w": 2}"#.to_string(),
        r#"{"t": "b", "k": {"t": "a", "k": null, "w": 4}, "w": 3}"#.to_string(),
        r#"{"t": "c", "k": null, "w": 5}"#.to_string(),
    ];
    assert_eq!(run(WRITTEN_BESIDE_A_SPREAD), expected);
    if let Some(out) = run_asan_case(WRITTEN_BESIDE_A_SPREAD, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_a_written_field_beside_a_spread_is_built_without_a_map() {
    let ir = build_ir(
        r#"
import { print } from "std/io"
type N = { "id": Int32, "w": Int64, "f": Float64, "xs": Float64[] }
val n: N = { "id": 1, "w": 1, "f": 1.0, "xs": [] }
val a: N = { ...n, "w": 2 }
val b: N = { ...a, "f": 2, "xs": [1] }
val c: N = { ...b, ...{ "w": 3 } }
print("${c}")
"#,
    );
    assert!(!ir.contains("call void @lin_map_merge"), "a converted field went through a map");
}

#[test]
fn test_a_wrong_field_beside_a_spread_is_named() {
    let decls = r#"type N = { "id": Int32, "w": Int64, "m": { String: Int32 } }
val n: N = { "id": 1, "w": 1, "m": {} }
"#;
    for (literal, field) in [
        (r#"{ ...n, "w": "no" }"#, "field \"w\""),
        (r#"{ ...n, "m": { "z": "no" } }"#, "field \"m\""),
        (r#"{ ...n, ...{ "w": "no" } }"#, "field \"w\""),
    ] {
        let (ok, err) = check_source(&format!("{decls}val a: N = {literal}\n"));
        assert!(!ok && err.contains(field), "{literal}: {err}");
    }
}

/// Whether `lin check` accepts `source`, failing if it has not answered in 20 seconds.
fn check_answers(source: &str) -> bool {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let path = ws.join(format!("target/lin_check_nested_{}_{id}.lin", std::process::id()));
    fs::write(&path, source).unwrap();
    let mut child = lin_cmd()
        .args(["check", path.to_str().unwrap()])
        .current_dir(&ws)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed().as_secs() >= 20 {
            let _ = child.kill();
            let _ = child.wait();
            panic!("check did not finish:\n{source}");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let _ = fs::remove_file(&path);
    status.success()
}

// Each level of a nested literal is checked a bounded number of times, whatever it is wanted as.
#[test]
fn test_deeply_nested_literals_are_checked_once_per_level() {
    let tagged = r#"type A = { "t": "a", "k": T | Null, "w": Int64 }
type B = { "t": "b", "k": T | Null, "w": Int64 }
type C = { "t": "c", "k": T | Null, "w": Int64 }
type T = A | B | C
val a: A = { "t": "a", "k": null, "w": 1 }
val id = <X>(x: X): X => x
"#;
    let record = r#"type T = { "k": T | Null, "w": Int64 }
val a: T = { "k": null, "w": 1 }
val id = (n: T): T => n
"#;
    let holders = r#"type T = { "k": T[], "m": { String: T }, "w": Int64 }
val a: T = { "k": [], "m": {}, "w": 1 }
"#;
    // The declarations, the innermost value, and what goes around the value below.
    let spreads = [
        (record, "null", r#"{ ...a, "w": 2, "k": "#, " }"),
        (tagged, "null", r#"{ ...a, "w": 2, "k": "#, " }"),
        (tagged, "a", r#"{ ...id("#, r#"), "w": 2 }"#),
        (holders, "a", r#"{ ...a, "w": 2, "k": ["#, "] }"),
        (holders, "a", r#"{ ...a, "w": 2, "m": { "z": "#, " } }"),
        (record, "a", r#"{ ...a, "w": 2, "k": id("#, ") }"),
        (tagged, "null", r#"{ "t": "a", "w": 2, "k": "#, " }"),
    ];
    for (decls, innermost, before, after) in spreads {
        let nested = |leaf: &str| {
            let value = (0..30).fold(leaf.to_string(), |value, _| format!("{before}{value}{after}"));
            format!("{decls}val x: T = {value}\n")
        };
        assert!(check_answers(&nested(innermost)), "{before}");
        assert!(!check_answers(&nested(r#"{ ...a, "k": "no" }"#)), "a wrong value under {before}");
    }
    // Two records nothing tells apart: the mismatch is refuted against both at every level.
    let alike = r#"type P = { "k": T | Null, "w": Int64 }
type Q = { "k": T | Null, "w": Float64 }
type T = P | Q
"#;
    let value = (0..30).fold("null".to_string(), |v, _| format!(r#"{{ "w": 2, "k": {v} }}"#));
    assert!(!check_answers(&format!("{alike}val x: T = {value}\n")));
}

#[test]
fn a_default_for_a_field_of_a_possibly_absent_record_keeps_order_and_values() {
    let out = run(
        r#"
import { print } from "std/io"
import { range, for } from "std/iter"
import { push, length } from "std/array"
import { keys } from "std/object"
type Addr = { "street": String, "no": Int32 }
type P = { "name": String, "age": Int32, "ok": Boolean, "tags": String[], "addr": Addr, "nick": String | Null, "home": Addr | Null }
val make = (i: Int32): P => { "name": "n${i}", "age": i, "ok": i % 2 == 0, "tags": ["t${i}"], "addr": { "street": "s${i}", "no": i }, "nick": null, "home": null }
var defaults = 0
val fallback = (s: String): String =>
  defaults = defaults + 1
  return "${s}${defaults}"
val show = (p: P | Null, i: Int32): Null =>
  val tags = p["tags"] ?? ["none${i}"]
  val addr = p["addr"] ?? { "street": "nowhere${i}", "no": -1 }
  print("${p["name"] ?? fallback("d")} ${p["age"] ?? -1} ${p["ok"] ?? false} ${tags.length()} ${tags[0]} ${addr["street"]} ${p["addr"]["street"] ?? "?"} ${p["addr"]["no"] ?? -2} ${p["nick"] ?? "nonick"} ${p["home"]["street"] ?? "nohome"}")
  return null
val byId: { String: P } = {}
range(0, 5).for(i => byId["k${i}"] = make(i))
range(0, 7).for(i => show(byId["k${i}"], i))
range(0, 7).for(i =>
  val p = byId["k${i}"]
  val held = p["name"] ?? "gone"
  val tags = p["tags"] ?? []
  if p != null then p["name"] = "new${i}"
  byId["k${i}"] = make(100 + i)
  tags.push("more")
  print("${held} ${tags} ${p["name"] ?? "gone"} ${byId["k${i}"]["name"] ?? "gone"} ${byId["k${i}"]["tags"] ?? []}")
)
val drop = (): String =>
  byId["k1"] = make(999)
  return "dropped"
print("${byId["k1"]["name"] ?? drop()} ${byId["zz"]["name"] ?? drop()} ${byId["k1"]["name"] ?? drop()}")
var out = 0
range(0, 20000).for(i =>
  val name = byId["k${i % 9}"]["name"] ?? "?"
  val street = byId["k${i % 9}"]["addr"]["street"] ?? "??"
  if name != "?" then out = out + 1
  if street == "??" then out = out + 1000
)
print("${out}")
"#,
    );
    assert_eq!(
        out,
        [
            r#"n0 0 true 1 t0 s0 s0 0 nonick nohome"#,
            r#"n1 1 false 1 t1 s1 s1 1 nonick nohome"#,
            r#"n2 2 true 1 t2 s2 s2 2 nonick nohome"#,
            r#"n3 3 false 1 t3 s3 s3 3 nonick nohome"#,
            r#"n4 4 true 1 t4 s4 s4 4 nonick nohome"#,
            r#"d1 -1 false 1 none5 nowhere5 ? -2 nonick nohome"#,
            r#"d2 -1 false 1 none6 nowhere6 ? -2 nonick nohome"#,
            r#"n0 ["t0", "more"] new0 n100 ["t100"]"#,
            r#"n1 ["t1", "more"] new1 n101 ["t101"]"#,
            r#"n2 ["t2", "more"] new2 n102 ["t102"]"#,
            r#"n3 ["t3", "more"] new3 n103 ["t103"]"#,
            r#"n4 ["t4", "more"] new4 n104 ["t104"]"#,
            r#"gone ["more"] gone n105 ["t105"]"#,
            r#"gone ["more"] gone n106 ["t106"]"#,
            r#"n101 dropped n999"#,
            r#"4459556"#,
        ]
    );
}

#[test]
fn a_default_still_applies_to_a_field_that_can_hold_null() {
    // Nullable through an alias, a type parameter or `AnyVal`, and keys a map does not hold.
    let out = run(
        r#"
import { print } from "std/io"
import { push } from "std/array"
import { range, for } from "std/iter"
type M = String | Null
type R = { "any": AnyVal, "m": M, "u": Int32 | String | Null, "f": Float64, "w": UInt64, "o": { "a": Int32 }, "list": Int32[], "map": { String: Int32 }, "lit": "yes" }
type Box<T> = { "v": T }
val full: R = { "any": null, "m": null, "u": null, "f": 1.5, "w": 18446744073709551615, "o": { "a": 1 }, "list": [1], "map": { "a": 1 }, "lit": "yes" }
val get = <T>(b: Box<T> | Null, d: T): T => b["v"] ?? d
val show = (r: R | Null): Null =>
  val o = r["o"] ?? { "a": -1 }
  val list = r["list"] ?? []
  val map = r["map"] ?? {}
  o["a"] = o["a"] + 10
  list.push(2)
  map["b"] = 2
  print("${r["any"] ?? "d1"} ${r["m"] ?? "d2"} ${r["u"] ?? "d3"} ${r["f"] ?? 0} ${r["w"] ?? 0} ${o} ${list} ${map} ${r["lit"] ?? "no"} ${r["o"]["a"] ?? -5} ${r["list"] ?? [9]}")
  return null
show(full)
show(null)
val bs: { String: Box<String | Null> } = { "a": { "v": null }, "b": { "v": "x" } }
print("${get(bs["a"], "dd")} ${get(bs["b"], "dd")} ${get(bs["c"], "dd")}")
val maps: { String: { String: Int32 } } = { "a": { "x": 1 } }
range(0, 2).for(i =>
  val inner = if i == 0 then maps["a"] else maps["zz"]
  print("${inner["x"] ?? -1} ${inner["missing"] ?? -2} ${maps["a"]["missing"] ?? -3} ${maps["zz"]["x"] ?? -4} ${full["map"]["missing"] ?? -5}")
)
"#,
    );
    assert_eq!(
        out,
        [
            r#"d1 d2 d3 1.5 18446744073709551615 {"a": 11} [1, 2] {"a": 1, "b": 2} yes 11 [1, 2]"#,
            r#"d1 d2 d3 0.0 0 {"a": 9} [2] {"b": 2} no -5 [9]"#,
            r#"dd x dd"#,
            r#"1 -2 -3 -4 -5"#,
            r#"-1 -2 -3 -4 -5"#,
        ]
    );
}

#[test]
fn test_a_nullable_record_field_converted_into_a_wider_union_is_boxed() {
    let src = r##"
import { print } from "std/io"
type R = { "f": Int32 }
type A = { "g": R | Null }
type B = { "g": R | Null | Boolean }
type C = { "g": R | Null | String, "z": Int32 }
type D = { "z": Int32, "g": R | Null }
type Nested = { "o": A | Null }
type Wider = { "o": B | Null }
val f = (a: A, d: D, n: Nested): Null =>
  val b: B = a
  val c: C = d
  val w: Wider = n
  print("${b} ${c["g"]} ${c["z"]} ${w}")
  return null
val a: A = { "g": { "f": 31 } }
val d: D = { "z": 1, "g": { "f": 2 } }
f(a, d, { "o": a })
f({ "g": null }, { "z": 3, "g": null }, { "o": null })
print(a)
"##;
    let expected = r##"{"g": {"f": 31}} {"f": 2} 1 {"o": {"g": {"f": 31}}}
{"g": null} null 3 {"o": null}
{"g": {"f": 31}}"##;
    assert_eq!(run(src).join("\n"), expected);
}

// A list of a recursive record holds it the same however the type is reached: by name inside the record's own
// declaration, or written out outside it (#1266).
#[test]
fn test_a_list_of_a_recursive_record_holds_variables_put_straight_into_a_field() {
    let src = r#"import { print } from "std/io"
type D = { "kids": D[] | Null, "n": Int32 }
type E = { "m": { String: E } | Null, "l": E[], "n": Int32 }
type F = { "kids": F[] | String, "n": Int32 }
val leaf: D = { "kids": null, "n": 1 }
val root: D = { "kids": [leaf], "n": 0 }
print(root)
val mk = (d: D): D => { "kids": [d, d], "n": d["n"] + 1 }
val built = mk(mk(leaf))
print(built)
val k = built["kids"]
if k != null then print(k[0]["n"])
root["kids"] = [mk(leaf)]
print(root)
val e: E = { "m": null, "l": [], "n": 1 }
val r: E = { "m": { "a": e }, "l": [e], "n": 0 }
print(r)
val f: F = { "kids": "none", "n": 1 }
val g: F = { "kids": [f], "n": 0 }
print(g)
"#;
    assert_union_case(src, &[
        r#"{"kids": [{"kids": null, "n": 1}], "n": 0}"#,
        r#"{"kids": [{"kids": [{"kids": null, "n": 1}, {"kids": null, "n": 1}], "n": 2}, {"kids": [{"kids": null, "n": 1}, {"kids": null, "n": 1}], "n": 2}], "n": 3}"#,
        "2",
        r#"{"kids": [{"kids": [{"kids": null, "n": 1}, {"kids": null, "n": 1}], "n": 2}], "n": 0}"#,
        r#"{"m": {"a": {"m": null, "l": [], "n": 1}}, "l": [{"m": null, "l": [], "n": 1}], "n": 0}"#,
        r#"{"kids": [{"kids": "none", "n": 1}], "n": 0}"#,
    ]);
}

#[test]
fn test_a_returned_map_of_a_recursive_record_put_into_a_field_keeps_its_reference() {
    let src = r#"import { print } from "std/io"
type D = { "c": { String: D }, "n": Int32 }
val e: D = { "c": {}, "n": 1 }
val cont = (x: D): { String: D } => { "a": x }
val wrap = (cs: { String: D }): D => { "c": cs, "n": 0 }
val root: D = { "c": cont(e), "n": 0 }
print(root)
print(wrap(cont(e)))
"#;
    let row = r#"{"c": {"a": {"c": {}, "n": 1}}, "n": 0}"#;
    assert_union_case(src, &[row, row]);
}

#[test]
fn test_a_literal_in_a_recursive_slot_is_not_made_a_read_only_static_record() {
    let out = run(
        r#"import { print } from "std/io"
type D = { "in": E[] | Int32 }
type One = { "t": "one", "d": D }
type Two = { "t": "two", "v": Int32 }
type E = One | Two
val write = (s: E): Null => s["d"]["in"] = 5
val once = (): Null =>
  val a: E = { "t": "one", "d": { "in": 1 } }
  write(a)
  print(a)
once()
once()
"#,
    );
    assert_eq!(out, [r#"{"t": "one", "d": {"in": 5}}"#, r#"{"t": "one", "d": {"in": 5}}"#]);
}

// #1278: a literal in a slot of a recursive record type takes the declared layout, so a read through
// that type is the same record and not a converted copy.
#[test]
fn test_a_literal_in_a_recursive_record_slot_is_shared_in_every_position() {
    let src = r#"import { print } from "std/io"
type D = { "n": Int32, "in": D[] | Int32 }
type H = { "f": D, "l": D[], "m": { String: D }, "t": [D, Int32], "s": D, "x": Int32 }
val set = (d: D): Null => d["in"] = 5
val run = (): Null =>
  val h: H = { ...{ "x": 1 }, "f": { "n": 1, "in": 1 }, "l": [{ "n": 2, "in": 1 }], "m": { "${"k"}": { "n": 3, "in": 1 } }, "t": [{ "n": 4, "in": 1 }, 0], "s": { "n": 5, "in": 1 } }
  set(h["f"])
  val l = h["l"][0]
  if l != null then set(l)
  val m = h["m"]["k"]
  if m != null then set(m)
  set(h["t"][0])
  val s = h["s"]
  set(s)
  print(h["f"])
  print(h["l"])
  print(h["m"])
  print(h["t"])
  print(h["s"])
  return null
val box: { "w": D } = { "w": { "n": 0, "in": 1 } }
set(box["w"])
print(box)
run()
"#;
    let want = [
        r#"{"w": {"n": 0, "in": 5}}"#,
        r#"{"n": 1, "in": 5}"#,
        r#"[{"n": 2, "in": 5}]"#,
        r#"{"k": {"n": 3, "in": 5}}"#,
        r#"[{"n": 4, "in": 5}, 0]"#,
        r#"{"n": 5, "in": 5}"#,
    ];
    assert_eq!(run_asan_case(src, false, false).expect("build"), want, "plain build");
    // No leak detector: a boxed recursive record held in a local list or tuple is not released.
    if let Some(ins) = run_asan_case(src, true, false) {
        assert_eq!(ins, want, "ASan");
    }
}

fn nested_sum_literal_prog(n: u32) -> String {
    format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
type D = {{ "o": {{ "z": 1 | 2 }}, "n": 1 | 2, "in": E[] | Int32 }}
type One = {{ "t": "one", "d": D }}
type Two = {{ "t": "two", "v": Int32 }}
type E = One | Two
val wd = (d: D): Null =>
  d["o"]["z"] = 2
  d["n"] = 2
  d["in"] = 5
  return null
val write = (s: E): Null =>
  val d = s["d"]
  if d != null then wd(d)
  return null
val once = (i: Int32): Null =>
  val a: E = {{ "t": "one", "d": {{ "o": {{ "z": 1 }}, "n": 1, "in": 1 }} }}
  write(a)
  if i == 0 then print(a)
  return null
range(0, {n}).for(once)
"#)
}

#[test]
fn test_a_literal_nested_in_a_recursive_sum_is_written_through_its_declared_type() {
    assert_union_case(&nested_sum_literal_prog(3), &[r#"{"t": "one", "d": {"o": {"z": 2}, "n": 2, "in": 5}}"#]);
    assert_no_per_call_leak(nested_sum_literal_prog, "nested_sum_literal");
}

#[test]
fn test_narrower_values_in_a_recursive_record_literal_are_widened_to_the_declared_fields() {
    let src = r#"import { print } from "std/io"
type D = { "a": Int64, "b": Float64, "c": Int32 | Null, "in": D[] | Int32 }
val a: Int8 = 3
val b: Int32 = 4
val c: Int32 = 2000000000
val box: { "w": D } = { "w": { "a": a, "b": b, "c": c, "in": 1 } }
val d = box["w"]
print(d["a"] + 9000000000)
print(d["b"] * 1.5)
d["c"] = null
print(box)
"#;
    assert_union_case(src, &["9000000003", "6.0", r#"{"w": {"a": 3, "b": 4.0, "c": null, "in": 1}}"#]);
}

#[test]
fn test_a_sum_field_converted_into_its_nullable_type_keeps_its_node() {
    let src = r##"
import { print } from "std/io"
type S = { "t": "x", "n": Int32 } | { "t": "y", "s": String }
type A = { "g": S }
type B = { "g": S | Null }
type Nested = { "o": A | Null, "z": Int32 }
type Wider = { "o": B | Null, "z": Int32 }
val f = (a: A, n: Nested): Null =>
  val b: B = a
  val w: Wider = n
  print("${b} ${w}")
  return null
val a: A = { "g": { "t": "y", "s": "q" } }
f(a, { "o": a, "z": 1 })
f(a, { "o": null, "z": 2 })
print(a)
"##;
    let expected = r##"{"g": {"t": "y", "s": "q"}} {"o": {"g": {"t": "y", "s": "q"}}, "z": 1}
{"g": {"t": "y", "s": "q"}} {"o": null, "z": 2}
{"g": {"t": "y", "s": "q"}}"##;
    assert_eq!(run(src).join("\n"), expected);
}

#[test]
fn test_a_sum_field_converted_into_a_wider_sum_is_a_copy_of_the_node() {
    let src = r##"
import { print } from "std/io"
type C = { "c": "p", "n": Int32 } | { "c": "q", "s": String }
type D = { "c": "p", "n": Int32 | String } | { "c": "q", "s": String } | { "c": "r", "z": Float64 }
type S = { "k": "a", "ch": C } | { "k": "b", "s": String }
type X = { "k": "a", "ch": D } | { "k": "b", "s": String }
type H = { "g": S }
type W = { "g": X }
type N = { "g": X | Null }
val put = (g: X): Null =>
  if g["k"] == "a" then g["ch"] = { "c": "r", "z": 1.5 }
  return null
val f = (h: H): Null =>
  val w: W = h
  val n: N = h
  print("${w} ${n}")
  put(w["g"])
  print("${w}")
  print("${h}")
  val s = h["g"]
  if s["k"] == "a" then
    val ch = s["ch"]
    if ch["c"] == "p" then print("${ch["n"] + 1}")
  return null
val h: H = { "g": { "k": "a", "ch": { "c": "p", "n": 5 } } }
f(h)
f(h)
"##;
    let once = r##"{"g": {"k": "a", "ch": {"c": "p", "n": 5}}} {"g": {"k": "a", "ch": {"c": "p", "n": 5}}}
{"g": {"k": "a", "ch": {"c": "r", "z": 1.5}}}
{"g": {"k": "a", "ch": {"c": "p", "n": 5}}}
6"##;
    assert_eq!(run(src).join("\n"), format!("{once}\n{once}"));
}

/// #1263: a value of a recursive type can be typed by the type's name alone (a self-reference narrowed
/// or read back). Writes reach the original, and the other rules see its shape.
#[test]
fn test_a_record_typed_by_its_recursive_name_is_written_and_read() {
    let out = run(r#"import { print } from "std/io"
import { for } from "std/iter"
import { push } from "std/array"
type W = { "v": Int32, "kids": W[], "up": W | String | Null }
val mk = (v: Int32): W => { "v": v, "kids": [], "up": null }
val root: W = { "v": 1, "kids": [], "up": mk(3) }
push(root["kids"], mk(2))
val u = root["up"]
if u is W then u["v"] = 30
val ks = root["kids"]
val k = ks[0]
if k != null then k["v"] = 20
print("${root["up"]} ${root["kids"][0]["v"]}")
root["kids"].for(c =>
  c["v"] = c["v"] + 1
  c["up"] = "seen"
  val wider: W = { ...c, "v": 9 }
  val key = "v"
  print("${wider["v"]} ${c[key]}")
  return null
)
print(root["kids"])
"#);
    assert_eq!(
        out,
        vec![
            r#"{"v": 30, "kids": [], "up": null} 20"#,
            "9 21",
            r#"[{"v": 21, "kids": [], "up": "seen"}]"#,
        ]
    );
}

/// The same for a recursive map or list alias, as a write target and as an argument.
#[test]
fn test_a_container_typed_by_its_recursive_name_is_a_container() {
    let out = run(r#"import { print } from "std/io"
import { push, length } from "std/array"
import { keys, values } from "std/object"
type M = { String: M | Int32 }
type L = (L | Int32)[]
val inner: M = { "b": 1 }
val maps: M = { "a": inner }
val m = maps["a"]
if m is M then
  m["c"] = 3
  print("${keys(m)} ${values(m)}")
val one: L = [1]
val lists: L = [one]
val l = lists[0]
if l != null then
  if l is L then
    push(l, 2)
    l[0] = 7
    print("${length(l)} ${[...l]}")
print("${maps} ${lists}")
"#);
    assert_eq!(
        out,
        vec![r#"["b", "c"] [1, 3]"#, "2 [7, 2]", r#"{"a": {"b": 1, "c": 3}} [[7, 2]]"#]
    );
}

#[test]
fn test_passing_a_narrowed_recursive_record_on_warns_of_no_copy() {
    let (ok, diagnostics) = check_source(
        r#"type W = { "v": Int32, "up": W | String | Null }
val bump = (t: W): Null => t["v"] = t["v"] + 1
val a: W = { "v": 1, "up": { "v": 2, "up": null } }
val u = a["up"]
if u is W then bump(u)
"#,
    );
    assert!(ok && !diagnostics.contains("copy"), "{diagnostics}");
}

/// #1281: after `root["up"] = ..` the place was narrowed to the type's name alone, so a `var` taken from
/// it was held boxed while a later assignment stored a bare record.
#[test]
fn test_a_var_taken_from_an_assigned_recursive_field_can_be_given_another_record() {
    let out = run(r#"import { print } from "std/io"
type W = { "v": Int32, "up": W | Null }
val mk = (v: Int32): W => { "v": v, "up": null }
val root: W = mk(1)
root["up"] = mk(2)
var y = root["up"]
if y != null then
  y = mk(5)
if y != null then print(y["v"])
val k = root["up"]
if k != null then
  var z = k
  val change = (): Null => z = mk(7)
  change()
  print("${z["v"]} ${k["v"]}")
print(root)
"#);
    assert_eq!(out, vec!["5", "7 2", r#"{"v": 1, "up": {"v": 2, "up": null}}"#]);
}

/// #1266: a written-out record put where the narrowed list holds its element by the type's name is
/// shared, not stored as a raw pointer.
#[test]
fn test_a_record_pushed_into_a_narrowed_recursive_list_is_the_same_record() {
    let src = r#"import { print } from "std/io"
import { push } from "std/array"

type D = { "c": D[] | Int32, "n": Int32 }
val mk = (v: Int32): D => { "c": v, "n": v }
val add = (xs: D[], x: D): Null =>
  xs.push(x)
  return null
val go = (): Null =>
  val d: D = { "c": [mk(1)], "n": 0 }
  val inner = d["c"]
  if inner is D[] then
    val a = mk(2)
    val b = mk(3)
    val c = mk(4)
    inner.push(a)
    add(inner, b)
    val put = (): Null =>
      inner.push(c)
      return null
    put()
    a["n"] = 20
    b["n"] = 30
    c["n"] = 40
    print(inner)
  return null
go()
"#;
    let want = r#"[{"c": 1, "n": 1}, {"c": 2, "n": 20}, {"c": 3, "n": 30}, {"c": 4, "n": 40}]"#;
    assert_eq!(run(src), vec![want]);
    run_asan_case(src, true, true);
}

/// #1266: writes through every path into a recursive record, written out or held by name, reach the one record.
#[test]
fn test_writes_through_every_path_into_a_recursive_record_reach_it() {
    let output = run(r#"import { print } from "std/io"
import { push, length } from "std/array"
import { map, for, filter, reduce } from "std/iter"
import { keys } from "std/object"
type D = { "n": Int32, "in": D[] | Int32, "m": { String: D } | Null }
type Lst = { "v": Int32, "next": Lst | Null }
type Dir = { String: Dir | Int32 }
val mk = (n: Int32): D => { "n": n, "in": n, "m": null }
val d = mk(1)
val ds: D[] = [d, mk(2)]
ds[0]["in"] = [mk(3)]
ds[1]["n"] = 20
ds.for(x => x["n"] = x["n"] + 1)
print(d)
print(ds)
val inner = d["in"]
if inner is D[] then
  inner.push(mk(4))
  inner[0]["n"] = 33
  inner.for(x => x["in"] = 0)
print(d)
d["m"] = { "a": mk(5) }
val m = d["m"]
if m != null then
  m["b"] = mk(6)
  val a = m["a"]
  if a != null then a["n"] = 55
  print(m.keys())
print(d)
val l: Lst = { "v": 1, "next": { "v": 2, "next": null } }
val nx = l["next"]
if nx != null then
  nx["v"] = 22
  nx["next"] = { "v": 3, "next": null }
match l["next"]
  is Null => print("none")
  else => print("some")
print(l)
val dir: Dir = { "etc": { "hosts": 1 }, "x": 2 }
val etc = dir["etc"]
if etc != null && etc is Dir then
  etc["passwd"] = 7
  etc["sub"] = { "deep": 1 }
print(dir)
val copy: D = { ...d, "n": 99 }
copy["in"] = 5
print(d["n"])
print(copy)
val key = "n"
print(ds[0][key])
val sumAll = (x: D): Int32 =>
  val i = x["in"]
  return x["n"] + (if i is D[] then i.reduce(0, (s, y) => s + sumAll(y)) else i)
print(sumAll(d))
"#);
    assert_eq!(
        output,
        vec![
            r#"{"n": 2, "in": [{"n": 3, "in": 3, "m": null}], "m": null}"#,
            r#"[{"n": 2, "in": [{"n": 3, "in": 3, "m": null}], "m": null}, {"n": 21, "in": 2, "m": null}]"#,
            r#"{"n": 2, "in": [{"n": 33, "in": 0, "m": null}, {"n": 4, "in": 0, "m": null}], "m": null}"#,
            r#"["a", "b"]"#,
            r#"{"n": 2, "in": [{"n": 33, "in": 0, "m": null}, {"n": 4, "in": 0, "m": null}], "m": {"a": {"n": 55, "in": 5, "m": null}, "b": {"n": 6, "in": 6, "m": null}}}"#,
            "some",
            r#"{"v": 1, "next": {"v": 22, "next": {"v": 3, "next": null}}}"#,
            r#"{"etc": {"hosts": 1, "passwd": 7, "sub": {"deep": 1}}, "x": 2}"#,
            "2",
            r#"{"n": 99, "in": 5, "m": {"a": {"n": 55, "in": 5, "m": null}, "b": {"n": 6, "in": 6, "m": null}}}"#,
            "2",
            "39",
        ]
    );
}

fn record_literal_test_source() -> &'static str {
    r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

type E = { "kind": String, "size": Int32, "on": Boolean, "rate": Float64, "note": String | Null, "tiny": UInt8 }

val show = (e: E): String =>
  val a: String = match e
    is { "kind": "write", "on": true } => "write-on"
    is { "kind": "write" } => "write"
    is { "size": 7, "kind": k } => "seven ${k}"
    is { "tiny": 300 } => "three-hundred"
    is { "tiny": 44 } => "forty-four"
    is { "rate": 1 } => "rate-one"
    is { "size": 1.5 } => "half"
    is { "kind": "read", "note": n } => "read ${toString(n)}"
    else => "other"
  val b: String = match e
    has { "kind": "open", "size": s } when s > 1 => "open ${s}"
    has { "note": _ } => "noted"
    else => "plain"
  val c = e is { "kind": "write" }
  val d = e is { "kind": "read", "size": 7 }
  val f = e is { "on": false }
  val g = e is { "note": "x" }
  val h = e is { "note": _ }
  return "${a} | ${b} | ${c} ${d} ${f} ${g} ${h}"

val maybe = (e: E | Null): String =>
  val a: String = match e
    is { "kind": "write", "size": 1 } => "write1"
    is { "kind": "read" } => "read"
    is Null => "null"
    else => "other"
  val b = e is { "kind": "write" }
  val c = e is { "size": 1, "on": true }
  return "${a} ${b} ${c}"

val make = (kind: String, size: Int32, on: Boolean, rate: Float64, note: String | Null, tiny: UInt8): E =>
  { "kind": kind, "size": size, "on": on, "rate": rate, "note": note, "tiny": tiny }

print(show(make("write", 1, true, 0.0, null, 0)))
print(show(make("write", 1, false, 0.0, "x", 0)))
print(show(make("open", 7, true, 0.0, null, 0)))
print(show(make("open", 2, true, 0.0, "y", 44)))
print(show(make("z", 2, true, 1.0, null, 1)))
print(show(make("read", 7, false, 0.0, "x", 0)))
print(show(make("read", 3, false, 0.0, null, 0)))
print(maybe(make("write", 1, true, 0.0, null, 0)))
print(maybe(make("read", 2, false, 0.0, null, 0)))
print(maybe(null))

range(0, 3).for(i =>
  val s: String = match make("read", i, false, 0.0, "n${toString(i)}", 1)
    is { "kind": "read", "note": n } => "temp ${toString(n)}"
    else => "no"
  print("${s} ${make("write", i, true, 0.0, null, 0) is { "kind": "write" }}"))
"#
}

fn record_literal_test_output() -> Vec<&'static str> {
    vec![
        r#"write-on | noted | true false false false true"#,
        r#"write | noted | true false true true true"#,
        r#"seven open | open 7 | false false false false true"#,
        r#"forty-four | open 2 | false false false false true"#,
        r#"rate-one | noted | false false false false true"#,
        r#"seven read | noted | false true true true true"#,
        r#"read null | noted | false false true false true"#,
        r#"write1 true true"#,
        r#"read false false"#,
        r#"null false false"#,
        r#"temp n0 true"#,
        r#"temp n1 true"#,
        r#"temp n2 true"#,
    ]
}

#[test]
fn test_literal_fields_of_a_typed_record_are_compared_in_place() {
    assert_eq!(run_rc_exact(record_literal_test_source()), record_literal_test_output());
    let ir = build_ir(
        r#"import { print } from "std/io"
type E = { "kind": String, "size": Int32, "on": Boolean }
val f = (e: E, m: E | Null): Int32 =>
  val n: Int32 = match e
    is { "kind": "write", "on": true } => 1
    has { "size": 7 } => 2
    else => 3
  if e is { "kind": "read" } && m is { "kind": "open", "size": 1 } then return n + 1
  return n
print(f({ "kind": "write", "size": 1, "on": true }, null))
"#,
    );
    assert!(!ir.lines().any(|l| l.contains("call") && l.contains("lin_value_")), "a field test looked the key up by name");
    assert!(!ir.lines().any(|l| l.contains("call") && l.contains("lin_box_record")), "a typed record was boxed for a test");
}

#[test]
fn test_literal_fields_of_a_typed_record_leak_nothing() {
    if let Some(out) = run_asan_case(record_literal_test_source(), true, true) {
        assert_eq!(out, record_literal_test_output());
    }
}

/// A recursive record's `D | Null` field is resolved through the record registry, which has to
/// spell literal field types as the lowered program does: another spelling has other field offsets,
/// so the value was copied, and written at the wrong place (#1287, #1288).
#[test]
fn test_a_recursive_record_with_a_literal_field_is_the_same_record_wherever_it_is_read() {
    for (ty, first, second) in [
        ("\"a\" | \"b\"", "\"a\"", "\"b\""),
        ("1 | 2", "1", "2"),
        ("1 | 2000000000", "2000000000", "1"),
    ] {
        let out = run(&format!(
            r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ for, map, find }} from "std/iter"
type D = {{ "s": String, "k": {ty}, "n": Int32, "in": D | Null }}
val show = (d: D): String => "${{d["s"]}} ${{toString(d["k"])}} ${{d["n"]}}"
val run = (): Null =>
  val leaf: D = {{ "s": "x", "k": {first}, "n": 1, "in": null }}
  val l: D = {{ "s": "r", "k": {first}, "n": 2, "in": leaf }}
  val m = l["in"]
  if m != null then
    m["s"] = "y"
    m["k"] = {second}
  print(show(leaf))
  val xs: D[] = [leaf]
  for(xs, x => x["n"] = x["n"] + 1)
  val e = xs[0]
  e["n"] = e["n"] + 1
  val mapped = map(xs, x => x)
  mapped[0]["n"] = mapped[0]["n"] + 1
  val found = find(xs, x => true)
  if found != null then found["n"] = found["n"] + 1
  print(show(leaf))
  return null
run()
"#
        ));
        let k = second.trim_matches('"');
        assert_eq!(out, [format!("y {k} 1"), format!("y {k} 5")], "{ty}");
    }
}

/// Records whose declarations differ only in literal types share an erased layout, but a conversion
/// between them still copies, the records nested in them included.
#[test]
fn test_a_recursive_record_widened_to_another_declaration_is_copied_all_the_way_down() {
    for (narrow, wide, was, put) in [("\"x\" | \"y\"", "String", "\"x\"", "\"deep\""), ("1 | 2", "Int32", "1", "77")] {
        let out = run(&format!(
            r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
type D = {{ "tag": {narrow}, "in": D | Null }}
type W = {{ "tag": {wide}, "in": W | Null }}
val widen = (x: D): W =>
  val w: W = x
  val i = w["in"]
  if i != null then i["tag"] = {put}
  return w
val d: D = {{ "tag": {was}, "in": {{ "tag": {was}, "in": null }} }}
val w = widen(d)
val wi = w["in"]
if wi != null then print(toString(wi["tag"]))
val di = d["in"]
if di != null then print(toString(di["tag"]))
"#
        ));
        assert_eq!(out, [put.trim_matches('"'), was.trim_matches('"')], "{narrow}");
    }
}

/// #1271: a recursive field inside an inline record is read as the recursive record, not as the
/// inline one, also when two types differ only in which record the field names, and through a cycle
/// of two types.
#[test]
fn test_from_json_decodes_recursive_fields_inside_inline_records() {
    let src = r#"import { print } from "std/io"
import { fromJson } from "std/json"

type D = { "c": { "x": D | Null, "l": D[] } | Null, "n": Int32 }
type E = { "c": { "x": E | Null, "l": E[] } | Null, "s": String }
type A = { "b": B | Null, "n": Int32 }
type B = { "a": A | Null, "s": String }

val d: D = { "c": null, "n": 1 }
val root: D = { "c": { "x": d, "l": [] }, "n": 0 }
val e: E = { "c": null, "s": "e" }
val other: E = { "c": { "x": e, "l": [e] }, "s": "r" }
val a: A = { "b": { "a": { "b": null, "n": 2 }, "s": "b" }, "n": 1 }
val go = (): Null =>
  print(D.fromJson(root))
  print(E.fromJson(other))
  print(A.fromJson(a))
  return null
go()
"#;
    assert_eq!(
        run(src),
        vec![
            r#"{"c": {"x": {"c": null, "n": 1}, "l": []}, "n": 0}"#,
            r#"{"c": {"x": {"c": null, "s": "e"}, "l": [{"c": null, "s": "e"}]}, "s": "r"}"#,
            r#"{"b": {"a": {"b": null, "n": 2}, "s": "b"}, "n": 1}"#,
        ]
    );
    run_asan_case(src, true, true);
}

/// #1271: a field naming an alias that admits `Null` accepts `null`.
#[test]
fn test_from_json_accepts_null_for_a_field_naming_a_nullable_alias() {
    let src = r#"import { print } from "std/io"
import { fromJson } from "std/json"

type D = { "c": L, "n": Int32 }
type L = D[] | Null

val v: AnyVal = { "c": [{ "c": null, "n": 1 }], "n": 0 }
print(D.fromJson(v))
"#;
    assert_eq!(run(src), vec![r#"{"c": [{"c": null, "n": 1}], "n": 0}"#]);
    run_asan_case(src, true, true);
}

/// #1271: a record reached through a recursive field stays the same record when it is bound to
/// another spelling of its type, with a literal-valued field on the cycle.
#[test]
fn test_a_recursive_record_with_a_literal_field_is_shared_between_spellings() {
    let src = r#"import { print } from "std/io"

type D = { "in": D | Null, "g": "x" | "y" }
type Twice = { "in": { "in": D | Null, "g": "x" | "y" } | Null, "g": "x" | "y" }
type A = { "b": B | Null, "g": "x" | "y" }
type B = { "a": A | Null, "g": "x" | "y" }
type One = { "t": "one", "d": D }
type Ones = { "t": "one", "d": A }
type Two = { "t": "two", "v": Int32 }
type E = One | Two
type F = Ones | Two

val write = (s: E): Null =>
  if s is One then
    val h: { "h": D } = { "h": s["d"] }
    h["h"]["g"] = "y"
  return null
val viaTuple = (s: E): Null =>
  if s is One then
    val h: [D, Int32] = [s["d"], 1]
    h[0]["g"] = "y"
  return null
val twice = (s: E): Null =>
  if s is One then
    val h: { "h": Twice } = { "h": s["d"] }
    h["h"]["g"] = "y"
  return null
val mutual = (s: F): Null =>
  if s is Ones then
    val h: { "h": A } = { "h": s["d"] }
    h["h"]["g"] = "y"
  return null
val go = (): Null =>
  val a: E = { "t": "one", "d": { "in": null, "g": "x" } }
  write(a)
  print(a)
  val b: E = { "t": "one", "d": { "in": null, "g": "x" } }
  viaTuple(b)
  print(b)
  val c: E = { "t": "one", "d": { "in": { "in": null, "g": "x" }, "g": "x" } }
  twice(c)
  print(c)
  val d: F = { "t": "one", "d": { "b": { "a": null, "g": "x" }, "g": "x" } }
  mutual(d)
  print(d)
  return null
go()
"#;
    assert_eq!(
        run(src),
        vec![
            r#"{"t": "one", "d": {"in": null, "g": "y"}}"#,
            r#"{"t": "one", "d": {"in": null, "g": "y"}}"#,
            r#"{"t": "one", "d": {"in": {"in": null, "g": "x"}, "g": "y"}}"#,
            r#"{"t": "one", "d": {"b": {"a": null, "g": "x"}, "g": "y"}}"#,
        ]
    );
    run_asan_case(src, true, true);
}

// #1254, #1257, #1261: a value stored through `AnyVal` has the declared type of the slot it goes into.
const SLOTS: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type Q = { "t": "q" }
type N = { "t": "p", "k": U | Null, "n": Int32, "s": String, "l": Int32[] }
type U = N | Q
type M = { "t": "p", "k": U | Null, "in": N }
type H = { "p": [String, Int32] }
type B = { "n": Int32 }
val s: N = { "t": "p", "k": null, "n": 1, "s": "a", "l": [1] }
val m: M = { "t": "p", "k": null, "in": s }
val h: H = { "p": ["a", 1] }
val t: [String, Int32] = ["abc", 2]
val fs: [Boolean[], Int32] = [[false], 2]
val ts: [String, Int32][] = [["abc", 2]]
val bs: B[] = [{ "n": 1 }]
val any = (a: AnyVal): AnyVal => return a
"#;

#[test]
fn test_a_wrong_value_stored_through_any_val_into_a_typed_slot_faults() {
    let writes = [
        "any(s)[\"n\"] = \"boom\"",
        "any(s)[\"n\"] = 7.5",
        "any(s)[\"s\"] = null",
        "any(s)[\"l\"] = [\"x\"]",
        "any(s)[\"l\"] = [2]\nany(s)[\"l\"][0] = \"x\"",
        "push(any([s]), { \"t\": \"p\", \"k\": null, \"n\": \"x\", \"s\": \"a\", \"l\": [] })",
        "any(m)[\"in\"] = { \"t\": \"p\", \"k\": null, \"n\": \"x\", \"s\": \"\", \"l\": [] }",
        "any(t)[0] = 7",
        "any(fs)[0] = \"s\"",
        "any(fs)[0] = [true]\nany(fs)[0][0] = 1",
        "push(any(ts), [1, 2])",
        "any(h)[\"p\"][0] = 3",
        "any(bs)[0] = 1",
    ];
    for write in writes {
        let err = run_expect_err(&format!("{SLOTS}{write}\nprint(\"stored\")\n"));
        assert!(err.contains("Runtime error") && !err.contains("stored\n"), "{write}: {err}");
    }
}

#[test]
fn test_a_fitting_value_stored_through_any_val_into_a_typed_slot_is_read_back() {
    let out = run(&format!(
        r#"{SLOTS}
any(s)["n"] = 7.0
any(s)["s"] = "z"
any(s)["l"] = [2, 3]
any(s)["extra"] = 1
print("${{s["n"] + 1}} ${{s["s"]}} ${{toString(s["l"])}}")
any(t)[0] = "z"
any(t)[1] = 5.0
print("${{t[0]}} ${{t[1] + 1}}")
any(m)["in"] = s
any(m)["in"]["n"] = 9
print("${{s["n"]}}")
"#
    ));
    assert_eq!(out, vec!["8 z [2, 3]", "z 6", "9"]);
}

// A literal is narrower than the slot it is built for and binds no write: a tuple inside another
// takes its positions' declared types, and a literal held as `AnyVal` stays open.
#[test]
fn test_a_literal_type_does_not_bind_a_later_write() {
    let out = run(r#"
import { print } from "std/io"
val m: [[String | Int32, Int32], Int32] = [["ab", 1], 2]
val o = m[0]
o[0] = 5
val l: [String | Int32, Int32][] = [["ab", 1]]
val w: AnyVal = l
w[0][0] = 6
val free: AnyVal = { "k": "a" }
free["k"] = null
print("${m} ${l} ${free}")
"#);
    assert_eq!(out, [r#"[[5, 1], 2] [[6, 1]] {"k": null}"#]);
}

const NAMED_SLOTS: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type Tree = { "v": Int32, "l": Tree | Null }
type U = { "a": Int32 } | { "b": String }
val any = (v: AnyVal): AnyVal => v
val counts: { String: Int32 } = { "a": 1 }
val tree: Tree = { "v": 1, "l": { "v": 2, "l": null } }
val us: U[] = [{ "a": 1 }]
"#;

#[test]
fn test_a_value_no_member_of_a_slot_type_allows_faults_through_any_val() {
    let writes = [
        "any(counts)[\"a\"] = null",
        "any(counts)[\"new\"] = null",
        "any(tree)[\"v\"] = \"text\"",
        "any(tree)[\"l\"] = 5",
        "any(tree)[\"l\"][\"v\"] = \"text\"",
        "push(any(us), { \"a\": \"one\" })",
    ];
    for write in writes {
        let err = run_expect_err(&format!("{NAMED_SLOTS}{write}\nprint(\"stored\")\n"));
        assert!(err.contains("Runtime error") && !err.contains("stored\n"), "{write}: {err}");
    }
}

#[test]
fn test_a_member_of_a_slot_type_is_stored_through_any_val() {
    let out = run(&format!(
        r#"{NAMED_SLOTS}
any(counts)["new"] = 2
any(tree)["l"] = {{ "v": 3, "l": null }}
any(tree)["l"]["l"] = {{ "v": 4, "l": null }}
push(any(us), {{ "b": "two" }})
print("${{counts}} ${{tree}} ${{us}}")
any(tree)["l"] = null
print(tree["l"] == null)
"#
    ));
    assert_eq!(
        out,
        vec![
            r#"{"a": 1, "new": 2} {"v": 1, "l": {"v": 3, "l": {"v": 4, "l": null}}} [{"a": 1}, {"b": "two"}]"#,
            "true"
        ]
    );
}

/// Everyday use of linked records with literal fields: writes reach the record, and a copy made by
/// widening keeps them to itself (#1287, #1288).
#[test]
fn test_linked_records_with_literal_fields_in_everyday_use() {
    let out = run(
        r#"import { print } from "std/io"
import { push } from "std/array"
import { for, map } from "std/iter"
type D = { "s": String, "k": "a" | "b", "in": D | Null }
type W = { "s": String, "k": String, "in": W | Null }
type L = { "id": 1 | 2, "n": Int32, "next": L | Null }
type LW = { "id": Int32, "n": Int32, "next": LW | Null }
type T = { "k": "x" | "y", "kids": T[], "f": Float64 }
val mk = (): D => { "s": "outer long text", "k": "a", "in": { "s": "inner long text", "k": "b", "in": null } }
val d = mk()
d["s"] = "changed text here"
d["k"] = "b"
val i = d["in"]
if i != null then
  i["s"] = "inner changed text"
  i["k"] = "a"
print(d)
val w: W = d
w["k"] = "free"
val wi = w["in"]
if wi != null then wi["k"] = "deep free"
print(d)
print(w)
val l: L = { "id": 1, "n": 5, "next": { "id": 2, "n": 6, "next": null } }
l["n"] = 50
l["id"] = 2
val lw: LW = l
lw["id"] = 99
val ln = lw["next"]
if ln != null then ln["id"] = 98
print(l)
print(lw)
val ds = [mk(), mk()]
ds.for(x => x["s"] = "loop changed text")
ds.push(mk())
ds[2]["k"] = "b"
print(ds)
val t: T = { "k": "x", "kids": [{ "k": "y", "kids": [], "f": 1.5 }], "f": 2.5 }
t["f"] = 3.5
t["kids"][0]["k"] = "x"
t["kids"][0]["f"] = 4.5
print(t)
val m: { String: D } = { "one": mk() }
val md = m["one"]
if md != null then md["s"] = "through the map text"
print(m)
val any: AnyVal = d
if any is D then print("${any["k"]} ${any["s"]}")
val back = D.fromJson(any)
if back is Error then print(back) else print(back["k"])
val g = <X>(x: X): X => x
val gd = g(d)
gd["k"] = "a"
print(d["k"])
"#,
    );
    assert_eq!(
        out,
        [
            r#"{"s": "changed text here", "k": "b", "in": {"s": "inner changed text", "k": "a", "in": null}}"#,
            r#"{"s": "changed text here", "k": "b", "in": {"s": "inner changed text", "k": "a", "in": null}}"#,
            r#"{"s": "changed text here", "k": "free", "in": {"s": "inner changed text", "k": "deep free", "in": null}}"#,
            r#"{"id": 2, "n": 50, "next": {"id": 2, "n": 6, "next": null}}"#,
            r#"{"id": 99, "n": 50, "next": {"id": 98, "n": 6, "next": null}}"#,
            r#"[{"s": "loop changed text", "k": "a", "in": {"s": "inner long text", "k": "b", "in": null}}, {"s": "loop changed text", "k": "a", "in": {"s": "inner long text", "k": "b", "in": null}}, {"s": "outer long text", "k": "b", "in": {"s": "inner long text", "k": "b", "in": null}}]"#,
            r#"{"k": "x", "kids": [{"k": "x", "kids": [], "f": 4.5}], "f": 3.5}"#,
            r#"{"one": {"s": "through the map text", "k": "a", "in": {"s": "inner long text", "k": "b", "in": null}}}"#,
            r#"b changed text here"#,
            r#"b"#,
            r#"a"#,
        ]
    );
}

// The records a chain of field reads passes through are borrowed from the value it starts at.

const CHAIN_SRC: &str = r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { toString } from "std/string"
import { async, await } from "std/async"

type City = { "name": String, "zip": Int32 | Null }
type Address = { "city": City | Null }
type User = { "address": Address | Null }

val make = (i: Int32): User =>
  { "address": if i % 4 == 0 then null else { "city": if i % 3 == 0 then null else { "name": "c${i}", "zip": i } } }

val show = (u: User): String => "${toString(u["address"]["city"]["name"])}/${toString(u["address"]["city"]["zip"])}"

val fixed: User = make(1)
var global: User = make(2)

val roots = (i: Int32) =>
  val param = make(i)
  print(show(param))
  print(toString(make(i)["address"]["city"]["name"]))
  var local = make(i)
  val first = local["address"]["city"]["name"]
  local = make(i + 1)
  print("${toString(first)} ${toString(local["address"]["city"]["name"])}")
  var held = make(i)
  val swap = () =>
    held = make(i + 2)
    return 0
  val before = held["address"]["city"]["name"]
  swap()
  print("${toString(before)} ${toString(held["address"]["city"]["name"])}")
  print("${toString(fixed["address"]["city"]["name"])} ${toString(global["address"]["city"]["name"])}")
  val kept = global["address"]["city"]["name"]
  global = make(i + 3)
  print("${toString(kept)} ${toString(global["address"]["city"]["name"])}")
  val users = [make(i), make(i + 1)]
  users.for(u => print(toString(u["address"]["city"]["name"])))
  val there = async(() => toString(param["address"]["city"]["name"]))
  print(there.await())
  return 0

range(0, 6).for(i => roots(i))
"##;

#[test]
fn test_a_chain_of_field_reads_borrows_the_records_it_passes_through() {
    let plain = run(CHAIN_SRC);
    assert_eq!(&plain[..2], &["null/null", "null"]);
    assert_eq!(run_rc_exact(CHAIN_SRC), plain);
    for env in [&[][..], &[("LIN_UNWIND_PADS", "1")][..]] {
        if let Some(out) = run_asan_case_full_env(CHAIN_SRC, None, true, true, true, env) {
            assert_eq!(out, plain);
        }
    }
    let ir = build_ir(
        r#"import { print } from "std/io"
type Address = { "city": { "zip": Int32 } | Null }
type User = { "address": Address | Null }
val zip = (u: User): Int32 => u["address"]["city"]["zip"] ?? 1
print(zip({ "address": null }))
"#,
    );
    let body = ir_function(&ir, "zip");
    assert!(!body.contains("rcret") && !body.contains("srel_"), "an intermediate record was counted:\n{body}");
}

// The last value of a chain is borrowed too when nothing keeps it.

const CHAIN_LAST_SRC: &str = r##"import { print } from "std/io"
import { range, for } from "std/iter"
import { toString } from "std/string"
import { async, await } from "std/async"

type Leaf = { "name": String | Null, "id": String | Int32, "tags": String[] | Null }
type Node = { "leaf": Leaf | Null }
type Root = { "node": Node | Null }

val make = (i: Int32): Root =>
  { "node": if i % 4 == 0 then null else { "leaf": if i % 4 == 1 then null else { "name": "c${i}", "id": if i % 2 == 0 then "s${i}" else i, "tags": ["t${i}"] } } }

val fallback = (i: Int32): String => "d${i}"

val roots = (i: Int32) =>
  val r = make(i)
  print("${r["node"]["leaf"]["name"] == "c2"} ${r["node"]["leaf"] != null} ${r["node"]["leaf"]["tags"] != null}")
  print("${make(i)["node"]["leaf"]["name"] == "c3"} ${r["node"]["leaf"]["id"] is String}")
  if r["node"]["leaf"]["name"] != null then print("named") else print("unnamed")
  print(r["node"]["leaf"]["name"] ?? "none")
  print(r["node"]["leaf"]["name"] ?? fallback(i))
  print(toString(r["node"]["leaf"]["id"] ?? 7))
  var held = make(i)
  val swap = (): String =>
    held = make(i + 2)
    return "swapped"
  print(held["node"]["leaf"]["name"] ?? swap())
  val kept = () => held["node"]["leaf"]["name"]
  print(toString(kept()))
  val divide = async(() => if make(i)["node"]["leaf"]["name"] == "c2" then 10 % (i - i) else 0)
  print("${divide.await() is Error}")
  return 0

range(0, 6).for(i => roots(i))
"##;

#[test]
fn test_the_last_value_of_a_chain_is_borrowed_when_nothing_keeps_it() {
    let plain = run(CHAIN_LAST_SRC);
    assert_eq!(&plain[..3], &["false false false", "false false", "unnamed"]);
    assert_eq!(run_rc_exact(CHAIN_LAST_SRC), plain);
    for env in [&[][..], &[("LIN_UNWIND_PADS", "1")][..]] {
        if let Some(out) = run_asan_case_full_env(CHAIN_LAST_SRC, None, true, true, true, env) {
            assert_eq!(out, plain);
        }
    }
    let ir = build_ir(
        r#"import { print } from "std/io"
type Leaf = { "name": String | Null }
type Root = { "leaf": Leaf | Null }
val same = (r: Root): Boolean => r["leaf"]["name"] == "a"
print("${same({ "leaf": null })}")
"#,
    );
    let body = ir_function(&ir, "same");
    assert!(!body.contains("lin_tagged_retain") && !body.contains("lin_string_retain") && !body.contains("rcret"), "the value was counted:\n{body}");
}

/// Types that name themselves through a list, map or tuple, and a value of the first.
const RECURSIVE_SLOTS: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type R = { "a": Int32, "kids": R[], "m": { String: R }, "t": [R, Int32][], "u": (R | String)[], "bs": B[] }
type B = { "n": Int32, "rs": R[] }
val leaf = (a: Int32): R => { "a": a, "kids": [], "m": {}, "t": [], "u": [], "bs": [] }
val r = leaf(1)
r["kids"] = [leaf(2)]
"#;

/// `WRONG` stands for a value two or three levels below the slot written.
const RECURSIVE_WRITES: [&str; 10] = [
    r#"x["kids"] = [{ "a": 9, "kids": [BAD], "m": {}, "t": [], "u": [], "bs": [] }]"#,
    r#"x["kids"].push({ "a": 9, "kids": [BAD], "m": {}, "t": [], "u": [], "bs": [] })"#,
    r#"x["kids"][0] = { "a": 9, "kids": [BAD], "m": {}, "t": [], "u": [], "bs": [] }"#,
    r#"x["kids"][0]["kids"] = [{ "a": 9, "kids": [BAD], "m": {}, "t": [], "u": [], "bs": [] }]"#,
    r#"x["m"] = { "k": { "a": 9, "kids": [], "m": { "j": BAD }, "t": [], "u": [], "bs": [] } }"#,
    r#"x["m"]["k"] = { "a": 9, "kids": [BAD], "m": {}, "t": [], "u": [], "bs": [] }"#,
    r#"x["t"] = [[{ "a": 9, "kids": [], "m": {}, "t": [[BAD, 1]], "u": [], "bs": [] }, 3]]"#,
    r#"x["u"] = ["s", { "a": 9, "kids": [], "m": {}, "t": [], "u": [BAD], "bs": [] }]"#,
    r#"x["bs"] = [{ "n": 1, "rs": [{ "a": 2, "kids": [], "m": {}, "t": [], "u": [], "bs": [{ "n": 3, "rs": [BAD] }] }] }]"#,
    r#"var k: AnyVal = BAD
  k["kids"] = [k]
  x["kids"] = [k]"#,
];

fn recursive_write(write: &str, a: &str) -> String {
    let value = format!(r#"{{ "a": {a}, "kids": [], "m": {{}}, "t": [], "u": [], "bs": [] }}"#);
    format!(
        "{RECURSIVE_SLOTS}val put = (x: AnyVal): Null =>\n  {}\n  return null\nput(r)\nprint(\"stored\")\n",
        write.replace("BAD", &value)
    )
}

/// #1307: a wrong value anywhere inside what is written into a recursive slot faults.
#[test]
fn test_a_wrong_value_deep_inside_a_recursive_slot_faults() {
    for write in RECURSIVE_WRITES {
        let err = run_expect_err(&recursive_write(write, "\"text\""));
        assert!(err.contains("Runtime error") && !err.contains("stored\n"), "{write}: {err}");
    }
}

/// #1307: the same writes of values of the type are stored, also one that holds itself.
#[test]
fn test_a_value_of_the_type_is_written_into_a_recursive_slot() {
    for write in RECURSIVE_WRITES {
        assert_eq!(run(&recursive_write(write, "4")), ["stored"], "{write}");
    }
}

/// #1307: a record laid out like the slot's type but listing something else, or lacking a field, is
/// not of the type.
#[test]
fn test_a_lookalike_value_is_not_written_into_a_recursive_slot() {
    let writes = [
        ("val s: S = { \"a\": 2, \"kids\": [\"no\"] }", "[s]"),
        ("", "[{ \"a\": 4 }]"),
    ];
    for (decl, value) in writes {
        let err = run_expect_err(&format!(
            r#"import {{ print }} from "std/io"
type R = {{ "a": Int32, "kids": R[] }}
type S = {{ "a": Int32, "kids": String[] }}
{decl}
val put = (x: AnyVal, v: AnyVal): Null =>
  x["kids"] = v
  return null
val r: R = {{ "a": 1, "kids": [] }}
put(r, {value})
print("stored")
"#
        ));
        assert!(err.contains("Runtime error") && !err.contains("stored\n"), "{value}: {err}");
    }
}

// #1253: a record held as a map is copied where it goes into a record type with other field types.
const HELD_AS_MAP: &str = r#"
import { print } from "std/io"
type Q = { "t": "q" }
type S = { "n": Int32 }
type M = { "t": "p", "k": UM | Null, "n": Int32 }
type UM = M | Q
type N = { "t": "p", "k": UN | Null, "s": S, "m": M, "n": Int32 }
type UN = N | Q
type S2 = { "n": Int32 | String }
type M2 = { "t": "p", "k": UM | Null, "n": Int32 | String }
type W = { "t": "p", "k": UN | Null, "s": S2, "m": M2, "n": Int32 | String }
type HN = { "h": N, "o": N }
type HW = { "h": W, "o": N }
val s: S = { "n": 4 }
val m: M = { "t": "p", "k": null, "n": 3 }
val a: N = { "t": "p", "k": null, "s": s, "m": m, "n": 5 }
val poke = (w: W): Null =>
  w["n"] = "boom"
  w["s"]["n"] = "s"
  w["m"]["n"] = "m"
  print("${w["n"]} ${w["s"]["n"]} ${w["m"]["n"]}")
  return null
val show = (): Null =>
  print("${a["n"] + 1} ${a["s"]["n"] + 1} ${a["m"]["n"] + 1}")
  return null
"#;

#[test]
fn test_a_map_held_record_converted_to_other_field_types_is_a_copy_at_every_depth() {
    let writes = "w[\"n\"] = \"boom\"\nw[\"s\"][\"n\"] = \"s\"\nw[\"m\"][\"n\"] = \"m\"\nprint(\"${w[\"n\"]} ${w[\"s\"][\"n\"]} ${w[\"m\"][\"n\"]}\")\nshow()\n";
    let sites = [
        "val w: W = a\n",
        "val l: W[] = [a]\nval w = l[0]\n",
        "val h: HW = { \"h\": a, \"o\": a }\nval w = h[\"h\"]\n",
        "val h: HN = { \"h\": a, \"o\": a }\nval g: HW = h\nval w = g[\"h\"]\n",
    ];
    for site in sites {
        assert_eq!(run(&format!("{HELD_AS_MAP}{site}{writes}")), vec!["boom s m", "6 5 4"], "{site}");
    }
    let nullable = "val o: N | Null = a\nval g: W | Null = o\nif g != null then\n  poke(g)\nshow()\n";
    assert_eq!(run(&format!("{HELD_AS_MAP}{nullable}")), vec!["boom s m", "6 5 4"]);
}

#[test]
fn test_a_map_held_record_bound_to_its_own_type_is_the_same_record() {
    let out = run(&format!(
        r#"{HELD_AS_MAP}
val x: N = a
val u: UN | Null = a
x["n"] = 7
show()
"#
    ));
    assert_eq!(out, vec!["8 5 4"]);
}

// Literal field types are erased from the types of expressions but not from the bodies of names: the
// two spellings are one record type.
#[test]
fn test_a_map_held_record_with_literal_fields_is_the_same_record_however_its_type_is_spelled() {
    for tag in [r#""x" | "y""#, "1 | 2", "Tag", r#"("x" | "y")[]"#, r#""x" | "y" | Null"#] {
        let value = match tag {
            "1 | 2" => "1",
            r#"("x" | "y")[]"# => r#"["x"]"#,
            _ => r#""x""#,
        };
        let out = run(&format!(
            r#"
import {{ print }} from "std/io"
type Tag = "x" | "y"
type E = {{ "n": Int32, "tag": {tag}, "in": E[] | E | String }}
val write = (e: E): Null =>
  val l = e["in"]
  match l
    is E =>
      val k: E = l
      k["n"] = 31
    else => null
val e: E = {{ "n": 2, "tag": {value}, "in": {{ "n": 3, "tag": {value}, "in": "end" }} }}
write(e)
match e["in"]
  is E => print(e["n"])
  else => print("other")
val l = e["in"]
match l
  is E => print(l["n"])
  else => print("other")
"#
        ));
        assert_eq!(out, vec!["2", "31"], "{tag}");
    }
}

#[test]
fn test_a_map_held_record_converted_from_a_literal_field_to_its_base_type_is_a_copy() {
    let out = run(r#"
import { print } from "std/io"
type D = { "n": Int32, "tag": "x" | "y", "in": D | Int32 }
type W = { "n": Int32, "tag": String, "in": W | Int32 }
val d: D = { "n": 1, "tag": "x", "in": 2 }
val w: W = d
w["tag"] = "zz"
print(d["tag"])
print(w["tag"])
"#);
    assert_eq!(out, vec!["x", "zz"]);
}

#[test]
fn test_a_call_that_writes_a_copied_map_held_record_is_refused() {
    for program in ["poke(a)\n", "val g = (): W => return a\nval w = g()\nw[\"n\"] = 1\n"] {
        let err = run_expect_err(&format!("{HELD_AS_MAP}{program}"));
        assert!(err.contains("cop"), "{program}: {err}");
    }
}

#[test]
fn test_a_sum_typed_value_converted_to_other_field_types_is_not_copied_as_a_map() {
    let out = run(
        r#"
import { print } from "std/io"
type Q = { "t": "q" }
type N = { "t": "p", "k": UN | Null, "n": Int32 }
type UN = N | Q
type W = { "t": "p", "k": UW | Null, "n": Int32 | String }
type UW = W | Q
val a: N = { "t": "p", "k": null, "n": 5 }
val u: UN = a
val v: UW = u
if v is W then
  print("${v["n"]}")
"#,
    );
    assert_eq!(out, vec!["5"]);
}

// A sum's variants are not records held as maps: a variant going into the sum, `Sum | Null` or
// `Sum | String` keeps every field, wherever it is put.
#[test]
fn test_a_variant_converted_into_its_sum_keeps_every_field() {
    let out = run(r#"
import { print } from "std/io"
type Leaf = { "type": "leaf", "n": Int32 }
type Node = { "type": "node", "left": Tree | Null, "n": Int32 }
type Tree = Leaf | Node
val leaf: Tree = { "type": "leaf", "n": 3 }
val v: Node = { "type": "node", "left": leaf, "n": 1 }
val field: { "t": Tree | Null } = { "t": { "type": "node", "left": leaf, "n": 1 } }
val nested: { "a": { "t": Tree } } = { "a": { "t": { "type": "node", "left": { "type": "node", "left": leaf, "n": 2 }, "n": 1 } } }
val other: { "t": Tree | String } = { "t": v }
val tup: [Tree | Null, Int32] = [v, 0]
val list: { "t": Tree | Null }[] = [{ "t": { "type": "node", "left": leaf, "n": 1 } }]
val map: { String: { "t": Tree | Null } } = { "k": { "t": v } }
val give = (): { "t": Tree | Null } => { "t": { "type": "node", "left": leaf, "n": 1 } }
val take = (c: { "t": Tree | Null }): Null => print(c)
val spread: { "t": Tree | Null } = { ...field }
print(field)
print(nested)
print(other)
print(tup)
print(list)
print(map)
print(give())
take({ "t": v })
print(spread)
"#);
    let node = r#"{"type": "node", "left": {"type": "leaf", "n": 3}, "n": 1}"#;
    let inner = r#"{"type": "node", "left": {"type": "leaf", "n": 3}, "n": 2}"#;
    let held = format!(r#"{{"t": {node}}}"#);
    assert_eq!(
        out,
        [
            held.clone(),
            format!(r#"{{"a": {{"t": {{"type": "node", "left": {inner}, "n": 1}}}}}}"#),
            held.clone(),
            format!("[{node}, 0]"),
            format!("[{held}]"),
            format!(r#"{{"k": {held}}}"#),
            held.clone(),
            held.clone(),
            held,
        ]
    );
}

// A record that reaches itself only through `| Null` is packed, not held as a map.
#[test]
fn test_a_packed_self_referencing_record_converted_to_other_field_types_is_converted_at_every_depth() {
    for (from, to, value, shown) in [
        (r#""s": String, "#, "", r#""s": "x", "#, ""),
        (r#""t": "x" | "y", "#, r#""t": String, "#, r#""t": "x", "#, r#""t": "x", "#),
        (r#""t": 1 | 2, "#, r#""t": Int32, "#, r#""t": 1, "#, r#""t": 1, "#),
        (r#""t": Int32, "#, r#""t": Int32 | String, "#, r#""t": 1, "#, r#""t": 1, "#),
    ] {
        let out = run(&format!(
            r#"
import {{ print }} from "std/io"
type D = {{ "n": Int32, {from}"in": D | Null }}
type W = {{ "n": Int32, {to}"in": W | Null }}
val d: D = {{ "n": 1, {value}"in": {{ "n": 2, {value}"in": null }} }}
val h: {{ "h": W }} = {{ "h": d }}
val w = h["h"]
w["n"] = 77
val i = w["in"]
if i != null then
  val s: W = i
  s["n"] = 88
print(w)
"#
        ));
        let expected = format!(r#"{{"n": 77, {shown}"in": {{"n": 88, {shown}"in": null}}}}"#);
        if shown.is_empty() {
            assert!(out[0].starts_with(r#"{"n": 77, "#) && out[0].contains(r#""n": 88"#), "{out:?}");
        } else {
            assert_eq!(out, vec![expected], "{from}");
        }
    }
}

#[test]
fn test_a_map_held_record_converted_through_every_holder_is_a_copy_only_when_its_fields_change() {
    for (holder, value) in [("{N} | Int32", "7"), ("[{N}, Int32] | Int32", "7")] {
        for (from, to, copied) in [("Int32", "Int32", false), ("Int32", "Int32 | String", true)] {
            let field = |name: &str| holder.replace("{N}", name);
            let out = run(&format!(
                r#"
import {{ print }} from "std/io"
type D = {{ "n": Int32, "x": {from}, "in": {} }}
type W = {{ "n": Int32, "x": {to}, "in": {} }}
val d: D = {{ "n": 1, "x": 1, "in": {value} }}
val h: {{ "h": W }} = {{ "h": d }}
val w = h["h"]
w["n"] = 77
print(w["n"])
print(d["n"])
"#,
                field("D"),
                field("W"),
            ));
            assert_eq!(out, vec!["77", if copied { "1" } else { "77" }], "{holder} {from} {to}");
        }
    }
}

#[test]
fn test_a_callee_that_only_reads_takes_a_map_held_record_of_other_field_types() {
    let out = run(r#"
import { print } from "std/io"
type D = { "n": Int32, "x": "x" | "y", "in": D | Int32 }
type W = { "n": Int32, "x": String, "in": W | Int32 }
val show = (w: W): Null =>
  print("${w["n"]} ${w["x"]}")
  return null
val d: D = { "n": 1, "x": "x", "in": 7 }
show(d)
"#);
    assert_eq!(out, vec!["1 x"]);
}

#[test]
fn test_a_refused_call_on_a_map_held_record_names_the_differing_field_and_a_type_that_shares() {
    let program = |param: &str| {
        format!(
            r#"
import {{ print }} from "std/io"
type D = {{ "n": Int32, "x": "x" | "y", "in": D | Int32 }}
type W = {{ "n": Int32, "x": String, "in": W | Int32 }}
val poke = (w: {param}): Null =>
  w["n"] = 77
  return null
val d: D = {{ "n": 1, "x": "x", "in": 7 }}
poke(d)
print(d["n"])
"#
        )
    };
    let err = run_expect_err(&program("W"));
    assert!(err.contains("differs from `D` in `x`, `in`") && err.contains(r#"`w: { "n": Int32, "x": String }`"#), "{err}");
    assert_eq!(run(&program(r#"{ "n": Int32, "x": String }"#)), vec!["77"]);
}

// Each way a record can hold itself: the copy holds itself the same way, and the source is left alone.
// It is read through `AnyVal`, as `is` walks a value without end where it holds itself, and the
// references are broken again at the end, as a record that contains itself is never freed.
#[test]
fn test_a_map_held_record_that_contains_itself_is_copied_keeping_its_identity() {
    for (holder, store, read) in [
        ("{N} | Int32", r#"d["s"] = d"#, r#"["s"]"#),
        ("{N} | String | Null", r#"d["s"] = d"#, r#"["s"]"#),
    ] {
        let d_holder = holder.replace("{N}", "D");
        let w_holder = holder.replace("{N}", "W");
        let end = if holder.ends_with("Null") { "null" } else { "7" };
        let out = run(&format!(
            r#"
import {{ print }} from "std/io"
type D = {{ "n": Int32, "x": Int32, "s": {d_holder}, "in": D | Int32 }}
type W = {{ "n": Int32, "x": Int32 | String, "s": {w_holder}, "in": W | Int32 }}
val d: D = {{ "n": 1, "x": 2, "s": {end}, "in": 7 }}
{store}
val w: W = d
val v: W = d
w["n"] = 9
val a: AnyVal = w
val b: AnyVal = v
print("${{a{read}["n"]}} ${{d["n"]}} ${{b{read}["n"]}}")
a["s"] = {end}
b["s"] = {end}
d["s"] = {end}
"#
        ));
        assert_eq!(out, vec!["9 1 1"], "{holder} {store}");
    }
}

// A tagged union inside a map-held record is held to the other type's spelling of it, also where it
// is the only thing that differs and where it holds itself.
#[test]
fn test_a_tagged_union_inside_a_map_held_record_is_copied_to_a_wider_type() {
    for leaf in ["Int32", "Null"] {
        for (build, expected) in [
            (r#"val x: S = { "k": "a", "n": 1, "in": { "k": "b" } }
val h: H = { "g": x }"#, "1"),
            (r#"val x: S = { "k": "a", "n": 1, "in": { "k": "b" } }
val y: S = { "k": "a", "n": 2, "in": x }
val h: H = { "g": y }"#, "2"),
            (r#"val x: S = { "k": "a", "n": 1, "in": { "k": "b" } }
if x is A then x["in"] = x
val h: H = { "g": x }"#, "1"),
        ] {
            for holder in ["S", "S | Null"] {
                let wide = holder.replace('S', "T");
                let out = run(&format!(
                    r#"
import {{ print }} from "std/io"
type A = {{ "k": "a", "n": Int32, "in": S | {leaf} }}
type S = A | {{ "k": "b" }}
type TA = {{ "k": "a", "n": Int32 | String, "in": T | {leaf} }}
type T = TA | {{ "k": "b" }}
type H = {{ "g": {holder} }}
type HT = {{ "g": {wide} }}
{build}
val w: HT = h
val g = w["g"]
if g is TA then g["n"] = "text"
val o = h["g"]
if o is A then print(o["n"])
if g is TA then print(g["n"])
"#
                ));
                assert_eq!(out, vec![expected, "text"], "{leaf} {holder} {build}");
            }
        }
    }
}

// Read through `AnyVal`: `is` walks a shared record once for every path to it.
#[test]
fn test_a_map_held_record_shared_along_many_paths_is_copied_once() {
    for leaf in ["", r#""x": Int32 | String, "#] {
        let out = run(&format!(
            r#"
import {{ print }} from "std/io"
type D = {{ "n": Int32, "x": Int32, "l": D | Int32, "r": D | Int32 }}
type W = {{ "n": Int32, {leaf}"l": W | Int32, "r": W | Int32 }}
val build = (depth: Int32): D =>
  if depth == 0 then return {{ "n": 0, "x": 0, "l": 0, "r": 0 }}
  val below = build(depth - 1)
  return {{ "n": depth, "x": 0, "l": below, "r": below }}
val d: D = build(25)
val w: W = d
val a: AnyVal = w
a["l"]["n"] = 99
print("${{a["r"]["n"]}}")
val c: AnyVal = d
print("${{c["l"]["n"]}}")
"#
        ));
        assert_eq!(out, vec!["99", "24"], "{leaf}");
    }
}

// A record built from a narrower literal is re-projected through its nullable records as well, so a
// wider declared field is held the way it is read.

const NESTED_PROJECTION_SRC: &str = r##"import { print } from "std/io"
import { range, map, flatMap, filter, reduce, for } from "std/iter"
type City = { "name": String | Null, "id": String | Int32 }
type User = { "city": City | Null }
type Deep = { "a": { "u": User | Null } | Null }
type Either = { "c": City | String }
type Two = { "c": City | Null, "d": City }

val city = (i: Int32) => { "name": "c${i}", "id": "s${i}" }
val user = (i: Int32) => { "city": if i == 0 then null else city(i) }
val deep = (i: Int32) => { "a": if i == 0 then null else { "u": if i == 9 then null else user(i) } }
val either = (i: Int32) => { "c": if i == 0 then "none" else city(i) }
val two = (i: Int32) => { "c": if i == 0 then null else city(i), "d": city(i) }
val empty = (i: Int32) => { "city": if i == 99 then city(i) else null }

val users: User[] = range(1, 3).map(user)
print("${users[0]["city"]["name"] == "c1"} ${users[1]["city"]["id"] == "s2"}")
print(users)
val deeps: Deep[] = range(1, 3).map(deep)
print("${deeps[0]["a"]["u"]["city"]["name"] == "c1"}")
print(deeps)
val eithers: Either[] = range(1, 3).map(either)
val e = eithers[0]["c"]
match e
  is String => print(e)
  else => print("${e["name"] == "c1"}")
print(eithers)
val twos: Two[] = range(1, 3).map(two)
print("${twos[0]["c"]["name"] == "c1"} ${twos[1]["d"]["name"] == "c2"}")
val empties: User[] = range(1, 3).map(empty)
print("${empties[0]["city"]["name"] == null}")
print(empties)
val flat: User[] = range(1, 3).flatMap(i => [user(i)])
print("${flat[0]["city"]["name"] == "c1"}")
val fn: (Int32) => Deep = deep
print("${fn(1)["a"]["u"]["city"]["name"] == "c1"}")
val apply = (f: (Int32) => User, i: Int32): User => f(i)
print("${apply(user, 1)["city"]["name"] == "c1"} ${apply(user, 0)["city"]["name"] == null}")
range(0, 200).for(r =>
  val again: User[] = range(0, 3).map(user)
  if again[1]["city"]["name"] != "c1" then print("bad"))
print("done")
val pick = (i: Int32) => { "city": if i == 0 then null else { "name": "o${i}", "id": "y" } }
val literal: User[] = range(1, 3).map(i => { "city": if i == 0 then null else { "name": "l${i}", "id": i } })
print("${literal[0]["city"]["name"] == "l1"} ${literal[1]["city"]["id"] == 2}")
val g: (Int32) => User = pick
print("${g(1)["city"]["name"] == "o1"}")
"##;

#[test]
fn test_a_projected_record_reprojects_its_nullable_records() {
    let out = run(NESTED_PROJECTION_SRC);
    assert!(out.iter().all(|l| !l.contains("false") && !l.contains("[object]") && l != "bad"), "{out:?}");
    assert_eq!(run_rc_exact(NESTED_PROJECTION_SRC), out);
    if let Some(checked) = run_asan_case_full(NESTED_PROJECTION_SRC, None, true, true, true) {
        assert_eq!(checked, out);
    }
}

const LITERAL_SLOTS: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type D = { "one": "x", "o": "p" | Null, "n": 3, "l": "q"[], "m": { String: "r" } }
val any = (v: AnyVal): AnyVal => v
val d: D = { "one": "x", "o": null, "n": 3, "l": ["q"], "m": {} }
"#;

/// #1290: a write through AnyVal or a generic is held to a literal type.
#[test]
fn test_a_value_that_is_not_the_literal_faults_through_any_val() {
    let writes = [
        "any(d)[\"one\"] = \"z\"",
        "any(d)[\"o\"] = \"z\"",
        "any(d)[\"n\"] = 7",
        "push(any(d)[\"l\"], \"z\")",
        "any(d)[\"m\"][\"k\"] = \"z\"",
        "val poke = <T>(x: T): Null =>\n  var y = x\n  y[\"one\"] = \"z\"\n  return null\npoke(d)",
    ];
    for write in writes {
        let err = run_expect_err(&format!("{LITERAL_SLOTS}{write}\nprint(\"stored\")\n"));
        assert!(err.contains("Runtime error") && !err.contains("stored\n"), "{write}: {err}");
    }
}

#[test]
fn test_the_literal_is_written_through_any_val() {
    let out = run(&format!(
        r#"{LITERAL_SLOTS}
any(d)["one"] = "x"
any(d)["o"] = "p"
any(d)["n"] = 3
push(any(d)["l"], "q")
any(d)["m"]["k"] = "r"
print(d)
any(d)["o"] = null
print(d["o"] == null)
"#
    ));
    assert_eq!(out, vec![r#"{"one": "x", "o": "p", "n": 3, "l": ["q", "q"], "m": {"k": "r"}}"#, "true"]);
}

const UNNAMED_RECORDS: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type T = { "v": Int32, "l": T | Null }
val any = (v: AnyVal): AnyVal => v
val t: T = { "v": 1, "l": null }
val x: { "xs": String[], "m": { String: Int32 }, "a": Int32, "t": T } = { "xs": ["a"], "m": { "a": 1 }, "a": 1, "t": t }
var y = { "a": 1, "t": t }
"#;

/// #1291: a record binds its field types whether named, written inline or inferred, also one that
/// holds a recursive value.
#[test]
fn test_an_unnamed_record_holding_a_recursive_value_checks_writes_through_any_val() {
    let writes = [
        "push(any(x)[\"xs\"], 1)",
        "any(x)[\"m\"][\"b\"] = \"s\"",
        "any(x)[\"a\"] = \"s\"",
        "any(x)[\"t\"] = \"s\"",
        "any(y)[\"a\"] = \"s\"",
        "any(y)[\"t\"] = 5",
    ];
    for write in writes {
        let err = run_expect_err(&format!("{UNNAMED_RECORDS}{write}\nprint(\"stored\")\n"));
        assert!(err.contains("Runtime error") && !err.contains("stored\n"), "{write}: {err}");
    }
}

#[test]
fn test_values_of_the_type_are_written_into_an_unnamed_record_through_any_val() {
    let out = run(&format!(
        r#"{UNNAMED_RECORDS}
push(any(x)["xs"], "b")
any(x)["m"]["b"] = 2
any(x)["a"] = 3
any(x)["t"] = {{ "v": 2, "l": null }}
any(y)["a"] = 4
print(x)
print(y)
"#
    ));
    assert_eq!(
        out,
        vec![
            r#"{"xs": ["a", "b"], "m": {"a": 1, "b": 2}, "a": 3, "t": {"v": 2, "l": null}}"#,
            r#"{"a": 4, "t": {"v": 1, "l": null}}"#
        ]
    );
}

/// A chain of 200,000 untyped links, far more than a walk by recursion fits on one stack.
const DEEP_CHAIN: &str = r#"
import { print } from "std/io"
import { for, range } from "std/iter"
type L = { "v": Int32, "next": L | Null }
val build = (n: Int32): AnyVal =>
  var c: AnyVal = { "v": 0, "next": null }
  range(1, n).for(i =>
    c = { "v": i, "next": c }
  )
  return c
"#;

/// #1313: dropping, writing, testing and converting a long chain do not overflow the stack.
#[test]
fn test_a_long_chain_is_dropped_written_tested_and_converted() {
    let uses = [
        ("val run = (): Null =>\n  val c = build(200000)\n  print(c[\"v\"])\n  return null\nrun()", "199999"),
        (
            "val put = (x: AnyVal): Null =>\n  x[\"next\"] = build(200000)\n  return null\nval l: L = { \"v\": 1, \"next\": null }\nput(l)\nprint(l[\"v\"])",
            "1",
        ),
        ("val c = build(200000)\nif c is L then print(\"is\")", "is"),
        ("val l = L.fromJson(build(200000))\nif l is L then print(l[\"v\"])", "199999"),
        (
            "type W = { \"v\": Int32, \"next\": AnyVal }\nval run = (): Null =>\n  var w: W = { \"v\": 0, \"next\": null }\n  range(1, 200000).for(i =>\n    w = { \"v\": i, \"next\": w }\n  )\n  print(w[\"v\"])\n  return null\nrun()",
            "199999",
        ),
        (
            "val run = (): Null =>\n  var c: AnyVal = []\n  range(1, 200000).for(i =>\n    c = [c]\n  )\n  return null\nrun()\nprint(\"dropped\")",
            "dropped",
        ),
    ];
    for (body, want) in uses {
        assert_eq!(run(&format!("{DEEP_CHAIN}{body}\n")), [want], "{body}");
    }
}

/// Millions of records, lists and maps one inside another are released on a thread with a small stack.
#[test]
fn test_millions_of_nested_values_are_dropped_on_a_worker() {
    let nest = [
        "var c: AnyVal = []\n  range(1, 3000000).for(i =>\n    c = [c]\n  )",
        "var c: AnyVal = {}\n  range(1, 3000000).for(i =>\n    c = { \"next\": c }\n  )",
        "val c = build(3000000)",
    ];
    for build in nest {
        let body = format!(
            "import {{ async, await }} from \"std/async\"\nval work = (): Int32 =>\n  {build}\n  return 1\nval r = await(async(work))\nprint(r)"
        );
        assert_eq!(run(&format!("{DEEP_CHAIN}{body}\n")), ["1"], "{build}");
    }
}

/// #1318: testing a value that holds itself ends.
#[test]
fn test_is_on_a_union_value_that_holds_itself_ends() {
    let out = run(
        r#"import { print } from "std/io"
type A = { "n": Int32, "b": B | Null }
type B = { "s": Int32, "a": A | Null }
type Other = { "o": Int32 }
val v1: B = { "s": 6, "a": null }
val u: B | Other = v1
v1["a"] = { "n": 1, "b": v1 }
if u is B then print("is B")
val w: AnyVal = v1
if w is B then print("any is B")
"#,
    );
    assert_eq!(out, ["is B", "any is B"]);
}

/// A copy of a map that holds itself cannot be made, so writing one into a record slot faults.
#[test]
fn test_a_map_that_holds_itself_is_not_copied_into_a_record() {
    let err = run_expect_err(
        r#"import { print } from "std/io"
type L = { "v": Int32, "next": L | Null }
val put = (x: AnyVal): Null =>
  var c: AnyVal = { "v": 2, "next": null }
  c["next"] = c
  x["next"] = c
  return null
val l: L = { "v": 1, "next": null }
put(l)
print("stored")
"#,
    );
    assert!(err.contains("contains itself") && !err.contains("stored\n"), "{err}");
}

/// A ring of `len` links, reached through `n - 1` more.
const RING: &str = r#"
import { print } from "std/io"
import { for, range } from "std/iter"
import { async, await } from "std/async"
type L = { "v": Int32, "next": L | Null }
val ring = (n: Int32, len: Int32): AnyVal =>
  val first: AnyVal = { "v": 0, "next": null }
  var c = first
  range(1, len).for(i =>
    c = { "v": i, "next": c }
  )
  first["next"] = c
  range(1, n).for(i =>
    c = { "v": i, "next": c }
  )
  return c
"#;

#[test]
fn test_a_ring_of_any_length_is_tested_and_refused_a_copy() {
    for len in [1, 2, 13, 1000] {
        let out = run(&format!(
            r#"{RING}
val c = ring(1, {len})
if c is L then print("is")
if L.fromJson(c) is L then print("decoded") else print("refused")
"#
        ));
        assert_eq!(out, ["is", "refused"], "{len}");
        let err = run_expect_err(&format!(
            r#"{RING}
val put = (x: AnyVal): Null =>
  x["next"] = ring(1, {len})
  return null
val l: L = {{ "v": 1, "next": null }}
put(l)
"#
        ));
        assert!(err.contains("contains itself"), "{len}: {err}");
    }
}

/// A fault raised many stacks into a walk reaches the async boundary with its message, and the next
/// deep walk starts afresh.
#[test]
fn test_a_fault_deep_in_a_walk_is_caught_at_an_async_boundary() {
    let out = run(&format!(
        r#"{RING}
val narrow = (c: AnyVal): Int32 =>
  if c is L then
    val l: L = c
    return l["v"]
  return 0
val chain = (n: Int32): AnyVal =>
  var c: AnyVal = {{ "v": 0, "next": null }}
  range(1, n).for(i =>
    c = {{ "v": i, "next": c }}
  )
  return c
// A ring is never freed, so it is held where that is no leak.
val held: AnyVal = ring(5000, 3)
print(await(async(() => narrow(held))))
print(narrow(chain(50000)))
print(await(async(() => narrow(chain(50000)))))
"#
    ));
    assert_eq!(
        out,
        [r#"{"type": "error", "message": "a value that contains itself cannot be copied into a record"}"#, "49999", "49999"]
    );
}

#[test]
fn test_a_fault_deep_in_a_walk_fails_one_std_test_case() {
    let (passed, report) = run_test_human(&format!(
        r#"{RING}
import {{ expect, toBe, test, suite, run }} from "std/test"
val narrow = (c: AnyVal): Int32 =>
  if c is L then
    val l: L = c
    return l["v"]
  return 0
run([suite("deep", [
  test("faults", () => return [expect(narrow(ring(5000, 3))).toBe(0)]),
  test("after", () => return [expect(ring(5000, 3) is L).toBe(true)])
])])
"#
    ));
    assert!(!passed, "{report}");
    assert!(report.contains("contains itself") && report.contains("1 failed, 1 passed"), "{report}");
}

/// With no address space left for another stack, a deep walk ends in a fault.
#[cfg(target_os = "linux")]
#[test]
fn test_no_memory_for_another_stack_is_a_fault() {
    let fixture = write_test_fixture(&format!(
        "{DEEP_CHAIN}val c = build(200000)\nif c is L then print(\"is\")\n"
    ));
    let bin = fixture.with_extension("bin");
    // AddressSanitizer cannot start under an address-space limit.
    let build = lin_cmd()
        .env_remove("LIN_SANITIZE")
        .args(["build", fixture.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(build.status.success(), "{}", String::from_utf8_lossy(&build.stderr));
    let out = Command::new("sh").args(["-c", "ulimit -v 100000; exec \"$0\""]).arg(&bin).output().unwrap();
    let _ = fs::remove_file(&fixture);
    let _ = fs::remove_file(&bin);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.code() == Some(1) && stderr.contains("out of memory for the stack"), "{:?} {stderr}", out.status);
}

/// A recursive record with a field no sealed record holds (`D[] | D`) is a map, so a
/// `D | Null` field elsewhere is not a record pointer, however the two are declared (#1308).
#[test]
fn test_reference_to_a_boxed_recursive_record_in_either_declaration_order() {
    let holders = [
        ("B[]", r#"[{ "back": a }]"#, r#"b["links"][0]["back"]"#),
        ("[B, Int32]", r#"[{ "back": a }, 1]"#, r#"b["links"][0]["back"]"#),
        ("B", r#"{ "back": a }"#, r#"b["links"]["back"]"#),
    ];
    for (holder, value, read) in holders {
        let empty = match holder {
            "B[]" => "[]",
            "B" => r#"{ "back": null }"#,
            _ => r#"[{ "back": null }, 0]"#,
        };
        for kids in ["D[] | D | Null", "D[] | Null"] {
            let none = if kids.ends_with("Null") { "null" } else { r#""none""# };
            let b = r#"type B = { "back": D | Null }"#.to_string();
            let d = format!(r#"type D = {{ "n": Int32, "links": {holder}, "kids": {kids} }}"#);
            let inline = d.replace("B", r#"{ "back": D | Null }"#);
            for decls in [format!("{b}\n{d}"), format!("{d}\n{b}"), inline] {
                let out = run(&format!(
                    r#"import {{ print }} from "std/io"
{decls}
val a: D = {{ "n": 5, "links": {empty}, "kids": {none} }}
val b: D = {{ "n": 1, "links": {value}, "kids": {none} }}
val back = {read}
if back != null then
  back["n"] = 9
  print("${{back["n"]}} ${{a["n"]}}")
else print("lost")
"#
                ));
                assert_eq!(out, ["9 9"], "{decls}");
            }
        }
    }
}

#[test]
fn test_three_mutually_recursive_records_with_a_boxed_one_in_every_order() {
    let decls = [
        r#"type A = { "b": B | Null, "n": Int32 }"#,
        r#"type B = { "c": C | Null, "n": Int32 }"#,
        r#"type C = { "a": A | Null, "all": A[] | A | Null, "n": Int32 }"#,
    ];
    for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
        let types = order.map(|i| decls[i]).join("\n");
        let out = run(&format!(
            r#"import {{ print }} from "std/io"
{types}
val a: A = {{ "b": null, "n": 1 }}
val c: C = {{ "a": a, "all": [a], "n": 3 }}
val b: B = {{ "c": c, "n": 2 }}
val top: A = {{ "b": b, "n": 4 }}
val x = top["b"]
if x != null then
  val y = x["c"]
  if y != null then
    val z = y["a"]
    if z != null then z["n"] = 9
    else print("lost a")
  else print("lost c")
else print("lost b")
print(a["n"])
print(top)
"#
        ));
        assert_eq!(
            out,
            [
                "9",
                r#"{"b": {"c": {"a": {"b": null, "n": 9}, "all": [{"b": null, "n": 9}], "n": 3}, "n": 2}, "n": 4}"#
            ],
            "{types}"
        );
    }
}

/// The boxed record is declared in an imported module, which the second build reads from the cache.
#[test]
fn test_reference_to_an_imported_boxed_recursive_record() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_boxed_rec_{}", id));
    let _ = fs::create_dir_all(&dir);
    fs::write(
        dir.join("m.lin"),
        r#"export type B = { "back": D | Null }
export type D = { "n": Int32, "links": B[], "kids": D[] | D | Null }
export val make = (): D =>
  val a: D = { "n": 5, "links": [], "kids": null }
  return { "n": 1, "links": [{ "back": a }], "kids": null }
"#,
    )
    .unwrap();
    fs::write(
        dir.join("main.lin"),
        r#"import { print } from "std/io"
import { make, D } from "./m"
type H = { "h": D | Null }
val h: H = { "h": make() }
print(h)
"#,
    )
    .unwrap();
    let bin = dir.join("main");
    for _ in 0..2 {
        let build = lin_cmd()
            .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .unwrap();
        assert!(build.status.success(), "{}", String::from_utf8_lossy(&build.stderr));
        let out = Command::new(&bin).output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            r#"{"h": {"n": 1, "links": [{"back": {"n": 5, "links": [], "kids": null}}], "kids": null}}"#
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

// #1255: a record field takes a whole float into an integer field where an `AnyVal` is converted.
#[test]
fn test_whole_floats_in_a_converted_anyval_record_list_are_integers() {
    let out = run(r#"
import { print } from "std/io"
type T = { "f": Int32, "g": UInt8, "h": Int64 }
type In = { "t": T }
val v: AnyVal = { "f": 7.0, "g": 200.0, "h": -5.0 }
val a: AnyVal = [v]
val u: T[] = a
print("${u[0]["f"] + 1} ${u}")
val n: AnyVal = [{ "t": v }]
val ins: In[] = n
print(ins)
print(a)
type R = { "a": Int32, "kids": R[] }
val rr: AnyVal = [{ "a": 4.0, "kids": [{ "a": 5.0, "kids": [] }] }]
val rs: R[] = rr
print(rs[0]["kids"][0]["a"] + 1)
print(rs)
"#);
    assert_eq!(out, vec![
        r#"8 [{"f": 7, "g": 200, "h": -5}]"#,
        r#"[{"t": {"f": 7, "g": 200, "h": -5}}]"#,
        r#"[{"f": 7.0, "g": 200.0, "h": -5.0}]"#,
        "6",
        r#"[{"a": 4, "kids": [{"a": 5, "kids": []}]}]"#,
    ]);
}

// #1285: a tuple position of a self-referencing record type converts what goes into it at every depth.
#[test]
fn test_a_self_referencing_record_put_into_a_tuple_position_is_converted_at_every_depth() {
    let out = run(r#"
import { print } from "std/io"
type D = { "n": Int32, "x": String, "in": D | Null }
type W = { "n": Int32, "in": W | Null }
val d: D = { "n": 1, "x": "x", "in": { "n": 2, "x": "y", "in": null } }
val a: [D, Int32] = [d, 1]
val t: [W, Int32] = a
val i = t[0]["in"]
if i != null then
  val s: W = i
  s["in"] = { "n": 3, "in": null }
  print(s)
print(d)
val mk = (v: D): [W, Int32] => [v, 2]
print(mk(d)[0])
val l: [W, Int32][] = [[d, 3]]
print(l[0][0])
d["in"] = d
val cyc = mk(d)
val c = cyc[0]["in"]
if c != null then print(c["n"])
d["in"] = null
"#);
    let w = r#"{"n": 1, "in": {"n": 2, "in": null}}"#;
    assert_eq!(out, vec![
        r#"{"n": 2, "in": {"n": 3, "in": null}}"#,
        r#"{"n": 1, "x": "x", "in": {"n": 2, "x": "y", "in": null}}"#,
        w,
        w,
        "1",
    ]);
}

// Two records that differ only inside a nullable record field are two layouts.
#[test]
fn test_records_differing_only_inside_a_nullable_field_are_not_read_as_one() {
    let out = run(r#"
import { print } from "std/io"
type P = { "x": String, "n": Int32 }
type Q = { "n": Int32 }
type H = { "p": P | Null }
type G = { "p": Q | Null }
val h: H = { "p": { "x": "z", "n": 5 } }
val gs: [G, Int32] = [h, 1]
val gp = gs[0]["p"]
if gp != null then print(gp["n"])
val g: G = h
print(g)
print(h)
"#);
    assert_eq!(out, vec!["5", r#"{"p": {"n": 5}}"#, r#"{"p": {"x": "z", "n": 5}}"#]);
}

/// A local function that captures calls itself directly from the adapter that fills a default, with
/// its env as the first argument: a write to the default record must be seen (#1305).
#[test]
fn test_writing_a_record_default_of_a_capturing_local_function() {
    let out = run(
        r#"import { print } from "std/io"

val main = (): Null =>
  val base: Int32 = 8
  var step: Int32 = 100
  val body = (a: Int32, p: { "k": Int32 } = { "k": 3 }): Int32 =>
    p["k"] = p["k"] + base
    return p["k"]
  val other = (a: Int32, b: Int32 = base, p: { "k": Int32 } = { "k": 5 }): Int32 =>
    p["k"] = p["k"] + b
    return p["k"]
  val count = (n: Int32, p: { "n": Int32 } = { "n": 0 }): Int32 =>
    p["n"] = p["n"] + step
    return if n == 0 then p["n"] else count(n - 1, p) + 0
  print(body(1))
  print(body(1))
  print(other(1))
  print(count(2))
  val g = body
  print(g(1))

main()
"#,
    );
    assert_eq!(out, ["11", "11", "13", "300", "11"]);
}

/// The same direct call with a record that is only passed on: the caller's later read of it must see
/// the write, not the value it read before (#1305).
#[test]
fn test_record_written_through_a_self_call_of_a_capturing_local_function_is_reread() {
    let out = run(
        r#"import { print } from "std/io"

val main = (): Null =>
  var base: Int32 = 8
  val f = (n: Int32, p: { "k": Int32 }): Int32 =>
    if n == 0 then
      p["k"] = p["k"] + base
      return 0
    val v = { "k": base, "x": "only passed on" }
    val before = v["k"]
    f(n - 1, v) + 0
    return before * 100 + v["k"]
  print(f(1, { "k": 1 }))

main()
"#,
    );
    assert_eq!(out, ["816"]);
}

/// The same with constant fields, where the record became a constant and the write faulted (#1305).
#[test]
fn test_writing_a_constant_record_passed_through_a_self_call_does_not_fault() {
    let out = run(
        r#"import { print } from "std/io"

val main = (): Null =>
  var base: Int32 = 8
  val f = (n: Int32, p: { "k": Int32 }): Int32 =>
    if n == 0 then
      p["k"] = p["k"] + base
      return 0
    val v = { "k": 3, "x": "only passed on" }
    val before = v["k"]
    f(n - 1, v) + 0
    return before * 100 + v["k"]
  print(f(1, { "k": 1 }))

main()
"#,
    );
    assert_eq!(out, ["311"]);
}

#[test]
fn test_a_literal_in_a_declared_slot_takes_the_other_values_of_its_type_through_any_val() {
    let out = run(r#"
import { print } from "std/io"
type Leaf = { "type": "leaf", "n": Int32 }
type Node = { "type": "node", "u": 1 | 2, "s": "a" | 1, "m": "a" | Null, "f": Tree | Null }
type Tree = Leaf | Node
val v: [Node | Null, Int32] = [{ "type": "node", "u": 2, "s": 1, "m": null, "f": null }, 2]
val x = v[0]
if x is Node then
  val m: { String: Node } = { "k": x }
  val d = m["k"]
  if d != null then
    d["u"] = 1
    d["s"] = "a"
    d["m"] = "a"
    print(d["u"])
    print(d["s"])
    print(d["m"])
"#);
    assert_eq!(out, vec!["1", "a", "a"]);
}

#[test]
fn test_a_step_that_borrows_each_record_keeps_the_ones_that_escape() {
    let src = r#"import { print } from "std/io"
import { range, for, map, filter, reduce, some, every, find, while } from "std/iter"
import { push, length } from "std/array"
import { toString } from "std/string"
import { async, await } from "std/async"

type R = { "name": String, "size": Int32, "tags": String[] }
val make = (n: Int32): R[] =>
  return range(0, n).map(i => { "name": "r${i}", "size": i, "tags": ["t${i}"] })

val globals: R[] = make(4)
var rebound: R[] = make(3)
var last: R = { "name": "none", "size": 0, "tags": [] }

val escapes = (rs: R[]): Null =>
  val kept: R[] = []
  rs.for(r => if r["size"] % 2 == 0 then kept.push(r))
  print(kept.map(r => r["name"]))
  rs.for(r => last = r)
  print(last["name"])
  print(rs.filter(r => r["size"] > 1))
  print(rs.find(r => r["size"] == 2))
  print(rs.map(r => r))
  print(rs.map(r => r["name"]))
  val thunks = rs.map(r => () => r["name"])
  print(thunks.map(t => t()))
  print(rs.reduce(rs[0], (best, r) => if r["size"] > best["size"] then r else best))
  print(rs.some(r => r["name"] == "r1"))
  print(rs.every(r => r["size"] >= 0))
  var seen = ""
  rs.while(r =>
    seen = "${seen}${r["name"]}"
    return r["size"] < 1)
  print(seen)
  print(rs.filter(r => r["size"] > 0).map(r => r["tags"]))
  return null

val first = (rs: R[], want: Int32): R | Null =>
  var out: R | Null = null
  rs.for(r => if r["size"] == want then out = r)
  return out

escapes(make(4))
escapes(globals)
print(first(make(3), 1))

rebound.for(r =>
  rebound = make(1)
  print("${r["name"]}${r["tags"][0]}"))
print(length(rebound))

var held: R[] = make(3)
held.for(r =>
  val name = r["name"]
  held = []
  print("${name}${r["name"]}"))
print(length(held))

val shared: R[] = make(3)
val drop = (i: Int32): Null =>
  shared[i] = { "name": "new${i}", "size": 100 + i, "tags": [] }
  return null
shared.for(r =>
  drop(r["size"] % 100)
  print("${r["name"]}${r["tags"][0]}"))
print(shared.map(r => r["name"]))

val touched: R[] = make(3)
touched.for(r =>
  r["name"] = "${r["name"]}!"
  print(r["name"]))
print(touched.map(r => r["name"]))

val sum = (rs: R[]): Int32 => rs.reduce(0, (a, r) => a + r["size"] + length(r["name"]))
val p = async(() => sum(make(50)))
print(await(p))

val faulty = (rs: R[]): Int32 =>
  return rs.reduce(0, (a, r) => a + length(r["tags"][r["size"]]))
val q = async(() => faulty(make(3)))
print(await(q))
"#;
    let want = [
        "[\"r0\", \"r2\"]",
        "r3",
        "[{\"name\": \"r2\", \"size\": 2, \"tags\": [\"t2\"]}, {\"name\": \"r3\", \"size\": 3, \"tags\": [\"t3\"]}]",
        "{\"name\": \"r2\", \"size\": 2, \"tags\": [\"t2\"]}",
        "[{\"name\": \"r0\", \"size\": 0, \"tags\": [\"t0\"]}, {\"name\": \"r1\", \"size\": 1, \"tags\": [\"t1\"]}, {\"name\": \"r2\", \"size\": 2, \"tags\": [\"t2\"]}, {\"name\": \"r3\", \"size\": 3, \"tags\": [\"t3\"]}]",
        "[\"r0\", \"r1\", \"r2\", \"r3\"]",
        "[\"r0\", \"r1\", \"r2\", \"r3\"]",
        "{\"name\": \"r3\", \"size\": 3, \"tags\": [\"t3\"]}",
        "true",
        "true",
        "r0r1",
        "[[\"t1\"], [\"t2\"], [\"t3\"]]",
        "[\"r0\", \"r2\"]",
        "r3",
        "[{\"name\": \"r2\", \"size\": 2, \"tags\": [\"t2\"]}, {\"name\": \"r3\", \"size\": 3, \"tags\": [\"t3\"]}]",
        "{\"name\": \"r2\", \"size\": 2, \"tags\": [\"t2\"]}",
        "[{\"name\": \"r0\", \"size\": 0, \"tags\": [\"t0\"]}, {\"name\": \"r1\", \"size\": 1, \"tags\": [\"t1\"]}, {\"name\": \"r2\", \"size\": 2, \"tags\": [\"t2\"]}, {\"name\": \"r3\", \"size\": 3, \"tags\": [\"t3\"]}]",
        "[\"r0\", \"r1\", \"r2\", \"r3\"]",
        "[\"r0\", \"r1\", \"r2\", \"r3\"]",
        "{\"name\": \"r3\", \"size\": 3, \"tags\": [\"t3\"]}",
        "true",
        "true",
        "r0r1",
        "[[\"t1\"], [\"t2\"], [\"t3\"]]",
        "{\"name\": \"r1\", \"size\": 1, \"tags\": [\"t1\"]}",
        "r0t0",
        "r1t1",
        "r2t2",
        "1",
        "r0r0",
        "r1r1",
        "r2r2",
        "0",
        "r0t0",
        "r1t1",
        "r2t2",
        "[\"new0\", \"new1\", \"new2\"]",
        "r0!",
        "r1!",
        "r2!",
        "[\"r0!\", \"r1!\", \"r2!\"]",
        "1365",
        "{\"type\": \"error\", \"message\": \"Runtime error: array index 1 out of bounds (len 1)\"}",
    ];
    assert_eq!(run_rc_strict(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_a_read_only_step_over_a_record_list_takes_no_reference_per_record() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, reduce } from "std/iter"
type R = { "size": Int32 }
val size = (r: R): Int32 => r["size"]
val total = (rs: R[]): Int32 => rs.reduce(0, (a, r) => a + size(r))
print(toString(total(range(0, 10).map(i => { "size": i }))))
"#,
    );
    assert!(ir.lines().any(|l| l.contains("rec_slot")), "no record was borrowed:\n{ir}");
}

#[test]
fn test_records_that_differ_in_the_order_of_union_members_are_shared() {
    let out = run(r#"import { print } from "std/io"
import { push } from "std/array"
type A = { "n": Int32 | Null, "l": Int32[] | String }
type B = { "n": Null | Int32, "l": String | Int32[] }
val a: A = { "n": 1, "l": "one" }
val direct: B = a
direct["n"] = 2
print(a["n"])
val bs: B[] = []
bs.push(a)
bs[0]["n"] = 3
print(a["n"])
val held: { "in": A } = { "in": a }
val other: { "in": B } = held
other["in"]["n"] = 4
print(a["n"])
val listed: A[] = [a]
val relisted: B[] = listed
relisted[0]["n"] = 5
print(a["n"])
val keyed: { String: A } = { "k": a }
val rekeyed: { String: B } = keyed
val entry = rekeyed["k"]
if entry != null then entry["n"] = 6
print(a["n"])
val write = (r: { "n": Null | Int32 }): Null =>
  r["n"] = 7
write(a)
print(a["n"])
val strings: (Int32 | String)[] = [1]
val respelt: (String | Int32)[] = strings
respelt.push("two")
print(strings)
"#);
    assert_eq!(out, ["2", "3", "4", "5", "6", "7", "[1, \"two\"]"]);
}

/// Unions written in different orders at every level are compared in time linear in the depth.
#[test]
fn test_deeply_nested_unions_in_different_orders_compile_quickly() {
    const DEPTH: usize = 48;
    let mut src = String::from("import { print } from \"std/io\"\n");
    src += "type A0 = { \"x\": Int32 | String | Null, \"k\": Int32 }\n";
    src += "type B0 = { \"x\": Null | String | Int32, \"k\": Int32 }\n";
    let mut value = String::from("{ \"x\": 1, \"k\": 0 }");
    for i in 1..DEPTH {
        src += &format!("type A{i} = {{ \"x\": A{} | String | Null, \"k\": Int32 }}\n", i - 1);
        src += &format!("type B{i} = {{ \"x\": Null | String | B{}, \"k\": Int32 }}\n", i - 1);
        value = format!("{{ \"x\": {value}, \"k\": {i} }}");
    }
    let top = DEPTH - 1;
    src += &format!("val a: A{top} = {value}\nval b: B{top} = a\nb[\"k\"] = 99\nprint(a[\"k\"])\n");
    let started = std::time::Instant::now();
    assert_eq!(run(&src), ["99"]);
    assert!(started.elapsed() < std::time::Duration::from_secs(60), "took {:?}", started.elapsed());
}

/// #1301: a literal nested in a tuple type that refers to itself takes that type.
#[test]
fn test_a_nested_literal_takes_a_self_referencing_tuple_type() {
    let out = run(r#"import { print } from "std/io"
type T = [Int32, T | Null]
type A = [Int32, B | Null]
type B = [String, A | Null]
val t: T = [1, [2, null]]
val u: T = [1, [2, [3, null]]]
val push = (x: T): T => [0, x]
val ts: T[] = [[4, [5, null]], [6, null]]
val a: A = [1, ["b", [2, null]]]
type R = { "t": T | Null }
val r: R = { "t": [7, [8, null]] }
print(t)
print(u)
print(push([9, null]))
print(push([8, [7, null]]))
print(ts)
print(a)
print(r)
val next = u[1]
if next != null then print(next)
"#);
    assert_eq!(
        out,
        [
            "[1, [2, null]]",
            "[1, [2, [3, null]]]",
            "[0, [9, null]]",
            "[0, [8, [7, null]]]",
            "[[4, [5, null]], [6, null]]",
            r#"[1, ["b", [2, null]]]"#,
            r#"{"t": [7, [8, null]]}"#,
            "[2, [3, null]]",
        ]
    );
}

/// A value read down a chain and bound to a name outlives whatever happens to the record it was read
/// from.
#[test]
fn test_a_bound_chain_value_survives_changes_to_its_root() {
    let out = run(r#"import { print } from "std/io"
import { range, for } from "std/iter"
import { push, length } from "std/array"
type City = { "name": String, "tags": String[] }
type User = { "city": City | Null }
val make = (i: Int32): User => { "city": { "name": "c${i}", "tags": ["t${i}"] } }
var u: User = make(0)
var held: String | Null = null
var total = 0
range(1, 4).for(i =>
  if held != null then total = total + held.length()
  val name = u["city"]["name"]
  held = name
  u = make(i * 100))
print("${total} ${held}")

val rewrite = (): Null =>
  val name = u["city"]["name"]
  val tags = u["city"]["tags"]
  u["city"] = null
  print("${name} ${tags}")
  return null
rewrite()

u = make(5)
val replaced = (): Null =>
  val name = u["city"]["name"]
  val tags = u["city"]["tags"]
  u = make(6)
  if total > 0 then print("${name} ${tags}")
  return null
replaced()

val called = (): Null =>
  val name = u["city"]["name"]
  rewrite()
  print(name)
  return null
u = make(7)
called()

u = make(8)
val kept: (String | Null)[] = []
val keep = (): Null =>
  val name = u["city"]["name"]
  kept.push(name)
  var later = u["city"]["name"]
  u = make(9)
  if total > 0 then later = "other"
  val joined = if total > 1000 then "x" else name
  print("${later} ${joined}")
  return null
keep()
print(kept)

u = make(10)
val closed = (): () => String | Null =>
  val name = u["city"]["name"]
  return () => name
val f = closed()
u = make(11)
print(f())
"#);
    assert_eq!(
        out,
        ["6 c200", "c300 [\"t300\"]", "c5 [\"t5\"]", "c7 [\"t7\"]", "c7", "other c8", "[\"c8\"]", "c10"]
    );
}

/// #1266: `B` written by its name and `B` as `D`'s declaration unfolds it are one layout, so a record
/// stored into a list of them is that record, whichever is declared first.
#[test]
fn test_a_record_spelled_two_ways_is_shared_in_either_declaration_order() {
    let b = r#"type B = { "back": D | Null }"#;
    let d = r#"type D = { "n": Int32, "links": B[], "kids": D[] }"#;
    let writes = [
        r#"val b: D = { "n": 1, "links": [{ "back": a }], "kids": [] }"#,
        "val x: B = { \"back\": a }\nval b: D = { \"n\": 1, \"links\": [x], \"kids\": [] }",
        "val l: B[] = [{ \"back\": a }]\nval b: D = { \"n\": 1, \"links\": l, \"kids\": [] }",
    ];
    for decls in [format!("{b}\n{d}"), format!("{d}\n{b}")] {
        for write in writes {
            let src = format!(
                r#"import {{ print }} from "std/io"
{decls}
val a: D = {{ "n": 5, "links": [], "kids": [] }}
{write}
val back = b["links"][0]["back"]
if back != null then
  back["n"] = 9
  print("${{back["n"]}} ${{a["n"]}}")
else print("lost")
"#
            );
            assert_eq!(run(&src), ["9 9"], "{src}");
        }
    }
}

/// A list literal written into a record field is built under the field's declared element type, so
/// a write through `AnyVal` is checked as it is for a list declared first.
#[test]
fn test_a_list_literal_in_a_record_field_keeps_its_declared_element_type() {
    for decls in [
        "type T = { \"v\": Int32, \"l\": T | Null }\ntype H = { \"xs\": T[] }",
        "type H = { \"xs\": T[] }\ntype T = { \"v\": Int32, \"l\": T | Null }",
    ] {
        for holder in ["val x: H = { \"xs\": [t] }", "val xs: T[] = [t]\nval x: H = { \"xs\": xs }"] {
            let src = format!(
                r#"import {{ print }} from "std/io"
import {{ push }} from "std/array"
{decls}
val any = (v: AnyVal): AnyVal => v
val t: T = {{ "v": 1, "l": null }}
{holder}
push(any(x)["xs"], "x")
print(x)
"#
            );
            let fault = run_expecting_fault(&src);
            assert!(fault.contains("cannot push a non-record value"), "{src}\n{fault}");
        }
    }
}

/// #1319: a list or map field that may be absent does not make a recursive record a map, and the
/// container in the field stays the one that was stored.
#[test]
fn test_optional_lists_in_a_recursive_record_share_their_container() {
    let out = run(
        r#"import { print } from "std/io"
import { push, length } from "std/array"

type D = { "v": Int32, "kids": D[] | Null, "by": { String: D } | Null, "alt": D[] | String }

val leaf: D = { "v": 1, "kids": null, "by": null, "alt": "none" }
val list: D[] = [leaf]
val m: { String: D } = { "a": leaf }
val t: D = { "v": 2, "kids": list, "by": m, "alt": list }
list.push({ "v": 3, "kids": null, "by": null, "alt": "x" })
val k = t["kids"]
if k != null then
  print(k.length())
  k.push(leaf)
  k[0]["v"] = 7
print("${list.length()} ${leaf["v"]}")
m["b"] = leaf
val by = t["by"]
if by != null then
  by["c"] = leaf
  print(by["b"])
print(m["c"])
t["kids"] = null
print(t["kids"])
val any: AnyVal = leaf
if any is D then print("is D")
print({ "v": 1, "kids": [1], "by": null, "alt": "" } is D)
val back = D.fromJson(leaf)
if back is Error then print(back) else print(back)
"#,
    );
    let seven = r#"{"v": 7, "kids": null, "by": null, "alt": "none"}"#;
    assert_eq!(out, ["2", "3 7", seven, seven, "null", "is D", "false", seven]);
}

#[test]
fn test_an_untyped_write_into_an_optional_list_field_is_checked() {
    for (write, field) in [(r#"any["kids"] = "text""#, "kids"), (r#"any["kids"][0]["v"] = "text""#, "v")] {
        let err = run_expecting_fault(&format!(
            r#"import {{ print }} from "std/io"
type D = {{ "v": Int32, "kids": D[] | Null }}
val d: D = {{ "v": 1, "kids": [{{ "v": 2, "kids": null }}] }}
val any: AnyVal = d
{write}
print(d)
"#
        ));
        assert!(err.contains(&format!("record field `{field}` is not of the field's type")), "{err}");
    }
}

#[test]
fn test_a_long_chain_through_an_optional_list_field_is_released() {
    let out = run(
        r#"import { print } from "std/io"
import { for, range } from "std/iter"

type D = { "v": Int32, "next": D[] | Null }

var head: D = { "v": 0, "next": null }
range(1, 200000).for(i => head = { "v": i, "next": [head] })
print(head["v"])
"#,
    );
    assert_eq!(out, ["199999"]);
}

/// Every order of `decls` that `keep` allows gives the same output (#1319).
fn assert_every_declaration_order(decls: &[&str], keep: fn(&[&str]) -> bool, body: &str, expected: &[&str]) {
    fn orders<'a>(rest: &[&'a str]) -> Vec<Vec<&'a str>> {
        if rest.is_empty() {
            return vec![Vec::new()];
        }
        let mut all = Vec::new();
        for (i, first) in rest.iter().enumerate() {
            let others: Vec<&str> = rest.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, d)| *d).collect();
            for mut tail in orders(&others) {
                tail.insert(0, first);
                all.push(tail);
            }
        }
        all
    }
    for order in orders(decls).into_iter().filter(|o| keep(o)) {
        let src = format!(
            "import {{ print }} from \"std/io\"\nimport {{ push, length }} from \"std/array\"\nimport {{ for, range }} from \"std/iter\"\n{}\n{body}",
            order.join("\n")
        );
        assert_eq!(run(&src), expected, "{src}");
    }
}

#[test]
fn test_every_declaration_order_of_an_optional_list_of_a_union_that_recurses_by_its_name() {
    assert_every_declaration_order(
        &[
        r#"type L = { "t": "l", "n": Int32 }"#,
        r#"type N = { "t": "n", "c": E[] }"#,
        r#"type E = L | N"#,
        r#"type D = { "v": Int32, "kids": E[] | Null, "next": D[] | Null }"#,
        ],
        |o| o.iter().position(|d| d.starts_with("type N ")) < o.iter().position(|d| d.starts_with("type E ")),
        r#"val leaf: E = { "t": "l", "n": 1 }
val xs: E[] = [leaf]
val d: D = { "v": 1, "kids": xs, "next": null }
xs.push({ "t": "n", "c": [leaf] })
val k = d["kids"]
if k != null then
  print(k.length())
  val h = k[0]
  if h is L then h["n"] = 7
  k.push(leaf)
val a: AnyVal = d
a["kids"][0]["n"] = 8
print(leaf)
print(d)
"#,
        &[
            r#"2"#,
            r#"{"t": "l", "n": 8}"#,
            r#"{"v": 1, "kids": [{"t": "l", "n": 8}, {"t": "n", "c": [{"t": "l", "n": 8}]}, {"t": "l", "n": 8}], "next": null}"#,
        ],
    );
}

#[test]
fn test_every_declaration_order_of_a_record_of_a_sum_with_a_list_of_it() {
    assert_every_declaration_order(
        &[
        r#"type D = { "o": { "z": 1 | 2 }, "n": 1 | 2, "in": E[] | Int32 }"#,
        r#"type One = { "t": "one", "d": D }"#,
        r#"type Two = { "t": "two", "v": Int32 }"#,
        r#"type E = One | Two"#,
        ],
        |_| true,
        r#"val wd = (d: D): Null =>
  d["o"]["z"] = 2
  d["n"] = 2
  d["in"] = 5
  return null
val write = (s: E): Null =>
  val d = s["d"]
  if d != null then wd(d)
  return null
val once = (i: Int32): Null =>
  val a: E = { "t": "one", "d": { "o": { "z": 1 }, "n": 1, "in": 1 } }
  write(a)
  if i == 0 then print(a)
  return null
range(0, 3).for(once)
"#,
        &[
            r#"{"t": "one", "d": {"o": {"z": 2}, "n": 2, "in": 5}}"#,
        ],
    );
}

#[test]
fn test_every_declaration_order_of_a_sum_variant_with_an_optional_list() {
    assert_every_declaration_order(
        &[
        r#"type Num = { "t": "num", "v": Int32 }"#,
        r#"type All = { "t": "all", "v": Int32, "c": E[] | Null, "d": E[][], "m": { String: E[] } }"#,
        r#"type E = Num | All"#,
        ],
        |_| true,
        r#"val n = (v: Int32): E => { "t": "num", "v": v }
val f = (s: E): Null =>
  if s is All then
    val c = s["c"]
    if c != null then
      c[0] = n(50)
      c.push(n(51))
    s["d"][0][0] = n(60)
    s["m"]["x"] = [n(70)]
  print(s)
  return null
f({ "t": "all", "v": 1, "c": [n(1)], "d": [[n(2)]], "m": {} })
"#,
        &[
            r#"{"t": "all", "v": 1, "c": [{"t": "num", "v": 50}, {"t": "num", "v": 51}], "d": [[{"t": "num", "v": 60}]], "m": {"x": [{"t": "num", "v": 70}]}}"#,
        ],
    );
}

/// Mutually recursive record types have one layout in the module that declares them and in one that
/// imports them, from a fresh check and from the module cache: a record put into another is shared.
#[test]
fn test_imported_mutually_recursive_records_are_shared() {
    let types = [
        r#"export type A = { "n": Int32, "b": B | Null }"#,
        r#"export type B = { "s": Int32, "a": A | Null }"#,
    ];
    for (i, decls) in [format!("{}\n{}\n", types[0], types[1]), format!("{}\n{}\n", types[1], types[0])]
        .iter()
        .enumerate()
    {
        let dir = std::env::temp_dir().join(format!("lin_mutrec_import_{}_{i}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("lib.lin"), decls).unwrap();
        let main = format!(
            r#"import {{ print }} from "std/io"
import {{ A, B }} from "{}/lib"
val v: B = {{ "s": 30, "a": null }}
val h: A = {{ "n": 1, "b": v }}
val c = h["b"]
if c != null then c["s"] = 444
print(v["s"])
print(h["b"]["s"])
"#,
            dir.to_str().unwrap()
        );
        let fresh = run(&main);
        let cached = run(&main);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(fresh, ["444", "444"], "{decls}");
        assert_eq!(cached, ["444", "444"], "{decls}");
    }
}

/// #1351: a field read through a chain uses the layout the list was built with, however many names
/// lie between the record and the list, and the list stays the one the name holds.
#[test]
fn test_a_chain_read_of_a_recursive_record_list_two_names_down() {
    let src = r#"import { print } from "std/io"
import { push, length } from "std/array"
type A = { "n": Int32, "s": String, "a": A | Null }
type I = { "l": A[] }
type H = I[]
type J = { "i": I }
val leaf: A = { "n": 1, "s": "leaf", "a": null }
val l: A[] = [{ "n": 7, "s": "x", "a": leaf }]
val h: H = [{ "l": l }]
val j: J = { "i": { "l": l } }
print("${h[0]["l"][0]["s"]} ${j["i"]["l"][0]["n"]}")
h[0]["l"].push({ "n": 8, "s": "y", "a": null })
print("${l.length()} ${j["i"]["l"][1]["s"]}")
"#;
    assert_eq!(run(src), vec!["x 7", "2 y"]);
    run_asan_case(src, true, true);
}

/// #1322: the records of a union a literal could be decide its field types between them, so a value
/// any of them allows is written later.
#[test]
fn test_a_literal_two_records_could_be_takes_the_types_they_declare() {
    for t in ["X | Y | String", "Y | X | String", "(X | Y)[]", "{ String: Y | X }"] {
        let (value, reach) = match t {
            "(X | Y)[]" => ("[LIT]", "val r = v[0]"),
            "{ String: Y | X }" => ("{ \"k\": LIT }", "val r = v[\"k\"]"),
            _ => ("LIT", "val r = v"),
        };
        let value = value.replace("LIT", r#"{ "a": 1, "c": "cc" }"#);
        let out = run(&format!(
            r#"
import {{ print }} from "std/io"
type X = {{ "a": Int32, "b": Int32 | Null }}
type Y = {{ "a": Int32, "c": String | Null }}
val v: {t} = {value}
{reach}
if r is Y then
  r["c"] = null
  print(r["c"])
"#
        ));
        assert_eq!(out, vec!["null"], "{t}");
    }
}

#[test]
fn test_a_literal_two_records_could_be_keeps_their_containers_wide() {
    let out = run(r#"
import { print } from "std/io"
import { push } from "std/array"
type P = { "a": Int32, "f": (Int32 | String)[], "m": { String: Int32 | Null }, "u": 1 | 2 }
type Q = { "a": Int32, "g": Boolean | Null }
val v: (P | Q)[] = [{ "a": 1, "f": [1], "m": { "k": 3 }, "u": 2 }]
val r = v[0]
if r is P then
  r["f"].push("s")
  r["m"]["k"] = null
  r["u"] = 1
  print(r["f"])
  print(r["m"]["k"])
  print(r["u"])
"#);
    assert_eq!(out, vec![r#"[1, "s"]"#, "null", "1"]);
}

#[test]
fn test_a_literal_in_a_union_with_a_string_takes_its_records_literal_types() {
    let out = run(r#"
import { print } from "std/io"
type R = { "l": R | Null, "u": 1 | 2 }
val any = (v: AnyVal): AnyVal => v
val b: R | String = { "l": null, "u": 2 }
any(b)["u"] = 1
print(b)
"#);
    assert_eq!(out, vec![r#"{"l": null, "u": 1}"#]);
}

#[test]
fn test_an_inferred_null_or_empty_field_of_a_record_holding_a_recursive_value_takes_any_value() {
    let out = run(r#"
import { print } from "std/io"
type T = { "v": Int32, "l": T | Null }
val t: T = { "v": 1, "l": null }
val any = (v: AnyVal): AnyVal => v
val x = { "a": null, "m": {}, "t": t }
any(x)["a"] = 7
any(x)["m"] = "s"
print(x)
"#);
    assert_eq!(out, vec![r#"{"a": 7, "m": "s", "t": {"v": 1, "l": null}}"#]);
}

#[test]
fn test_a_record_field_without_null_takes_only_a_record_through_any_val() {
    let declared = r#"type R = { "inner": { "n": Int32 }, "s": String }
val r: R = { "inner": { "n": 1 }, "s": "x" }"#;
    let inferred = r#"val r = { "inner": { "n": 1 }, "s": "x" }"#;
    let beside_null = r#"val r = { "inner": { "n": 1 }, "none": null, "empty": {} }"#;
    let listed = r#"type R = { "inner": { "n": Int32 }, "s": String }
val xs: R[] = [{ "inner": { "n": 1 }, "s": "x" }]
val r = xs[0]"#;
    for decl in [declared, inferred, beside_null, listed] {
        for value in ["null", "5", "\"s\"", "[1]"] {
            let err = run_expect_err(&format!(
                "import {{ print }} from \"std/io\"\n{decl}\nval any = (v: AnyVal): AnyVal => v\nany(r)[\"inner\"] = {value}\nprint(r[\"inner\"][\"n\"])\n"
            ));
            assert!(err.contains("is not of the field's type"), "{decl} {value}: {err}");
        }
    }
}

#[test]
fn test_a_deep_literal_two_records_could_be_is_checked_once_per_level() {
    for (second, depth) in [("T | Null | String", 40), ("A | String | Null", 40)] {
        let literal = (0..depth).fold("null".to_string(), |next, i| format!("{{ \"v\": {i}, \"next\": {next} }}"));
        let out = run(&format!(
            "import {{ print }} from \"std/io\"\ntype A = {{ \"v\": Int32, \"next\": T | Null }}\ntype B = {{ \"v\": Int64, \"next\": {second} }}\ntype T = A | B\nval t: T = {literal}\nprint(t[\"v\"])\n"
        ));
        assert_eq!(out, vec![(depth - 1).to_string()]);
    }
}

#[test]
fn test_a_literal_no_single_record_holds_the_shared_types_of_keeps_its_own() {
    let out = run(r#"
import { print } from "std/io"
type A = { "u": "x" | Null, "w": Int32 | Null }
type B = { "u": Int32 | Null, "w": String | Null }
val v: A | B | String = { "u": null, "w": null }
if v is A then print("A") else print("other")
print(v)
"#);
    assert_eq!(out, vec!["A", r#"{"u": null, "w": null}"#]);
}

/// A whole float written through `AnyVal` into a slot whose type refers to itself converts to the
/// integer the slot wants, as in any other slot (#1311). A shared record stays shared.
#[test]
fn test_a_whole_float_converts_in_a_recursive_slot() {
    let src = r#"import { print } from "std/io"
type R = { "a": Int32, "kids": R[], "one": R | Null, "m": { String: R }, "w": Float64 }
val mk = (): R => { "a": 1, "kids": [], "one": null, "m": {}, "w": 1.5 }
val put = (x: AnyVal, v: AnyVal): Null => x["one"] = v
val kids = (x: AnyVal, v: AnyVal): Null => x["kids"] = v
val set = (xs: AnyVal, v: AnyVal): Null => xs[0] = v
val wire: AnyVal = { "a": 2.0, "kids": [{ "a": 3.0, "kids": [], "one": null, "m": {}, "w": 2 }], "one": null, "m": { "k": { "a": 5.0, "kids": [], "one": null, "m": {}, "w": 1.0 } }, "w": 4 }
val r = mk()
put(r, wire)
print(r)
val list: R[] = [mk()]
set(list, wire)
print(list[0]["kids"][0]["a"] + 1)
val shared = mk()
val mixed: AnyVal = [shared, { "a": 4.0, "kids": [], "one": null, "m": {}, "w": 0 }]
kids(r, mixed)
shared["a"] = 9
print(r["kids"][0]["a"] + r["kids"][1]["a"])
"#;
    assert_eq!(
        run(src),
        vec![
            r#"{"a": 1, "kids": [], "one": {"a": 2, "kids": [{"a": 3, "kids": [], "one": null, "m": {}, "w": 2.0}], "one": null, "m": {"k": {"a": 5, "kids": [], "one": null, "m": {}, "w": 1.0}}, "w": 4.0}, "m": {}, "w": 1.5}"#,
            "4",
            "13",
        ]
    );
    run_asan_case(src, true, true);
    for (written, field) in [(r#"{ "a": 4.5, "kids": [] }"#, "kids"), (r#"{ "kids": [] }"#, "kids")] {
        let bad = format!(
            r#"type R = {{ "a": Int32, "kids": R[] }}
val put = (x: AnyVal, v: AnyVal): Null => x["kids"] = v
val r: R = {{ "a": 0, "kids": [] }}
val wire: AnyVal = [{written}]
put(r, wire)
"#
        );
        let fault = run_expecting_fault(&bad);
        assert!(fault.contains(field) && fault.contains("not of the field's type"), "{fault}");
    }
}

/// Stores into a list, map or record that was viewed more widely are checked at run time, as are `is` tests and the
/// record conversions they make. Each walks a value that holds itself, or shares its parts, once.
const CYCLIC_STORES: &str = r##"import { push, insertAt, length } from "std/array"
import { print } from "std/io"
import { range, for, concat } from "std/iter"
import { toString } from "std/string"

type N = { "name": String, "kids": N[], "by": { String: N }, "pair": [N | Null, Int32], "l": N | Null, "r": N | Null }

val node = (name: String): N =>
  val kids: N[] = []
  val by: { String: N } = {}
  return { "name": name, "kids": kids, "by": by, "pair": [null, 1], "l": null, "r": null }

val cyclic = (): N =>
  val n = node("c")
  n["kids"].push(n)
  n["kids"].push(n)
  n["by"]["a"] = n
  n["by"]["b"] = n
  n["pair"] = [n, 2]
  n["l"] = n
  n["r"] = n
  return n

val dag = (depth: Int32): N =>
  var n = node("leaf")
  range(0, depth).for(i =>
    val up = node("up")
    up["l"] = n
    up["r"] = n
    up["kids"].push(n)
    up["kids"].push(n)
    n = up
  )
  return n

val stores = (v: N, label: String): Null =>
  val xs: N[] = [node("x")]
  val seenList: AnyVal = xs
  xs.push(v)
  print("${label} push")
  xs[0] = v
  print("${label} element write")
  xs.insertAt(0, v)
  print("${label} insertAt")
  val ys = xs.concat([v])
  val zs: N[] = [v, ...xs]
  val seenBoth: AnyVal = ys
  ys.push(v)
  zs.push(v)
  print("${label} concat spread ${length(ys)} ${length(zs)}")
  val m: { String: N } = {}
  val seenMap: AnyVal = m
  m["k"] = v
  print("${label} map set")
  val holder: { "x": N } = { "x": node("x") }
  val open: AnyVal = holder
  open["x"] = v
  print("${label} field write ${holder["x"]["name"]}")
  val any: AnyVal = v
  match any
    is N => print("${label} is")
    else => print("${label} is not")
  val listed: AnyVal = [v, v]
  match listed
    is N[] => print("${label} is list")
    else => print("${label} is not list")
  return null

stores(cyclic(), "cycle")
stores(dag(40), "dag")
"##;

#[test]
fn test_stores_and_is_tests_of_cyclic_and_shared_values_end() {
    let mut want = Vec::new();
    for value in ["cycle", "dag"] {
        for step in ["push", "element write", "insertAt", "concat spread 5 5", "map set", "field write", "is", "is list"] {
            want.push(match (step, value) {
                ("field write", "cycle") => "cycle field write c".to_string(),
                ("field write", _) => "dag field write up".to_string(),
                _ => format!("{value} {step}"),
            });
        }
    }
    assert_eq!(run_asan_case(CYCLIC_STORES, false, false).expect("build"), want);
    if let Some(out) = run_asan_case(CYCLIC_STORES, true, false) {
        assert_eq!(out, want, "ASan");
    }
}

#[test]
fn test_a_push_of_a_cyclic_record_into_a_widely_viewed_list_ends_in_either_declaration_order() {
    let source = r##"import { push } from "std/array"
import { print } from "std/io"

type A = { "b": B | Null, "bs": B[], "t": [A | Null, Int32] }
type B = { "a": A | Null, "am": { String: A }, "as": A[] }
type Other = { "o": Int32 }
type C = B | Other

val main = (): Null =>
  val v1: A = { "b": null, "bs": [], "t": [null, 0] }
  val as1: A[] = [v1, v1]
  val v2: B = { "a": v1, "am": { "k0": v1, "k1": v1 }, "as": as1 }
  val v3: A = { "b": v2, "bs": [v2, v2], "t": [v1, 1] }
  val t = v3["bs"][0]["am"]["k0"]
  if t != null then
    val w8: { String: A | Other } = { "k": t }
    val u = w8["k"]
    if u is A then print("isA")
  v1["bs"].push(v2)
  print("push 1")
  v1["bs"].push(v2)
  v1["b"] = v2
  v1["t"] = [v1, 2]
  v2["a"] = v1
  v2["am"]["k2"] = v1
  v2["as"].push(v1)
  print("typed stores")
  val any: AnyVal = v1
  any["b"] = v2
  print("field write through AnyVal")
  match any
    is A => print("is A")
    else => print("not A")
  val anyB: AnyVal = v2
  anyB["am"]["k3"] = v1
  print("map set through AnyVal")
  match anyB
    is B => print("is B")
    else => print("not B")
  match any
    is C => print("B or Other")
    else => print("neither")
  val m: AnyVal = v2["am"]
  match m
    is { String: A } => print("is map")
    else => print("not map")
  val l: AnyVal = v2["as"]
  match l
    is A[] => print("is list")
    else => print("not list")
  val tu: AnyVal = v1["t"]
  match tu
    is [A | Null, Int32] => print("is tuple")
    else => print("not tuple")
  return null
main()
"##;
    let mut lines: Vec<&str> = source.split('\n').collect();
    let want = ["isA", "push 1", "typed stores", "field write through AnyVal", "is A", "map set through AnyVal", "is B", "neither", "is map", "is list", "not tuple"];
    for order in 0..2 {
        if order == 1 {
            let first = lines.iter().position(|l| l.starts_with("type A =")).unwrap();
            lines.swap(first, first + 1);
        }
        let source = lines.join("\n");
        assert_eq!(run_asan_case(&source, false, false).expect("build"), want, "order {order}");
        if let Some(out) = run_asan_case(&source, true, false) {
            assert_eq!(out, want, "ASan, order {order}");
        }
    }
}

#[test]
fn test_a_literal_only_one_record_can_be_is_shared_wherever_it_is_held() {
    for (decl, read) in [
        (r#"val h: [U, Int32] = [{ "n": 9 }, 1]"#, "h[0]"),
        (r#"val h: U[] = [{ "n": 9 }]"#, "h[0]"),
        (r#"val h: { "u": U } = { "u": { "n": 9 } }"#, r#"h["u"]"#),
        (r#"val h: { String: U } = { "u": { "n": 9 } }"#, r#"h["u"]"#),
        (r#"val h: [[U, Int32], Int32] = [[{ "n": 9 }, 1], 2]"#, "h[0][0]"),
    ] {
        for order in ["B | A", "A | B"] {
            let out = run(&format!(
                "import {{ print }} from \"std/io\"\ntype A = {{ \"n\": 1 | 2 }}\ntype B = {{ \"n\": Int32 }}\ntype U = {order}\n{decl}\nval v = {read}\nif v != null then\n  match v\n    is B =>\n      val l: B[] = [v]\n      l[0][\"n\"] = 7\n    else => null\n  print(v[\"n\"])\nval again = {read}\nif again != null then print(again[\"n\"])\n"
            ));
            assert_eq!(out, vec!["7", "7"], "{decl} {order}");
        }
    }
}

/// Records that differ only in literal types are one record: a write to a value typed as their union
/// lands, narrowed or not, wherever the value is held.
#[test]
fn test_a_write_to_a_union_of_records_that_differ_only_in_literal_types_lands() {
    for (literal, wide, first, next) in [("1 | 2", "Int32", "1", "7"), (r#""a" | "b""#, "String", r#""a""#, r#""z""#)] {
        for union in ["A | B", "B | A"] {
            let src = format!(
                r#"import {{ print }} from "std/io"
type A = {{ "n": {literal}, "k": Int32 }}
type B = {{ "n": {wide}, "k": Int32 }}
type U = {union}
val set = (x: U): Null =>
  if x is B then x["n"] = {next}
val u: U = {{ "n": {first}, "k": 5 }}
u["k"] = 9
if u is B then u["n"] = {next}
val p: U = {{ "n": {first}, "k": 1 }}
set(p)
val h: {{ "r": U }} = {{ "r": {{ "n": {first}, "k": 2 }} }}
val f = h["r"]
if f is B then f["n"] = {next}
val l: U[] = [{{ "n": {first}, "k": 3 }}]
val e = l[0]
if e is B then e["n"] = {next}
val m: {{ String: U }} = {{ "x": {{ "n": {first}, "k": 4 }} }}
val v = m["x"]
if v != null then
  if v is B then v["n"] = {next}
print("${{u["n"]}} ${{u["k"]}} ${{p["n"]}} ${{h["r"]["n"]}} ${{l[0]["n"]}} ${{m["x"]}}")
"#
            );
            let n = next.trim_matches('"');
            let want = format!(r#"{n} 9 {n} {n} {n} {{"n": {next}, "k": 4}}"#);
            assert_eq!(run(&src), [want], "{src}");
            run_asan_case(&src, true, true);
        }
    }
}

#[test]
fn test_a_list_bound_to_a_name_holds_what_is_pushed_through_the_record_field_it_is_put_in() {
    let a = r#"type A = { "n": Int32, "b": B | Null, "bs": B[] }"#;
    let b = r#"type B = { "a": A | Null, "as": A[] }"#;
    for decls in [format!("{a}\n{b}"), format!("{b}\n{a}")] {
        let src = format!(
            r#"import {{ length, push }} from "std/array"
import {{ print }} from "std/io"
{decls}
val v: A = {{ "n": 7, "b": null, "bs": [] }}
val l: A[] = []
val h: B = {{ "a": null, "as": l }}
h["as"].push(v)
print(l)
val first = l[0]
print(first["n"])
v["b"] = h
val any: AnyVal = v
match any
  is A => print("is A")
  else => print("not A")
"#
        );
        assert_eq!(run(&src), [r#"[{"n": 7, "b": null, "bs": []}]"#, "7", "is A"], "{src}");
    }
}

#[test]
fn test_a_literal_takes_the_types_of_the_record_that_holds_the_other_records_literals() {
    let out = run(r#"
import { print } from "std/io"
type A = { "s": "c" | "d", "n": Int32 }
type B = { "s": String | Null, "n": Int32 }
val w: A | B = { "s": "c", "n": 1 }
if w is B then w["s"] = null
print(w)
"#);
    assert_eq!(out, vec![r#"{"s": null, "n": 1}"#]);
}

/// A name bound to `null` holds its declared type: a read through it finds a container the ownership pass knows.
const READS_THROUGH_A_NULL_NAME: &str = r##"import { print } from "std/io"
import { range, for, reduce } from "std/iter"
import { at } from "std/array"
type S = { "s": String }
type L = { "sub": S | Null, "items": S[] | Null, "m": { String: S } | Null }
type Node = { "name": String, "next": Node | Null }
type Tree = { "t": "leaf", "v": String } | { "t": "node", "l": Tree, "r": Tree }

val top: L | Null = null
var held: L | Null = null

val returned = (): L | Null => null

val tail = (n: Int32): S | Null =>
  val l: L | Null = null
  if n == 0 then
    return l["sub"]
  else
    return tail(n - 1)

val main = (): Null =>
  val l: L | Null = null
  var v: L | Null = null
  print(top["sub"])
  print(held["sub"])
  print(l["sub"])
  print(v["sub"])
  print(l["sub"]["s"])
  print(l["items"])
  print(l["m"])
  val s = l["sub"] ?? { "s": "d" }
  print(s["s"])
  val alias = l
  print(alias["sub"])
  print(returned()["sub"])
  print(tail(3))
  range(0, 2).for(i => print(l["sub"]))
  print(range(0, 3).reduce(l, (acc, i) => acc)["sub"])
  val xs: L[] = []
  print(xs.at(0)["sub"]["s"])
  val node: Node | Null = null
  print(node["next"]["next"]["name"])
  val tree: Tree | Null = null
  print(tree["t"])
  v = { "sub": { "s": "v" }, "items": [{ "s": "i" }], "m": null }
  print(v["items"])
  v = null
  print(v["sub"])
  return null

main()
"##;

#[test]
fn test_reading_a_field_through_a_name_bound_to_null() {
    let mut expected = vec!["null"; 7];
    expected.push("d");
    expected.extend(vec!["null"; 9]);
    expected.extend([r#"[{"s": "i"}]"#, "null"]);
    assert_eq!(run_rc_exact(READS_THROUGH_A_NULL_NAME), expected);
    for env in [&[][..], &[("LIN_VERIFY_IMMUT", "1")][..]] {
        if let Some(out) = run_asan_case_full_env(READS_THROUGH_A_NULL_NAME, None, true, true, true, env) {
            assert_eq!(out, expected);
        }
    }
}

#[test]
fn test_a_key_outside_its_literal_type_faults_where_the_record_has_no_null_to_give() {
    for (record, key, bad) in [
        (r#"{ "a": Int64, "b": Int64 }"#, r#""a" | "b""#, r#""z""#),
        (r#"{ "a": String, "b": String }"#, r#""a" | "b""#, r#""z""#),
        (r#"{ "0": String, "1": String }"#, "0 | 1", "9"),
        (r#"{ "0": Int64, "1": Int64 }"#, "0 | 1", "-1"),
    ] {
        let number = !key.starts_with('"');
        let (first, value) = (if number { "0" } else { r#""a""# }, if record.contains("Int64") { "1" } else { r#""x""# });
        let names = if number { [r#""0""#, r#""1""#] } else { [r#""a""#, r#""b""#] };
        let err = run_expect_err(&format!(
            "import {{ print }} from \"std/io\"\ntype U = {key}\ntype M = {record}\ntype D = {{ \"k\": U }}\nval m: M = {{ {}: {value}, {}: {value} }}\nval d: D = {{ \"k\": {first} }}\nval any = (v: AnyVal): AnyVal => v\nany(d)[\"k\"] = {bad}\nprint(m[d[\"k\"]])\n",
            names[0], names[1]
        ));
        assert!(err.contains("the key is not of its type"), "{record} {key}: {err}");
    }
}

#[test]
fn test_a_missing_string_key_of_a_record_stays_null() {
    for (field, value) in [
        ("AnyVal", "1"),
        ("AnyVal | String", r#""s""#),
        ("Int32", "1"),
        ("Int32 | Null", "1"),
        ("Boolean", "true"),
        ("String", r#""s""#),
        ("Int32[]", "[1]"),
        (r#"{ "n": Int32 }"#, r#"{ "n": 1 }"#),
    ] {
        let out = run(&format!(
            "import {{ print }} from \"std/io\"\ntype R = {{ \"a\": {field} }}\nval key = (s: String): String => s\nval r: R = {{ \"a\": {value} }}\nval read = (o: R, j: String): AnyVal => o[j]\nval k = key(\"nope\")\nprint(r[k])\nprint(read(r, k))\nif r[k] == null then print(\"none\") else print(\"some\")\nval d: {field} = {value}\nprint((r[k] ?? d) == d)\n"
        ));
        assert_eq!(out, vec!["null", "null", "none", "true"], "{field}");
    }
    let out = run(r#"
import { print } from "std/io"
type R = { "a": Int32 }
val key = (s: String): String => s
val m: AnyVal = { "a": 1 }
if m is R then
  print(m[key("nope")])
  print(m[key("nope")] ?? 5)
"#);
    assert_eq!(out, vec!["null", "5"]);
}

/// #1355: a packed record list written through `AnyVal` into a list whose element type is not a
/// plain record is held to that type, as one written into a `P[]` is.
#[test]
fn test_a_packed_record_list_is_checked_against_any_element_type() {
    let program = |slot: &str, value: &str| {
        format!(
            r#"import {{ print }} from "std/io"
type P = {{ "a": Int32 }}
type R = {{ "a": Int32, "kids": R[] }}
type Q = {{ "a": Float64, "kids": Q[] }}
type H = {{ "k": {slot} }}
val put = (x: AnyVal, v: AnyVal): Null => x["k"] = v
val h: H = {{ "k": [] }}
val q: Q = {{ "a": {value}, "kids": [] }}
q["kids"] = [q]
val qs: Q[] = [q]
put(h, qs)
val x = h["k"][0]
if x is P then print(x["a"])
"#
        )
    };
    for slot in ["R[]", "(R | Null)[]", "(P | Null)[]", "(P | Int32)[]"] {
        let fault = run_expecting_fault(&program(slot, "4.5"));
        assert!(fault.contains("not of the field's type"), "{slot}: {fault}");
    }
    for slot in ["(P | Null)[]", "(P | Int32)[]"] {
        let held = program(slot, "4.0").replace("q[\"kids\"] = [q]\n", "");
        assert_eq!(run(&held), vec!["4"], "{slot}");
    }
}

/// #1355: a record list whose values the slot's type can all read stays the one list, however its
/// records are laid out.
#[test]
fn test_a_wider_record_list_that_fits_stays_shared() {
    for slot in ["(P | Null)[]", "(P | Int32)[]"] {
        let src = format!(
            r#"import {{ print }} from "std/io"
type P = {{ "n": Int32 }}
type W = {{ "a": String, "n": Int32 }}
type H = {{ "k": {slot} }}
val put = (x: AnyVal, v: AnyVal): Null => x["k"] = v
val w: W = {{ "a": "first", "n": 7 }}
val ws: W[] = [w]
val h: H = {{ "k": [] }}
put(h, ws)
val x = h["k"][0]
if x is P then print(x["n"])
w["n"] = 8
print(h)
"#
        );
        assert_eq!(run(&src), vec!["7", r#"{"k": [{"a": "first", "n": 8}]}"#], "{slot}");
        run_asan_case(&src, true, true);
    }
}

/// #1311: converting whole floats for a recursive slot converts a shared value once, so it stays
/// shared, and a value that holds itself still does.
#[test]
fn test_converting_for_a_recursive_slot_keeps_sharing_and_cycles() {
    let src = r#"import { print } from "std/io"
import { range, for } from "std/iter"
type R = { "a": Int32, "kids": R[] }
val put = (x: AnyVal, v: AnyVal): Null => x["kids"] = v
val poke = (x: AnyVal): Null => x["kids"][0]["kids"][0]["a"] = 9
val peek = (x: AnyVal): AnyVal => x["kids"][1]["kids"][0]["a"]

val shared: R = { "a": 0, "kids": [] }
val child: AnyVal = { "a": 4.0, "kids": [] }
val p: AnyVal = { "a": 1, "kids": [child] }
val q: AnyVal = { "a": 2, "kids": [child] }
put(shared, [p, q])
poke(shared)
print(peek(shared))

val deep: R = { "a": 0, "kids": [] }
var tree: AnyVal = { "a": 4.0, "kids": [] }
range(0, 40).for(i => tree = { "a": 4.0, "kids": [tree, tree] })
put(deep, [tree])
print("stored")

val cyclic: R = { "a": 0, "kids": [] }
val node: AnyVal = { "a": 4.0, "kids": [] }
node["kids"] = [node]
put(cyclic, [node])
val set = (x: AnyVal): Null => x["kids"][0]["kids"][0]["kids"][0]["a"] = 7
set(cyclic)
val get = (x: AnyVal): AnyVal => x["kids"][0]["a"]
print(get(cyclic))
"#;
    assert_eq!(run(src), vec!["9", "stored", "7"]);
}

const TO_JSON_FIELDS: &str = r#"import { print } from "std/io"
import { toJson } from "std/json"

type Inner = { "a": Int32 }
type R = {
  "name": String,
  "list": String[],
  "rows": Inner[],
  "inner": Inner,
  "map": { String: Int32 },
  "maybe": Inner | Null,
  "either": String | Int32,
  "x": Float64,
  "a long key with \"quotes\"": Boolean
}

val byName: { String: Int32 } = { "k\n": 1 }
val row: R = {
  "name": "é\t\u{0001} and a string well over sixteen bytes long \\",
  "list": ["", "a", "日本"],
  "rows": [{ "a": 1 }, { "a": 2 }],
  "inner": { "a": 3 },
  "map": byName,
  "maybe": null,
  "either": "s",
  "x": 2.0,
  "a long key with \"quotes\"": true
}
print(toJson(row))
print(toJson([row, row]))
"#;

#[test]
fn test_to_json_of_record_fields_is_byte_for_byte() {
    let one = concat!(
        r#"{"name":"é\t\u0001 and a string well over sixteen bytes long \\","list":["","a","日本"],"#,
        r#""rows":[{"a":1},{"a":2}],"inner":{"a":3},"map":{"k\n":1},"maybe":null,"either":"s","x":2.0,"#,
        r#""a long key with \"quotes\"":true}"#
    );
    let want = vec![one.to_string(), format!("[{one},{one}]")];
    assert_eq!(run(TO_JSON_FIELDS), want);
    if let Some(out) = run_asan_case_full(TO_JSON_FIELDS, None, true, true, true) {
        assert_eq!(out, want);
    }
}

/// `toJson` writes a record's list, map and record fields from their slots, with no box around each.
#[test]
fn test_to_json_allocates_nothing_for_a_record_field() {
    let prog = |n: u32| format!(
        r#"import {{ print }} from "std/io"
import {{ toJson }} from "std/json"
import {{ map, range }} from "std/iter"
import {{ length }} from "std/array"
type R = {{ "tags": String[], "inner": {{ "a": Int32 }} }}
val rows: R[] = range(0, 400).map((i: Int32): R => {{ "tags": ["a"], "inner": {{ "a": i }} }})
range(0, {n}).map(i => toJson(rows).length())
print(length(rows))
"#
    );
    let few = leak_counts_with_leak_runtime_env(&prog(1), "to_json_fields_a", &[]);
    let more = leak_counts_with_leak_runtime_env(&prog(11), "to_json_fields_b", &[]);
    let (Some((_, few)), Some((_, more))) = (few, more) else { return };
    let per_call = (more - few) / 10;
    assert!(per_call < 100, "toJson of 400 records allocated {per_call} times");
}

/// #1311: a store that faults forgets the copies it had made, so a later store in the same thread does
/// not get the copy of a value that has changed since.
#[test]
fn test_a_faulting_store_forgets_its_copies() {
    let src = r#"import { print } from "std/io"
import { expect, toBe, test, suite, report } from "std/test"
type R = { "a": Int32, "kids": R[], "n": Int32 }
val put = (x: AnyVal, v: AnyVal): Null => x[0] = v
val peek = (x: AnyVal): AnyVal => x[0]["kids"][0]["a"]
val m: R[] = [{ "a": 0, "kids": [], "n": 0 }]
val child: AnyVal = { "a": 4.0, "kids": [], "n": 0 }
val faulting = test("faults after converting the shared child", () =>
  put(m, { "a": 1, "kids": [child], "n": "x" })
  return [expect(1).toBe(1)])
val after = test("stores the changed child", () =>
  child["a"] = 5.0
  put(m, { "a": 1, "kids": [child], "n": 0 })
  print("read ${peek(m)}")
  return [expect(1).toBe(1)])
val failed = suite("stores", [faulting, after]).report()
print("failed ${failed}")
"#;
    let out = run(src);
    assert!(out.iter().any(|l| l == "read 5") && out.iter().any(|l| l == "failed 1"), "{out:?}");
}

/// A spread of a record that dies at that build writes into it; these keep the counts it reads.
#[test]
fn test_a_spread_of_a_dying_record_reads_every_old_value_before_writing() {
    let src = r#"import { print } from "std/io"
import { range, reduce, for } from "std/iter"

type S = { "a": String, "b": String, "n": Int64, "xs": Int32[], "o": String | Null }

val swap = (s: S): String =>
  var cur: S = { ...s }
  range(0, 3).for(i => cur = { ...cur, "a": cur["b"], "b": cur["a"], "n": cur["n"] + 1 })
  return "${cur["a"]} ${cur["b"]} ${cur["n"]}"

val first: S = { "a": "left ${1}", "b": "right ${2}", "n": 0, "xs": [1, 2], "o": "some ${3}" }
print(swap(first))
print("${first["a"]} ${first["b"]} ${first["n"]}")

val kept = range(0, 3).reduce(first, (acc: S, i): S =>
  val old = acc["a"]
  val xs = acc["xs"]
  val next: S = { ...acc, "a": "new ${i}", "xs": [i], "o": acc["a"], "b": "${old} ${xs}" }
  return next)
print("${kept["a"]} | ${kept["b"]} | ${kept["o"]} | ${kept["xs"]}")

val read = (s: S): String => "${s["a"]}/${s["n"]}"
var seen: S = { ...first }
range(0, 3).for(i => seen = { ...seen, "n": seen["n"] + 1, "a": read(seen) })
print("${seen["a"]} ${seen["n"]}")
"#;
    assert_eq!(
        run(src),
        vec![
            "right 2 left 1 3",
            "left 1 right 2 0",
            "new 2 | new 1 [1] | new 1 | [2]",
            "left 1/0/1/2 3",
        ]
    );
}

#[test]
fn test_a_spread_does_not_write_into_a_record_something_else_can_see() {
    let src = r#"import { print } from "std/io"
import { range, reduce, for } from "std/iter"
import { push } from "std/array"

type R = { "n": Int64, "name": String }

val make = (): R => { "n": 0, "name": "r ${1}" }

var shared: R = make()
val watch = (): Int64 => shared["n"]
val before = shared
shared = { ...shared, "n": 1 }
print("${before["n"]} ${watch()}")

val boxed = (): Null =>
  var cell: R = make()
  val peek = (): R => cell
  val held = peek()
  cell = { ...cell, "n": 2 }
  print("${held["n"]} ${peek()["n"]}")
boxed()

val xs: R[] = [make(), make()]
val alias = xs
val one = xs[0]
range(0, 2).for(i => xs[i] = { ...xs[i], "n": xs[i]["n"] + 5 })
print("${one["n"]} ${alias[0]["n"]} ${alias[1]["n"]}")

val ys: R[] = [make(), make(), make()]
ys.for((y: R, i) => ys[i] = { ...y, "n": y["n"] + i })
print("${ys[0]["n"]} ${ys[1]["n"]} ${ys[2]["n"]}")

val zs: R[] = [make(), make()]
zs[1] = { ...zs[0], "n": 9 }
print("${zs[0]["n"]} ${zs[1]["n"]}")

val all: R[] = []
val last = range(0, 3).reduce(make(), (acc: R, i): R =>
  all.push(acc)
  val next: R = { ...acc, "n": acc["n"] + 1 }
  return next)
print("${all[0]["n"]} ${all[1]["n"]} ${all[2]["n"]} ${last["n"]}")

type Box = { "r": R }
val b: Box = { "r": make() }
val was = b["r"]
range(0, 3).for(i => b["r"] = { ...b["r"], "n": b["r"]["n"] + 1 })
print("${was["n"]} ${b["r"]["n"]}")

type Wide = { "n": Int64, "name": String, "extra": Int64 }
val narrowed = (w: Wide): R =>
  var r: R = w
  r = { ...r, "n": 4 }
  return r
val w: Wide = { "n": 3, "name": "w ${1}", "extra": 8 }
val small = narrowed(w)
print("${w["n"]} ${w["extra"]} ${small["n"]}")
"#;
    assert_eq!(run(src), vec!["0 1", "0 2", "0 5 5", "0 1 2", "0 9", "0 1 2 3", "0 3", "3 8 4"]);
}

/// The accumulator of a fold is one record however many steps it takes.
#[test]
fn test_a_spread_accumulator_is_not_allocated_each_step() {
    let src = r#"import { print } from "std/io"
import { range, reduce, for } from "std/iter"

type S = { "n": Int64, "hits": Int64, "name": String }

val start: S = { "n": 0, "hits": 0, "name": "s ${1}" }
val folded = range(0, 3000).reduce(start, (acc: S, i): S => { ...acc, "n": acc["n"] + i })
var s: S = { ...start }
range(0, 3000).for(i => s = { ...s, "hits": s["hits"] + 1 })
val xs: S[] = [{ ...start }]
range(0, 3000).for(i => xs[0] = { ...xs[0], "n": xs[0]["n"] + 1 })
print("${folded["n"]} ${s["hits"]} ${xs[0]["n"]} ${folded["name"]} ${start["n"]}")
"#;
    assert_eq!(run(src), vec!["4498500 3000 3000 s 1 0"]);
    let Some((live, total)) = leak_counts_with_leak_runtime_env(src, "spread_reuse", &[]) else {
        eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)");
        return;
    };
    let (live_big, total_big) = leak_counts_with_leak_runtime_env(&src.replace("3000", "30000").replace("4498500", "449985000"), "spread_reuse_big", &[]).unwrap();
    assert_eq!(live, live_big, "records leaked");
    assert!(total_big < total + 100, "a record per step: {total} -> {total_big}");
}

#[test]
fn test_a_fault_while_building_a_spread_leaves_the_record() {
    let src = r#"import { print } from "std/io"
import { expect, toBe, test, suite, report } from "std/test"
type R = { "n": Int32, "name": String }
var r: R = { "n": 1, "name": "r ${1}" }
val none: Int32[] = []
val faulting = test("faults", () =>
  r = { ...r, "name": "changed ${2}", "n": none[3] }
  return [expect(1).toBe(1)])
val failed = suite("stores", [faulting]).report()
print("${r["n"]} ${r["name"]} ${failed}")
"#;
    assert!(run(src).iter().any(|l| l == "1 r 1 1"));
}

/// #1361: a list stored in a recursive record through `AnyVal` holds records afterwards, so a write
/// through a typed chain, or through a `val` of an element, reaches it.
#[test]
fn test_a_typed_write_reaches_a_recursive_list_stored_through_anyval() {
    let src = r#"import { print } from "std/io"
type R = { "a": Int32, "kids": R[] }
val put = (x: AnyVal, v: AnyVal): Null => x["kids"] = v
val peek = (x: AnyVal): AnyVal => x["kids"][0]["kids"][0]["a"]

val r: R = { "a": 0, "kids": [] }
val w: AnyVal = [{ "a": 1, "kids": [{ "a": 4, "kids": [] }] }]
put(r, w)
r["kids"][0]["a"] = 8
print(r["kids"][0]["a"])
r["kids"][0]["kids"][0]["a"] = 9
print(peek(r))
val first = r["kids"][0]
first["a"] = 11
print(r["kids"][0]["a"])
print(w)
"#;
    assert_eq!(run(src), vec!["8", "9", "11", r#"[{"a": 11, "kids": [{"a": 9, "kids": []}]}]"#]);
}

/// #1361: the same with the types declared the other way round and `null` members, spelled with the
/// element type written out and named.
#[test]
fn test_a_typed_write_reaches_a_stored_recursive_list_with_null_members() {
    let head = r#"import { print } from "std/io"
val put = (x: AnyVal, v: AnyVal): Null => x["kids"] = v
val peek = (x: AnyVal): AnyVal => x["kids"][1]["kids"][1]["a"]

val w: AnyVal = [null, { "kids": [null, { "kids": [], "a": 4 }], "a": 1 }]
"#;
    let top = r#"val r: Node = { "kids": [], "a": 0 }
put(r, w)
val first = r["kids"][1]
if first != null then
  first["a"] = 8
"#;
    let written_out = format!(
        "{head}type Node = {{ \"kids\": (Node | Null)[], \"a\": Int32 }}\n{top}  val second = first[\"kids\"][1]\n  if second != null then\n    second[\"a\"] = 9\nprint(peek(r))\nprint(w)\n"
    );
    assert_eq!(run(&written_out), vec!["9", r#"[null, {"kids": [null, {"kids": [], "a": 9}], "a": 8}]"#]);
    let named = format!("{head}type Node = {{ \"kids\": Child[], \"a\": Int32 }}\ntype Child = Node | Null\n{top}print(peek(r))\nprint(w)\n");
    assert_eq!(run(&named), vec!["4", r#"[null, {"kids": [null, {"kids": [], "a": 4}], "a": 8}]"#]);
}

#[test]
fn test_a_record_of_a_recursive_type_stored_in_a_map_through_a_record_field_is_shared() {
    let source = r##"import { print } from "std/io"

type Node = { "children": { String: Node }, "end": Boolean }

type Index = { "journeys": { String: { String: Node } } }

val newNode = (): Node => { "children": {}, "end": false }

val store = (index: Index, from: String, to: String): Node =>
  val node = newNode()
  index["journeys"][from] = { "${to}": node }
  return node

val index: Index = { "journeys": {} }
val node = store(index, "a", "b")
node["end"] = true

print(node["end"])
print(index["journeys"]["a"]["b"]["end"])
"##;
    for asan in [false, true] {
        if let Some(out) = run_asan_case(source, asan, false) {
            assert_eq!(out, ["true", "true"], "asan {asan}");
        }
    }
}

#[test]
fn test_a_list_of_items_holding_a_recursive_union_is_shared_by_the_record_put_in_another() {
    let source = r##"import { print } from "std/io"
import { length, push } from "std/array"
type S = { "kind": "s", "n": Int32 }
type L = { "kind": "l", "from": C, "to": C }
type C = S | L
type Item = { "id": String, "service": C }
type Box = { "items": Item[] }
type Outer = { "box": Box, "found": Int32 }
val fb: Box = { "items": [] }
val item: Item = { "id": "a", "service": { "kind": "s", "n": 1 } }
val o: Outer = { "box": fb, "found": 0 }
val b = o["box"]
b["items"].push(item)
print("fb ${length(fb["items"])} b ${length(b["items"])}")
"##;
    for asan in [false, true] {
        if let Some(out) = run_asan_case(source, asan, false) {
            assert_eq!(out, ["fb 1 b 1"], "asan {asan}");
        }
    }
}

const SHELL_DROP_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { length } from "std/array"
import { async, await } from "std/async"
type Leaf = { "tag": String }
type Out = { "name": String, "items": Int32[], "leaf": Leaf, "v": Int32 | String }
val mk = (i: Int32): Out =>
  val name = "n${toString(i)}"
  return { "name": name, "items": [i, i], "leaf": { "tag": "t${toString(i)}" }, "v": if i % 2 == 0 then i else "s${toString(i)}" }
val relay = (i: Int32): Out => mk(i)
val sumIt = (n: Int32, at: Int32): Int32 =>
  var total = 0
  val xs = [1]
  range(0, n).for(i =>
    val c = relay(i)
    val d = c
    val bad = if i == at then xs[i] else 0
    total = total + length(d["name"]) + length(c["items"]) + length(c["leaf"]["tag"]) + bad
  )
  return total
val inWorker = await(async(() => sumIt(ROUNDS, 3)))
match inWorker
  is Error => print("caught")
  else => print("no fault")
print(toString(sumIt(ROUNDS, -1)))
"#;

#[test]
fn test_a_record_shell_drops_its_heap_fields_without_its_header() {
    let src = SHELL_DROP_SRC.replace("ROUNDS", "100");
    let ir = build_ir(&src);
    assert!(ir.contains("@\"__dropf_") || ir.contains("@__dropf_"), "a never-retained shell releases its fields directly:\n{ir}");
    assert_eq!(run(&src), vec!["caught", "780"]);
    let few = leak_counts_with_leak_runtime_env(&src, "shell_drop_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&SHELL_DROP_SRC.replace("ROUNDS", "800"), "shell_drop_b", &[]);
    if let (Some((live_a, _)), Some((live_b, _))) = (few, many) {
        assert_eq!(live_a, live_b, "a record shell's fields leaked per iteration");
    }
}


/// Records reached through a frozen list, another thread's result, a captured `var`, another spelling of
/// the type and a union.
#[test]
fn test_a_spread_keeps_frozen_shared_and_captured_records() {
    let src = r#"import { print } from "std/io"
import { range, reduce, for } from "std/iter"
import { async, await, frozen } from "std/async"

type R = { "n": Int64, "name": String, "v": Int64 | String }
type Same = { "v": String | Int64, "name": String, "n": Int64 }

val make = (): R => { "n": 1, "name": "r ${1}", "v": "v ${2}" }

val cold: R[] = frozen([make()])
val bump = (): Null =>
  var c: R = cold[0]
  range(0, 3).for(i => c = { ...c, "n": c["n"] + 1 })
  print("${c["n"]} ${cold[0]["n"]}")
bump()

val got = await(async(() => make()))
val received: R = if got is R then got else make()
var mine: R = received
range(0, 3).for(i => mine = { ...mine, "n": mine["n"] + 1 })
print("${received["n"]} ${received["name"]} ${mine["n"]}")

val counted = (): Null =>
  var total: R = make()
  val read = (): String => "${total["n"]} ${total["v"]}"
  range(0, 3).for(i => total = { ...total, "n": total["n"] + 1, "v": read() })
  print(read())
counted()

val spelled = (s: Same): Null =>
  var cur: R = make()
  range(0, 3).for(i => cur = { ...s, "n": s["n"] + i, "v": cur["v"] })
  print("${cur["n"]} ${cur["name"]} ${cur["v"]} ${s["n"]} ${s["v"]}")
spelled({ "n": 10, "name": "same ${1}", "v": "u ${3}" })
"#;
    assert_eq!(run(src), vec!["4 1", "1 r 1 4", "4 3 2 1 v 2", "12 same 1 v 2 10 u 3"]);
}

#[test]
fn test_a_reducer_passed_by_name_does_not_allocate_a_record_per_step() {
    let src = r#"import { print } from "std/io"
import { range, reduce } from "std/iter"

type S = { "seen": Int32, "owner": String, "status": String }

val apply = (s: S, i: Int32): S =>
  if i % 2 == 0 then return { ...s, "seen": s["seen"] + 1, "status": "even" }
  return { ...s, "seen": s["seen"] + 1, "status": "odd" }

val start: S = { "seen": 0, "owner": "o ${1}", "status": "new" }
val end = range(0, 3000).reduce(start, apply)
print("${end["seen"]} ${end["status"]} ${end["owner"]} ${start["seen"]} ${start["status"]}")
"#;
    assert_eq!(run(src), vec!["3000 odd o 1 0 new"]);
    let Some((live, total)) = leak_counts_with_leak_runtime_env(src, "named_reducer", &[]) else {
        eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)");
        return;
    };
    let big = src.replace("3000", "30000");
    let (live_big, total_big) = leak_counts_with_leak_runtime_env(&big, "named_reducer_big", &[]).unwrap();
    assert_eq!(live, live_big, "records leaked");
    assert!(total_big < total + 100, "a record per step: {total} -> {total_big}");
}

/// The start of the fold and states something else holds: saved during the loop, frozen, received
/// from a thread, and at a fault part-way inside one.
#[test]
fn test_a_reducer_passed_by_name_keeps_the_states_something_else_holds() {
    let src = r#"import { print } from "std/io"
import { range, reduce, for } from "std/iter"
import { push } from "std/array"
import { async, await, frozen } from "std/async"

type S = { "n": Int32, "name": String }

val start: S = { "n": 0, "name": "s ${1}" }
val cold: S[] = frozen([{ "n": 100, "name": "cold ${1}" }])
val none: Int32[] = []

val step = (s: S, i: Int32): S => { ...s, "n": s["n"] + 1, "name": "at ${i}" }
val faulty = (s: S, i: Int32): S => { ...s, "name": "at ${i}", "n": s["n"] + (if i == 2 then none[i] else 1) }

val saved = (): Null =>
  val seen: S[] = []
  val keep = (s: S, i: Int32): S =>
    seen.push(s)
    return { ...s, "n": s["n"] + 1 }
  val end = range(0, 3).reduce(start, keep)
  print("${end["n"]} ${seen[0]["n"]} ${seen[1]["n"]} ${seen[2]["n"]}")

saved()
val a = range(0, 3).reduce(start, step)
val b = range(0, 3).reduce(start, step)
print("${a["n"]} ${b["n"]} ${start["n"]} ${start["name"]}")
val c = range(0, 3).reduce(cold[0], step)
print("${c["n"]} ${cold[0]["n"]} ${cold[0]["name"]}")
val got = await(async(() => range(0, 3).reduce(start, faulty)))
match got
  is Error => print("fault ${start["n"]} ${start["name"]}")
  else => print("no fault")
val there = await(async(() => range(0, 3).reduce(start, step)))
val mine: S = if there is S then there else start
val more = range(0, 3).reduce(mine, step)
print("${mine["n"]} ${more["n"]}")
"#;
    let expected =
        vec!["3 0 1 2", "3 3 0 s 1", "103 100 cold 1", "fault 0 s 1", "3 6"];
    assert_eq!(run(src), expected);
    for asan in [false, true] {
        if let Some(out) = run_asan_case(src, asan, false) {
            assert_eq!(out, expected, "asan {asan}");
        }
    }
}

#[test]
fn test_a_reducer_passed_by_name_is_counted_by_coverage() {
    let dir = std::env::temp_dir().join(format!("lin_named_reducer_cov_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("m.lin"),
        r#"import { range, reduce } from "std/iter"
type S = { "n": Int32, "name": String }
export val apply = (s: S, i: Int32): S => { ...s, "n": s["n"] + i }
export val run = (start: S): S => range(0, 4).reduce(start, apply)
"#,
    )
    .unwrap();
    fs::write(
        dir.join("m.test.lin"),
        r#"import { run } from "m"
import { expect, toBe, test, suite, report } from "std/test"
val failed = suite("s", [test("runs", () => [expect(run({ "n": 0, "name": "x" })["n"]).toBe(6)])]).report()
"#,
    )
    .unwrap();
    let out = lin_cmd()
        .args(["test", "--coverage", "--format", "llvm-cov", "--output", "o.info", "m.test.lin"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if text.contains("cannot open") && text.contains("libclang_rt.profile") {
        eprintln!("NOT RUN: clang's coverage runtime (libclang_rt.profile) is missing");
        fs::remove_dir_all(&dir).ok();
        return;
    }
    assert!(out.status.success(), "{text}");
    let info = fs::read_to_string(dir.join("o.info")).unwrap();
    let ran = info.lines().any(|l| l.starts_with("FNDA:") && !l.starts_with("FNDA:0,") && l.ends_with("_apply"));
    assert!(ran, "the reducer is not counted:\n{info}");
    fs::remove_dir_all(&dir).ok();
}

/// A function used as a value before its declaration takes records in the layout its own body does.
#[test]
fn test_a_record_function_used_as_a_value_before_its_declaration() {
    let src = r#"import { print } from "std/io"
import { range, reduce, map } from "std/iter"
type S = { "n": Int32, "name": String }
val s0: S = { "n": 0, "name": "x ${1}" }
val go = (): Null =>
  val alias = bump
  val held = { "f": bump }
  val field = held["f"]
  print("${alias(s0)["n"]} ${field(s0)["n"]} ${range(0, 3).reduce(s0, late)["n"]}")
  print([s0, s0].map(bump))
val bump = (s: S): S => { "n": s["n"] + 1, "name": s["name"] }
val late = (s: S, i: Int32): S => { ...s, "n": s["n"] + i }
go()
"#;
    let expected = ["1 1 3", r#"[{"n": 1, "name": "x 1"}, {"n": 1, "name": "x 1"}]"#];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
}

/// Boxed values converted to one record layout in several places share a function: a record of that layout
/// is still the same record, and a wider one or a map still a copy.
#[test]
fn test_a_record_converted_in_several_places() {
    let src = r#"import { print } from "std/io"
type Tag = { "label": String }
type Item = { "id": Int32, "name": String, "tags": Tag[], "note": String | Null }
type Wide = { "extra": String, "id": Int32, "name": String, "tags": Tag[], "note": String | Null }
val bump = (i: Item): Int32 =>
  i["id"] = i["id"] + 100
  return i["id"]
val peek = (i: Item): Int32 => i["id"] + 100
val first = (v: AnyVal): Int32 => if v is Item then peek(v) else -1
val second = (v: AnyVal): Int32 => if v is Item then peek(v) else -2
val third = (v: AnyVal): String => if v is Item then "${v["name"]} ${peek(v)} ${v["tags"]} ${v["note"]}" else "-"
val change = (v: AnyVal): Int32 => if v is Item then bump(v) else -3
val go = (n: Int32): Null =>
  val item: Item = { "id": n, "name": "a ${n}", "tags": [{ "label": "t ${n}" }], "note": null }
  val wide: Wide = { "extra": "x ${n}", "id": n, "name": "w ${n}", "tags": [{ "label": "u ${n}" }], "note": "m ${n}" }
  val loose: AnyVal = { "id": n, "name": "l ${n}", "tags": [{ "label": "v ${n}" }] }
  print("${change(item)} ${change(item)} ${item["id"]}")
  print("${first(wide)} ${second(wide)} ${wide["id"]}")
  print("${first(loose)} ${second(loose)} ${loose["id"]}")
  print(third(item))
  print(third(wide))
  print(third(loose))
  print("${first("no")} ${third(null)}")
go(1)
"#;
    let expected = [
        "101 201 201",
        "101 101 1",
        "101 101 1",
        r#"a 1 301 [{"label": "t 1"}] null"#,
        r#"w 1 101 [{"label": "u 1"}] m 1"#,
        r#"l 1 101 [{"label": "v 1"}] null"#,
        "-1 -",
    ];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
    let lost = src.replace("go(1)\n", "val wider: Wide = { \"extra\": \"\", \"id\": 1, \"name\": \"n\", \"tags\": [], \"note\": null }\nprint(change(wider))\n");
    assert!(run_expect_err(&lost).contains("this record was copied when it was converted"));
}

/// Field reads and `is` tests on a union held as a box: variants kept as maps (a list of the union
/// keeps them so) and records boxed by pointer in `T | Error`, with writes between the reads.
#[test]
fn test_narrowed_field_reads_of_a_boxed_union() {
    let src = r#"
import { print } from "std/io"
import { push, length } from "std/array"
import { range, for } from "std/iter"

type Leaf = { "kind": "leaf", "name": String, "n": Int32, "flag": Boolean, "w": Float64, "big": Int64 }
type Node = { "kind": "node", "name": String, "kids": T[] }
type T = Leaf | Node
type U = { "name": String, "n": Int32 }

val show = (t: T): String =>
  match t
    is Leaf => "${t["name"]} ${t["n"]} ${t["flag"]} ${t["w"]} ${t["big"]}"
    is Node => "${t["name"]} ${t["kids"].length()}"

val rename = (t: T): String =>
  match t
    is Leaf =>
      val before = t["name"]
      t["name"] = "${before}!"
      return "${before} ${t["name"]}"
    is Node =>
      val kids = t["kids"]
      t["kids"] = []
      kids.push({ "kind": "leaf", "name": "x", "n": 7, "flag": false, "w": 1.5, "big": 5 })
      return "${kids.length()} ${t["kids"].length()}"

val find = (i: Int32): U | Error =>
  if i < 0 then return { "type": "error", "message": "none" }
  return { "name": "u${i}", "n": i }

val touch = (x: U | Error): String =>
  match x
    is Error => x["message"]
    is U =>
      val a = x["name"]
      x["name"] = "${a}?"
      return "${a} ${x["name"]} ${x["n"]}"

var last = ""
range(0, 500).for(i =>
  val a: T = { "kind": "leaf", "name": "leaf${i}", "n": i, "flag": i % 2 == 0, "w": 2.25, "big": 9000000000 }
  val b: T = { "kind": "node", "name": "node${i}", "kids": [a] }
  val u = find(i)
  last = "${show(a)} | ${show(b)} | ${rename(a)} | ${rename(b)} | ${show(a)} | ${touch(u)} | ${touch(u)} | ${touch(find(-1))}"
)
print(last)
"#;
    let expected = [
        "leaf499 499 false 2.25 9000000000 | node499 1 | leaf499 leaf499! | 2 0 | leaf499! 499 false 2.25 9000000000 | u499 u499? 499 | u499? u499?? 499 | none",
    ];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
}

/// A record stored into a map slot of its own type is held by the map, not copied, and the map's
/// reference to it is counted.
#[test]
fn test_record_stored_in_a_map_is_shared_and_counted() {
    let src = r#"
import { print } from "std/io"
import { range, for } from "std/iter"

type U = { "name": String, "n": Int32 }

val store: { String: U } = {}
val byId: { Int32: U } = {}
val held: U = { "name": "held", "n": 1 }
store["h"] = held
held["n"] = 2
val back = store["h"]
if back != null then back["name"] = "renamed"
print("${store["h"]} ${held}")
range(0, 1000).for(i =>
  val fresh: U = { "name": "f${i}", "n": i }
  store["a"] = fresh
  store["b"] = fresh
  byId[1] = fresh
  byId[2] = fresh
  store["a"] = held
  byId[1] = held
)
print("${store["a"]} ${store["b"]} ${byId[1]} ${byId[2]}")
"#;
    let expected = [
        r#"{"name": "renamed", "n": 2} {"name": "renamed", "n": 2}"#,
        r#"{"name": "renamed", "n": 2} {"name": "f999", "n": 999} {"name": "renamed", "n": 2} {"name": "f999", "n": 999}"#,
    ];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_match_in_statement_position_runs_its_arm() {
    let src = r#"
import { print } from "std/io"
import { range, for } from "std/iter"

type A = { "kind": "a", "n": Int32 }
type B = { "kind": "b", "s": String }
type E = A | B

val seen: { String: Int32 } = {}
var other = 0
val note = (e: E): Int32 =>
  match e
    is A => seen["a"] = (seen["a"] ?? 0) + e["n"]
    is B => if e["s"] == "x" then other = other + 1 else seen[e["s"]] = 1
  return other

var total = 0
range(0, 6).for(i =>
  val e: E = if i % 2 == 0 then { "kind": "a", "n": i } else { "kind": "b", "s": if i == 1 then "x" else "y" }
  total = note(e)
)
print("${seen} ${total}")
"#;
    let expected = [r#"{"a": 6, "y": 1} 1"#];
    assert_eq!(run(src), expected);
}

/// Narrowed reads of a boxed union whose value is a record of another layout, a sum node or a map: a list
/// read through one outlives the read, and a number is converted as the record conversion converts it.
#[test]
fn test_narrowed_reads_of_a_boxed_union_from_other_layouts() {
    let src = r#"
import { print } from "std/io"
import { push, length } from "std/array"
import { range, for } from "std/iter"
import { fromJson, toJson } from "std/json"

type P = { "a": Int32 }
type Leaf = { "kind": "leaf", "items": (Int32 | String)[], "ps": (P | Int32)[], "name": String, "w": Float64 }
type Node = { "kind": "node", "kids": T[] }
type T = Leaf | Node
type Flat = { "kind": "leaf", "items": Int32[], "ps": P[], "name": String, "w": Float64, "extra": String }
type Other = { "kind": "other", "n": Int32 }
type Sum = Flat | Other

val show = (t: T): String =>
  match t
    is Leaf =>
      val items = t["items"]
      val ps = t["ps"]
      val name = t["name"]
      return "${items} ${items.length()} ${ps} ${name} ${t["w"]} ${t["items"]} ${t["ps"]}"
    is Node => "node ${t["kids"].length()}"

val try = (v: AnyVal): String =>
  if v is Leaf then
    val t: T = v
    return "${show(t)} ${show(v)}"
  return "no"

var last = ""
range(0, 200).for(i =>
  val flat: Flat = { "kind": "leaf", "items": [i, i + 1], "ps": [{ "a": i }], "name": "flat${i}", "w": 2.5, "extra": "e${i}" }
  val s: Sum = { "kind": "leaf", "items": [i, i + 2], "ps": [{ "a": i }, { "a": 2 }], "name": "sum${i}", "w": 2.5, "extra": "s${i}" }
  val wide: AnyVal = { "extra": "x${i}", "w": 1.5, "name": "wide${i}", "ps": [3, { "a": i }], "items": [i, "s${i}"], "kind": "leaf" }
  val missing: AnyVal = { "kind": "leaf", "name": "m${i}" }
  val asFlat: AnyVal = flat
  val asSum: AnyVal = s
  val mapped: T = { "kind": "leaf", "items": [i], "ps": [], "name": "lit${i}", "w": 3 }
  last = "${try(asFlat)} | ${try(asSum)} | ${try(wide)} | ${try(missing)} | ${show(mapped)}"
)
print(last)
"#;
    let expected = [
        r#"[199, 200] 2 [{"a": 199}] flat199 2.5 [199, 200] [{"a": 199}] [199, 200] 2 [{"a": 199}] flat199 2.5 [199, 200] [{"a": 199}] | [199, 201] 2 [{"a": 199}, {"a": 2}] sum199 2.5 [199, 201] [{"a": 199}, {"a": 2}] [199, 201] 2 [{"a": 199}, {"a": 2}] sum199 2.5 [199, 201] [{"a": 199}, {"a": 2}] | [199, "s199"] 2 [3, {"a": 199}] wide199 1.5 [199, "s199"] [3, {"a": 199}] [199, "s199"] 2 [3, {"a": 199}] wide199 1.5 [199, "s199"] [3, {"a": 199}] | no | [199] 1 [] lit199 3.0 [199] []"#,
    ];
    assert_eq!(run(src), expected);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, expected);
    }
}

/// A field read of a record converted inside one arm is not a view of it past the join.
#[test]
fn test_field_of_a_record_converted_in_one_arm_outlives_it() {
    let src = r#"import { print } from "std/io"

type P = { "k": String }
type U = P | Int32

val f = (x: U): Null =>
  val seen = if x is P then x["k"] else "not P"
  print(seen == "a")
  print("${seen}")

val g = (): Null =>
  val v: P = { "k": "a" }
  val xs: U[] = [v, 1]
  val u = xs[0]
  v["k"] = "zz"
  val seen = if u is P then u["k"] else "not P"
  print("got ${seen}")
  val w = xs[1]
  val other = if w is P then w["k"] else "not P"
  print(other == "not P")

val u: U = { "k": "a" }
f(u)
f(2)
g()
"#;
    let want = vec!["true", "a", "false", "not P", "got zz", "true"];
    assert_eq!(run_rc_exact(src), want);
    if let Some(got) = run_asan_case(src, true, true) {
        assert_eq!(got, want);
    }
}


const FIELD_THROUGH_NULLABLE: &str = r#"
import { print } from "std/io"
import { range, for } from "std/iter"
import { push, length } from "std/array"

type Address = { "city": String | Null, "tag": Int32 | String }
type Profile = { "address": Address | Null }

val make = (n: Int32): Profile => { "address": { "city": "city${n}", "tag": "tag${n}" } }

val def = (p: Profile): String =>
  val city = p["address"]["city"] ?? "none"
  return "${city}:${p["address"]["city"]}:${p["address"]["tag"]}"

val same = (p: Profile): Boolean => (p["address"]["city"] ?? "none") == "city1"

val kind = (p: Profile): Int32 =>
  val t = p["address"]["tag"]
  match t
    is String => return 1
    is Int32 => return 2
    else => return 3

val change = (a: Address | Null): Null =>
  if a != null then
    a["city"] = "changed${1 + 1}"
    a["tag"] = 7
  return null

val written = (p: Profile): String =>
  val city = p["address"]["city"] ?? "none"
  val c = p["address"]["city"]
  val t = p["address"]["tag"]
  change(p["address"])
  return "${city} ${c} ${t} ${p["address"]["city"]}"

val between = (p: Profile): String =>
  val c = p["address"]["city"]
  val a = p["address"]
  if a != null then a["city"] = "other${2}"
  return "${c ?? "none"}"

val dropped = (p: Profile): String =>
  var q = p
  val c = q["address"]["city"]
  q = make(9)
  return "${c} ${q["address"]["city"]}"

val kept: String[] = []
val keep = (p: Profile): Null =>
  val city = p["address"]["city"] ?? "none"
  kept.push(city)
  return null

val gives = (p: Profile): String => p["address"]["city"] ?? "none"

range(0, 3).for(i =>
  val p = make(i)
  val empty: Profile = { "address": null }
  keep(p)
  print("${def(p)} ${def(empty)} ${same(p)} ${kind(p)} ${kind(empty)} ${gives(p)}")
  print("${between(make(i))} ${dropped(make(i))} ${written(p)}")
)
print("${kept}")
"#;

// A union field read through a nullable record is a view of the record's slot while only read, and
// has its own box wherever the slot may be written before the last use.
#[test]
fn test_union_field_through_a_nullable_record() {
    let want: Vec<String> = (0..3)
        .flat_map(|i| {
            [
                format!("city{i}:city{i}:tag{i} none:null:null {} 1 3 city{i}", i == 1),
                format!("city{i} city{i} city9 city{i} city{i} tag{i} changed2"),
            ]
        })
        .chain([r#"["city0", "city1", "city2"]"#.to_string()])
        .collect();
    assert_eq!(run_rc_exact(FIELD_THROUGH_NULLABLE), want);
    if let Some(got) = run_asan_case(FIELD_THROUGH_NULLABLE, true, true) {
        assert_eq!(got, want);
    }
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_clone_{}.lin", id));
    let bin = ws.join(format!("target/lin_test_clone_{}", id));
    std::fs::write(&src, FIELD_THROUGH_NULLABLE).unwrap();
    for name in ["def", "same", "kind"] {
        let out = lin_cmd()
            .env("LIN_DUMP_FINAL_IR", name)
            .env("LIN_BUILD_CACHE", "0")
            .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .output()
            .unwrap();
        let ir = String::from_utf8_lossy(&out.stderr);
        assert!(ir.contains("FieldGet {"), "no field read in {name}: {ir}");
        assert!(!ir.contains("CloneBox {"), "{name} copies a field it only reads:\n{ir}");
    }
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&bin);
}


/// A field read through a chain of nullable records, handed straight to every kind of reader.
#[test]
fn test_a_field_read_through_a_chain_reaches_every_reader() {
    // (field, its value at depth `n`, what printing that value gives)
    let fields = |n: usize| {
        [
            ("s", format!("\"s{n}\""), format!("s{n}")),
            ("i", format!("{n}"), format!("{n}")),
            ("b", "true".to_string(), "true".to_string()),
            ("l", format!("[\"l{n}\"]"), format!("[\"l{n}\"]")),
            ("r", format!("{{ \"k\": \"k{n}\" }}"), format!("{{\"k\": \"k{n}\"}}")),
            ("z", "null".to_string(), "null".to_string()),
        ]
    };
    let record = |n: usize, inner: Option<String>| {
        let mut out: Vec<String> = fields(n).iter().map(|(f, v, _)| format!("\"{f}\": {v}")).collect();
        out.extend(inner.map(|i| format!("\"in\": {i}")));
        format!("{{ {} }}", out.join(", "))
    };
    let value = record(1, Some(record(2, Some(record(3, None)))));
    let mut readers = String::new();
    let mut names = Vec::new();
    let mut want = Vec::new();
    for (depth, path) in [(1, "p"), (2, "p[\"in\"]"), (3, "p[\"in\"][\"in\"]")] {
        for (field, literal, printed) in fields(depth) {
            let x = format!("{path}[\"{field}\"]");
            let quoted = if field == "s" { format!("\"{printed}\"") } else { printed.clone() };
            let listed = format!("[{quoted}]");
            let null = printed == "null";
            let mut cases = vec![
                (format!("print(\"${{{x}}}\")"), printed.clone()),
                (format!("print(\"a ${{{x}}} b\")"), format!("a {printed} b")),
                (format!("print({x} == {literal})"), "true".to_string()),
                (format!("print(show({x}))"), format!("<{printed}>")),
                (format!("print(match {x}\n    is Null => \"none\"\n    else => \"some\")"), if null { "none" } else { "some" }.to_string()),
                (format!("print([{x}])"), listed),
                (format!("print({x})"), printed.clone()),
                (format!("print(toString({x}))"), printed.clone()),
                (format!("print(toJson({x}))"), if field == "s" { quoted.clone() } else if field == "r" { format!("{{\"k\":\"k{depth}\"}}") } else { printed.clone() }),
            ];
            if field == "s" {
                cases.push((format!("print(length({x} ?? \"\"))"), "2".to_string()));
                cases.push((format!("val d: {{ String: Int32 }} = {{ \"s{depth}\": 7 }}\n  print(\"${{d[{x} ?? \"\"]}}\")"), "7".to_string()));
            }
            if field == "l" {
                cases.push((format!("print(length({x} ?? []))"), "1".to_string()));
            }
            for (body, expected) in cases {
                let name = format!("read{}", names.len());
                readers.push_str(&format!("val {name} = (p: Top | Error): Null =>\n  {body}\n\n"));
                names.push(name);
                want.push(expected);
            }
        }
    }
    let src = format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ length }} from "std/array"
import {{ fromJson, toJson }} from "std/json"

type Leaf = {{ "k": String }}
type Low = {{ "s": String, "i": Int32, "b": Boolean, "l": String[], "r": Leaf, "z": String | Null }}
type Mid = Low & {{ "in": Low }}
type Top = Low & {{ "in": Mid }}
val show = <T>(v: T): String => "<${{v}}>"

{readers}val literal: Top = {value}
val raw: AnyVal = {value}
val decoded = Top.fromJson(raw)
{calls}if raw is Top then
{narrowed}"#,
        calls = ["literal", "decoded"].iter().flat_map(|v| names.iter().map(move |n| format!("{n}({v})\n"))).collect::<String>(),
        narrowed = names.iter().map(|n| format!("  {n}(raw)\n")).collect::<String>(),
    );
    let want: Vec<String> = want.iter().chain(&want).chain(&want).cloned().collect();
    let check = |got: Vec<String>| {
        assert_eq!(got.len(), want.len());
        for (i, (got, want)) in got.iter().zip(&want).enumerate() {
            assert_eq!(got, want, "line {i}");
        }
    };
    check(run_rc_exact(&src));
    if let Some(got) = run_asan_case(&src, true, true) {
        check(got);
    }
}

#[test]
fn test_a_join_of_field_reads_where_only_one_arm_is_boxed() {
    let out = run_rc_exact(
        r#"
import { print } from "std/io"
import { range, for, map } from "std/iter"
import { length } from "std/array"
type A = { "v": String | Null }
type B = { "v": String }
val pad = (): Int32 => range(0, 30).map(i => "p${i}").length()
val mkA = (i: Int32): A | Null => if i % 3 == 0 then null else { "v": "a${i}" }
val mkB = (i: Int32): B | Null => if i % 2 == 0 then null else { "v": "b${i}" }
val one = (a: A | Null, b: B | Null): Null =>
  print("${if a != null then a["v"] else if b != null then b["v"] else null} ${pad()}")
  print("${if b != null then b["v"] else if a != null then a["v"] else null} ${pad()}")
  print("${(if a != null then a["v"] else if b != null then b["v"] else null) ?? "none"} ${pad()}")
  print("${(if b != null then b["v"] else if a != null then a["v"] else null) ?? "none"} ${pad()}")
range(0, 4).for(i => one(mkA(i), mkB(i)))
"#,
    );
    let expected: Vec<String> = [
        "null", "null", "none", "none", "a1", "b1", "a1", "b1", "a2", "a2", "a2", "a2", "b3", "b3", "b3", "b3",
    ]
    .iter()
    .map(|v| format!("{v} 30"))
    .collect();
    assert_eq!(out, expected);
}

/// #1412: in a `Number` function a literal takes the parameter's type where a concrete function
/// gives it that type, so the record holding it is the list's and the `push` is not made to a copy.
#[test]
fn test_a_literal_takes_the_number_type_expected_of_it() {
    let program = |param: &str| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ push }} from "std/array"
val f = (m: {param}, c: Boolean): Null =>
  val xs = [{{ "a": m }}]
  xs.push({{ "a": if c then 100 else m }})
  xs.push({{ "a": if c then m else 7 }})
  xs.push({{ "a": 100 }})
  var r = {{ "a": m }}
  r = {{ "a": if c then 100 else m }}
  val d = {{ "k": m }}
  val ds = [d]
  ds.push({{ "k": 100 }})
  print("${{xs}} ${{r}} ${{ds}}")
val x: T = 5
f(x, true)
f(x, false)
"#
        )
    };
    let expected = vec![
        r#"[{"a": 5}, {"a": 100}, {"a": 5}, {"a": 100}] {"a": 100} [{"k": 5}, {"k": 100}]"#,
        r#"[{"a": 5}, {"a": 5}, {"a": 7}, {"a": 100}] {"a": 5} [{"k": 5}, {"k": 100}]"#,
    ];
    for ty in ["UInt32", "UInt64"] {
        for param in ["Number", ty] {
            let source = program(param).replace("val x: T", &format!("val x: {ty}"));
            assert_eq!(run_rc_exact(&source), expected, "{param} at {ty}");
        }
    }
}

/// #1412: the same with a literal above what every numeric type holds, at the types that hold it.
#[test]
fn test_a_wide_literal_takes_the_number_type_that_holds_it() {
    let program = |param: &str| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ push }} from "std/array"
val f = (m: {param}, c: Boolean): Null =>
  val xs = [{{ "a": m }}]
  xs.push({{ "a": if c then 300 else m }})
  xs.push({{ "a": if c then m else 400 }})
  xs.push({{ "a": 500 }})
  val l = [m]
  l.push(if c then 600 else m)
  print("${{xs}} ${{l}}")
  print(m > 300)
val x: T = 5
f(x, true)
f(x, false)
"#
        )
    };
    let expected = vec![
        r#"[{"a": 5}, {"a": 300}, {"a": 5}, {"a": 500}] [5, 600]"#,
        "false",
        r#"[{"a": 5}, {"a": 5}, {"a": 400}, {"a": 500}] [5, 5]"#,
        "false",
    ];
    for ty in ["Int16", "UInt32", "UInt64"] {
        for param in ["Number", ty] {
            let source = program(param).replace("val x: T", &format!("val x: {ty}"));
            assert_eq!(run_rc_exact(&source), expected, "{param} at {ty}");
        }
    }
}

/// A literal that takes a `Number` parameter's type has to fit the type the function is called at,
/// as in the concrete function; one that only widens the result does not.
#[test]
fn test_a_literal_the_number_type_cannot_hold_is_refused_where_it_takes_that_type() {
    let program = |literal: &str, ty: &str| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ push }} from "std/array"
val f = (m: Number): Null =>
  val xs = [{{ "a": m }}]
  xs.push({{ "a": if m > 0 then {literal} else m }})
  print(xs)
val x: {ty} = 5
f(x)
"#
        )
    };
    for (literal, ty) in [("300", "UInt8"), ("300", "Int8"), ("-3", "UInt64")] {
        let out = run_expect_err(&program(literal, ty));
        assert!(out.contains(&format!("literal {literal} is out of range for type {ty}")), "{out}");
    }
    let widens = r#"
import { print } from "std/io"
val f = (m: Number): Null =>
  print({ "a": if m > 0 then 300 else m })
  print([m, 300])
val x: UInt8 = 5
f(x)
"#;
    assert_eq!(run(widens), vec![r#"{"a": 300}"#, "[5, 300]"]);
}

/// A literal that takes a `Number` parameter's type is a float at both float types, so it prints as
/// the concrete program's does.
#[test]
fn test_a_literal_taking_a_float_number_type_is_a_float() {
    let program = |param: &str, ty: &str| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ push }} from "std/array"
val f = (m: {param}, c: Boolean): Null =>
  val xs = [{{ "a": m }}]
  xs.push({{ "a": 100 }})
  xs[0] = {{ "a": if c then 1 else 2 }}
  val r = {{ "a": m }}
  r["a"] = 7
  print("${{xs}} ${{r}}")
val x: {ty} = 0.5
f(x, true)
"#
        )
    };
    for ty in ["Float32", "Float64"] {
        for param in ["Number", ty] {
            assert_eq!(run_rc_exact(&program(param, ty)), vec![r#"[{"a": 1.0}, {"a": 100.0}] {"a": 7.0}"#], "{param} at {ty}");
        }
    }
}

/// A record stored into a map slot holds the slot's layout, so a write to what is read from it stays
/// (#1413).
#[test]
fn test_a_write_to_a_record_read_from_a_map_is_kept_when_fields_were_omitted() {
    let source = r##"import { print } from "std/io"
type O = { "host": String | Null, "port": Int32 | Null }
type M = { String: O }
val m: M = {}
val p = { "port": 1 }
val q = { "host": "q" }
m["literal"] = { "port": 1 }
m["variable"] = p
m["spread"] = { ...p }
m["either"] = if p["port"] == 1 then p else q
val key = "computed"
val lit: M = { "entry": { "port": 1 }, "named": p, "spread": { ...p }, [key]: p }
val nested: { String: M } = {}
nested["a"] = {}
nested["a"]["b"] = p
val inner: { String: M } = { "a": { "b": p } }
val maybe: { String: O | Null } = {}
maybe["a"] = p
val change = (into: M, k: String): Null =>
  val o = into[k]
  if o != null then o["host"] = "set"
  print("${k} ${into[k]}")
change(m, "literal")
change(m, "variable")
change(m, "spread")
change(m, "either")
change(lit, "entry")
change(lit, "named")
change(lit, "spread")
change(lit, "computed")
val a = nested["a"]
if a != null then change(a, "b")
val b = inner["a"]
if b != null then change(b, "b")
val o = maybe["a"]
if o != null then
  o["host"] = "set"
  print("maybe ${maybe["a"]}")
print("${p}")
"##;
    let want: Vec<String> = ["literal", "variable", "spread", "either", "entry", "named", "spread", "computed", "b", "b", "maybe"]
        .iter()
        .map(|k| format!(r#"{k} {{"host": "set", "port": 1}}"#))
        .chain([r#"{"port": 1}"#.to_string()])
        .collect();
    assert_eq!(run(source), want);
    assert_eq!(run_env(source, &[("LIN_VERIFY_RC", "exact")]), want);
}

/// A literal that leaves out a nullable field holds it as `null` in map values and union slots, as in
/// lists and fields.
#[test]
fn test_an_omitted_nullable_field_is_null_in_map_and_union_slots() {
    let source = r##"import { print } from "std/io"
import { keys } from "std/object"
import { toJson } from "std/json"
import { push } from "std/array"
type O = { "host": String | Null, "port": Int32 | Null }
val set: { String: O } = {}
set["a"] = { "port": 1 }
val lit: { String: O } = { "a": { "port": 1 } }
val union: O | String = { "port": 1 }
val unions: { String: O | String } = { "a": { "port": 1 } }
val items: (O | String)[] = []
items.push({ "port": 1 })
val full: { String: O } = { "a": { "host": null, "port": 1 } }
print("${set} ${toJson(set)}")
print("${lit} ${toJson(lit)}")
print("${union} ${toJson(union)}")
print("${unions}")
print("${items}")
print("${set == full} ${lit == full}")
val a = set["a"]
if a != null then print("${a.keys()} ${a has { "host" }}")
"##;
    let record = r#"{"host": null, "port": 1}"#;
    let json = r#"{"host":null,"port":1}"#;
    assert_eq!(
        run(source),
        vec![
            format!(r#"{{"a": {record}}} {{"a":{json}}}"#),
            format!(r#"{{"a": {record}}} {{"a":{json}}}"#),
            format!("{record} {json}"),
            format!(r#"{{"a": {record}}}"#),
            format!("[{record}]"),
            "true true".to_string(),
            r#"["host", "port"] true"#.to_string(),
        ]
    );
}

/// A record list built by a callback in a `Number` body is the list that `push` then writes to.
#[test]
fn test_a_push_into_a_list_a_callback_made_under_number_is_kept() {
    for ty in ["Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32", "UInt64", "Float32", "Float64"] {
        let program = format!(
            r#"
import {{ print }} from "std/io"
import {{ push, length, sortBy }} from "std/array"
import {{ map, filter, flatMap, reduce, concat }} from "std/iter"
val mk = <T, U>(x: T, g: (T) => U): U[] => [g(x)]
val f = (xs: Number[]): Null =>
  val mapped = xs.map(x => {{ "v": x }})
  mapped.push({{ "v": xs[0] }})
  val made = mk(xs[0], x => {{ "v": x }})
  made.push({{ "v": xs[0] }})
  val nested = xs.map(x => [x].map(y => {{ "v": y }}))
  nested[0].push({{ "v": xs[0] }})
  val flat = xs.flatMap(x => [{{ "v": x }}])
  flat.push({{ "v": xs[0] }})
  val kept = mapped.filter(r => r["v"] == xs[0])
  kept.push({{ "v": xs[0] }})
  val sorted = mapped.sortBy(r => r["v"])
  sorted.push({{ "v": xs[0] }})
  print("${{mapped.length()}} ${{made.length()}} ${{nested[0].length()}} ${{flat.length()}} ${{kept.length()}} ${{sorted.length()}}")
val a: {ty} = 5
f([a, a])
"#
        );
        assert_eq!(run_rc_exact(&program), vec!["3 2 2 3 4 4"], "{ty}");
    }
}

/// A field held in a tagged slot (a union, a `Decimal`) is passed by the slot's address only to a
/// callee that cannot write the heap; whatever could leave that address stale takes a copy.
#[test]
fn test_a_field_passed_from_its_slot_survives_whatever_overwrites_it() {
    let out = run_rc_strict(
        r##"
import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { fromInt, add, mul, lt, toString } from "std/decimal"
import { async, await } from "std/async"

type R = { "d": Decimal, "u": String | Int32, "xs": String | Int32[] }

val make = (n: Int32): R => { "d": fromInt(n), "u": "u${n}", "xs": [n, n + 1] }
val churn = (): Int32 =>
  val junk = range(0, 20).map(i => fromInt(i))
  return junk.length()

// overwrites the field it is given the record of, then allocates
val bump = (r: R): Int32 =>
  r["d"] = r["d"].add(fromInt(100))
  r["u"] = "changed${churn()}"
  return 1

val both = (d: Decimal, u: String | Int32, n: Int32): String =>
  val c = churn()
  return "${toString(d)} ${u} ${n + c}"

val giveD = (d: Decimal): Decimal => d
val giveU = (u: String | Int32): String | Int32 => u
val part = (xs: String | Int32[]): Int32[] =>
  if xs is String then return []
  else return xs
val store = (d: Decimal, u: String | Int32, ds: Decimal[], us: (String | Int32)[]): Null =>
  ds.push(d)
  us.push(u)
val capture = (d: Decimal, u: String | Int32): (() => String) =>
  return () => "${toString(d)}/${u}"
val passOn = (d: Decimal, u: String | Int32): String => both(d, u, 0)
val dflt = (d: Decimal, u: String | Int32, extra: Decimal = fromInt(7)): String => "${toString(d.add(extra))} ${u}"
val spin = (r: R, d: Decimal, n: Int32): Decimal =>
  if n == 0 then return d
  else
    val kept = r["d"]
    r["d"] = r["d"].add(fromInt(1))
    return spin(r, kept.add(d), n - 1)
val after = (d: Decimal, g: () => Null): String =>
  g()
  return toString(d)

val r = make(1)
// a later argument overwrites the field
print(both(r["d"], r["u"], bump(r)))
print("${toString(r["d"])} ${r["u"]}")
// returned, then the field is overwritten
val d1 = giveD(r["d"])
val u1 = giveU(r["u"])
val p1 = part(r["xs"])
r["d"] = fromInt(50)
r["u"] = "other"
r["xs"] = "none"
val c1 = churn()
print("${toString(d1)} ${u1} ${p1} ${c1}")
// stored
val ds: Decimal[] = []
val us: (String | Int32)[] = []
store(r["d"], r["u"], ds, us)
r["d"] = fromInt(60)
r["u"] = 9
val c2 = churn()
print("${toString(ds[0])} ${us[0]} ${c2}")
// captured
val held = capture(r["d"], r["u"])
r["d"] = fromInt(70)
r["u"] = "later"
val c3 = churn()
print("${held()} ${c3}")
print(passOn(r["d"], r["u"]))
print(dflt(r["d"], r["u"]))
print(toString(spin(r, fromInt(0), 5)))
// overwritten while the callee runs
print(after(r["d"], () =>
  r["d"] = fromInt(1000)
  val c = churn()
))
// the record held only by a temporary
print(both(make(3)["d"], make(4)["u"], 0))
print("${make(5)["d"].lt(fromInt(9))} ${toString(make(6)["d"].mul(make(7)["d"]))}")
// reads only, in a loop
val rs = range(0, 100).map(i => make(i))
var total = fromInt(0)
rs.for(x =>
  total = total.add(x["d"])
  if x["d"].lt(fromInt(3)) then print("small ${toString(x["d"])} ${x["u"]}")
)
print(toString(total))
// async
val w = await(async(() => toString(make(8)["d"].add(fromInt(1)))))
match w
  is Error => print("err")
  else => print(w)
"##,
    );
    assert_eq!(
        out,
        [
            "1 u1 21",
            "101 changed20",
            "101 changed20 [1, 2] 20",
            "50 other 20",
            "60/9 20",
            "70 later 20",
            "77 later",
            "360",
            "75",
            "3 u4 20",
            "true 42",
            "small 0 u0",
            "small 1 u1",
            "small 2 u2",
            "4950",
            "9",
        ]
    );
}

#[test]
fn test_a_decimal_field_is_copied_only_for_a_callee_that_may_write() {
    let ir = build_ir(
        r#"
import { print } from "std/io"
import { fromInt, add, lt, toString } from "std/decimal"

type Account = { "balance": Decimal }

val below = (a: Account, d: Decimal): Boolean => a["balance"].lt(d)
val withDraw = (a: Account, d: Decimal): Null =>
  a["balance"] = d
val both = (a: Account, b: Decimal, n: Null): String => toString(b)
val overwritten = (a: Account, d: Decimal): String => both(a, a["balance"], withDraw(a, d))

val a: Account = { "balance": fromInt(1) }
print("${below(a, fromInt(2))} ${overwritten(a, fromInt(3))}")
"#,
    );
    let body = |name: &str| {
        let from = ir
            .match_indices("\ndefine ")
            .map(|(at, _)| at + 1)
            .find(|at| ir[*at..].lines().next().unwrap().contains(&format!("@{name}(")))
            .unwrap_or_else(|| panic!("no function {name}"));
        &ir[from..from + ir[from..].find("\n}").unwrap()]
    };
    assert!(!body("below").contains("lin_tagged_clone"), "{}", body("below"));
    assert!(body("overwritten").contains("lin_tagged_clone"), "{}", body("overwritten"));
}

/// A record that went through a union and is narrowed to a map type is a copy there, whatever the other
/// members of the union are, so a write through the map faults instead of being lost.
#[test]
fn test_a_write_through_a_map_view_of_a_record_from_a_union_faults() {
    let prelude = r##"import { print } from "std/io"
type R = { "n": Int32 }
val r: R = { "n": 1 }
"##;
    let write = |a: &str| format!("if {a} is {{ String: AnyVal }} then\n  val m: {{ String: AnyVal }} = {a}\n  m[\"n\"] = 2\n");
    let cases = [
        ("one", format!("val t: R | String = r\nval a: AnyVal = t\n{}", write("a"))),
        ("two", format!("val u: R | String = r\nval t: R | String | Boolean = u\nval a: AnyVal = t\n{}", write("a"))),
        ("record_member", format!("type Q = {{ \"q\": String }}\nval t: R | Q = r\nval a: AnyVal = t\n{}", write("a"))),
        ("in_list", format!("val l: (R | Int32)[] = [r]\nval a: AnyVal = l[0]\n{}", write("a"))),
        ("in_map", format!("val h: {{ String: R | String }} = {{ \"k\": r }}\nval a: AnyVal = h[\"k\"]\n{}", write("a"))),
        ("in_field", format!("type B = {{ \"in\": R | String }}\nval b: B = {{ \"in\": r }}\nval a: AnyVal = b[\"in\"]\n{}", write("a"))),
        (
            "returned",
            "val view = (a: AnyVal): { String: AnyVal } | Null =>\n  if a is { String: AnyVal } then\n    return a\n  return null\nval t: R | String = r\nval m = view(t)\nif m != null then\n  m[\"n\"] = 2\n".to_string(),
        ),
        (
            "generic",
            "val put = <V>(m: { String: V }, v: V): Null => m[\"n\"] = v\nval t: R | String = r\nval a: AnyVal = t\nif a is { String: Int32 } then\n  put(a, 2)\n".to_string(),
        ),
    ];
    for (name, body) in cases {
        let err = run_expect_err(&format!("{prelude}{body}print(r)\n"));
        assert!(err.contains("a write to it would be lost"), "{name}: {err}");
    }
    let thread = r##"import { async, await } from "std/async"
import { print } from "std/io"
type R = { "n": Int32 }
val job = async(() =>
  val r: R = { "n": 1 }
  val t: R | String = r
  val a: AnyVal = t
  if a is { String: AnyVal } then
    val m: { String: AnyVal } = a
    m["n"] = 2
  return r["n"]
)
print(await(job))
"##;
    let out = run(thread).join("\n");
    assert!(out.contains("a write to it would be lost"), "{out}");
}

#[test]
fn test_a_map_view_of_a_record_from_a_union_made_in_another_module_faults() {
    let lib = r##"type R = { "n": Int32 }
export val write = (n: Int32): Int32 =>
  val r: R = { "n": n }
  val t: R | String = r
  val a: AnyVal = t
  if a is { String: AnyVal } then
    val m: { String: AnyVal } = a
    m["n"] = 2
  return r["n"]
"##;
    let proj = TempProject::new("map_view_union", &[("lib.lin", lib)]);
    let main = format!(
        "import {{ print }} from \"std/io\"\nimport {{ write }} from \"{}\"\nprint(write(1))\n",
        proj.path("lib")
    );
    let err = run_expect_err(&main);
    assert!(err.contains("a write to it would be lost"), "{err}");
}

/// A map held in a union beside a record is the map itself: writes through it arrive and it stays live.
#[test]
fn test_a_map_from_a_union_stays_writable_and_live() {
    let source = r##"import { print } from "std/io"
type R = { "n": Int32 }
val r: R = { "n": 1 }
val h: { String: AnyVal } = { "n": 1 }
val u: R | { String: AnyVal } = h
val t: R | { String: AnyVal } | String = u
val a: AnyVal = t
if a is { String: AnyVal } then
  val m: { String: AnyVal } = a
  h["n"] = 7
  print(m["n"])
  m["k"] = 3
val l: (R | { String: AnyVal })[] = [h, r]
val set = (m: { String: AnyVal }): Null => m["n"] = 8
val first: AnyVal = l[0]
if first is { String: AnyVal } then
  set(first)
print(h)
val second: AnyVal = l[1]
if second is { String: AnyVal } then
  val copy: { String: AnyVal } = { ...second }
  copy["n"] = 9
  print("${copy["n"]} ${r["n"]}")
"##;
    assert_eq!(run(source), ["7", r#"{"n": 8, "k": 3}"#, "9 1"]);
}

/// A record written out as a member of a union list's element type is stored as it is into a list
/// declared with that union. A wider record, or a value through a type parameter, is still checked or
/// converted by the runtime.
#[test]
fn test_a_record_just_built_is_stored_into_a_union_list_as_it_is() {
    let program = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map } from "std/iter"
type C = { "a": Int32, "b": String }
type T = { "x": Int32, "y": Int32 }
type W = { "a": Int32, "b": String, "z": Int32 }
type U = C | T | Null
val literal = (row: U[], i: Int32): Null =>
  row[i] = { "a": i, "b": "s${i}" }
  row[i + 1] = { "x": i, "y": 2 }
val wider = (row: U[], w: W): Null =>
  row[0] = w
val generic = <V>(row: V[], v: V): Null =>
  row[2] = v
val seen = (row: U[]): AnyVal => row
val rows: U[] = [null, null, null]
val view = seen(rows)
literal(rows, 0)
literal(rows, 1)
print(toString(view))
wider(rows, { "a": 7, "b": "w", "z": 9 })
generic(rows, { "x": 5, "y": 6 })
print(toString(view))
print(toString(range(0, 3).map(i => rows[i] is C)))
val others: U[] = [null, null, null]
literal(others, 1)
print(toString(others))
literal(rows, 2)
"#;
    let ir = build_ir(program);
    assert!(ir.contains("tset_same_type"), "the store took the runtime check");
    let out = run_failing_binary_stdout(program);
    let expected = r#"[{"a": 0, "b": "s0"}, {"a": 1, "b": "s1"}, {"x": 1, "y": 2}]
[{"a": 7, "b": "w", "z": 9}, {"a": 1, "b": "s1"}, {"x": 5, "y": 6}]
[true, true, false]
[null, {"a": 1, "b": "s1"}, {"x": 1, "y": 2}]
"#;
    assert_eq!(out, expected);
    assert!(run_failing_binary(program).contains("array index 3 out of bounds (len 3)"));
}

/// An inline record parameter whose fields are declared as unions of literals takes the caller's
/// record itself, so a write through it is seen by the caller.
#[test]
fn test_a_write_through_an_inline_param_with_a_literal_union_field_reaches_the_caller() {
    let source = r##"import { print } from "std/io"
type Q = { "a": Int32 } | { "b": String }
type P = { "u": 1 | 2, "s": Q | Null }
type N = { "u": 1 | 2 }
val set = (r: { "u": 1 | 2, "s": Q | Null }): Null => r["u"] = 2
val bump = (r: { "u": 1 | 2 }): Null => r["u"] = 2
val h: P[] = [{ "u": 1, "s": null }]
val g = h[0]
set(g)
print(g)
val n: N = { "u": 1 }
bump(n)
print(n)
"##;
    assert_eq!(run(source), [r#"{"u": 2, "s": null}"#, r#"{"u": 2}"#]);
}

/// A record whose fields include a recursive union is held as a map. A record written to one of its fields is the
/// record the slot holds, so a write through either name is seen by the other.
#[test]
fn test_a_record_written_to_a_field_of_a_map_held_record_is_not_copied() {
    let source = r#"import { print } from "std/io"
import { for } from "std/iter"
type A = { "k": "a", "n": Int32, "in": S | Null, "o": S | Int32 }
type S = A | { "k": "b" }
type R = { "u": Int32 }
type Node = { "u": Int32, "next": Node | Null }
type Box = { "r": R, "g": S }
type Opt = { "r": R | Null, "g": S }
type Rec = { "r": Node, "g": S }
type Deep = { "b": Box, "g": S }
val g0 = (): S => { "k": "b" }
val fresh = (): R => { "u": 1 }
val box = (): Box => { "r": fresh(), "g": g0() }
val put = (h: Box, r: R): Null =>
  h["r"] = r
  null
val moduleBox: Box = box()
val moduleRecord: R = fresh()
val seen = (holder: Box, r: R): Null =>
  r["u"] = r["u"] + 1
  print("${holder["r"]["u"]} ${r["u"]}")
  holder["r"]["u"] = holder["r"]["u"] + 1
  print("${holder["r"]["u"]} ${r["u"]}")
val run = () =>
  val a = box()
  val ra = fresh()
  a["r"] = ra
  seen(a, ra)
  val b = box()
  val rb = fresh()
  put(b, rb)
  seen(b, rb)
  val inferred = { "r": fresh(), "g": g0() }
  val ri = fresh()
  inferred["r"] = ri
  seen(inferred, ri)
  val d: Deep = { "b": box(), "g": g0() }
  val rd = fresh()
  d["b"]["r"] = rd
  seen(d["b"], rd)
  val bs: Box[] = [box()]
  val rl = fresh()
  bs[0]["r"] = rl
  seen(bs[0], rl)
  val c = box()
  val rc = fresh()
  val either: Box | Opt = c
  either["r"] = rc
  seen(c, rc)
  val e = box()
  val re = fresh()
  [re].for(v => e["r"] = v)
  seen(e, re)
  val o: Opt = { "r": null, "g": g0() }
  val ro = fresh()
  val either2: Opt | Box = o
  either2["r"] = ro
  ro["u"] = 5
  val held = o["r"]
  if held != null then print(held["u"])
  val rec: Rec = { "r": { "u": 1, "next": null }, "g": g0() }
  val node: Node = { "u": 1, "next": null }
  rec["r"] = node
  node["u"] = 6
  print(rec["r"]["u"])
  moduleBox["r"] = moduleRecord
  seen(moduleBox, moduleRecord)
run()
"#;
    let mut expected = ["2 2", "3 3"].repeat(7);
    expected.extend(["5", "6", "2 2", "3 3"]);
    assert_eq!(run_rc_strict(source), expected);
}

const RECORD_UNION_PRELUDE: &str = r##"import { print } from "std/io"
import { push } from "std/array"
import { for } from "std/iter"
type Leaf = { "type": "leaf", "n": Int32 }
type Node = { "type": "node", "op": "+" | "-", "tag": String | Int32, "seen": Int32[], "by": { String: Int32 }, "opt": String | Null, "left": Tree, "right": Tree | Null }
type Tree = Leaf | Node
val leaf = (n: Int32): Tree => { "type": "leaf", "n": n }
val node = (): Tree => { "type": "node", "op": "+", "tag": "a", "seen": [1], "by": { "k": 1 }, "opt": null, "left": leaf(1), "right": leaf(2) }
"##;

/// The records of a union that refers to itself are held by pointer wherever they are, so a write to
/// one narrowed to its record type is seen through every holder.
#[test]
fn test_a_typed_write_to_a_record_of_a_recursive_union_is_seen_by_the_original() {
    let source = format!("{RECORD_UNION_PRELUDE}{}", r##"
val set = (n: Node): Null => n["op"] = "-"
val inline = (n: { "op": "+" | "-", "right": Tree | Null }): Null => n["right"] = null
val t = node()
val list: Tree[] = [t]
val map: { String: Tree | Null } = { "k": t }
type Box = { "in": Tree }
val box: Box = { "in": t }
if t is Node then
  set(t)
  val m: Node[] = []
  m.push(t)
  val held = m[0]
  held["tag"] = 7
val first = list[0]
if first is Node then
  [1].for(_ => first["opt"] = "set")
val found = map["k"]
if found is Node then
  val typed: Node = found
  typed["seen"] = [2, 3]
val inner = box["in"]
if inner is Node then
  inline(inner)
  inner["by"] = { "j": 2 }
print(t)
"##);
    assert_eq!(
        run_rc_strict(&source),
        [r#"{"type": "node", "op": "-", "tag": 7, "seen": [2, 3], "by": {"j": 2}, "opt": "set", "left": {"type": "leaf", "n": 1}, "right": null}"#]
    );
}

/// A field read before the record is written keeps the value it read, whatever the field's type.
#[test]
fn test_a_field_read_from_a_record_of_a_recursive_union_outlives_a_write_to_it() {
    let source = format!("{RECORD_UNION_PRELUDE}{}", r##"
val churn = (): Null =>
  [1, 2, 3].for(i => print(leaf(i)))
val use = (t: Tree): Null =>
  if t is Node then
    val op = t["op"]
    val tag = t["tag"]
    val seen = t["seen"]
    val by = t["by"]
    val opt = t["opt"]
    val left = t["left"]
    val right = t["right"]
    t["op"] = "-"
    t["tag"] = "new ${1 + 1}"
    t["seen"] = [9]
    t["by"] = { "z": 9 }
    t["opt"] = "later ${1 + 1}"
    t["left"] = leaf(8)
    t["right"] = null
    churn()
    print("${op} ${tag} ${seen} ${by} ${opt} ${left} ${right}")
    print(t)
val t = node()
if t is Node then
  t["tag"] = "old ${1 + 1}"
  t["opt"] = "there ${1 + 1}"
use(t)
"##);
    let out = run_rc_strict(&source);
    assert_eq!(out[3], r#"+ old 2 [1] {"k": 1} there 2 {"type": "leaf", "n": 1} {"type": "leaf", "n": 2}"#);
    assert_eq!(
        out[4],
        r#"{"type": "node", "op": "-", "tag": "new 2", "seen": [9], "by": {"z": 9}, "opt": "later 2", "left": {"type": "leaf", "n": 8}, "right": null}"#
    );
}

/// Printing keeps the order a value was written in, and equality, JSON and clones are as for any
/// value of those keys.
#[test]
fn test_records_of_a_recursive_union_print_compare_and_clone_as_written() {
    let source = format!("{RECORD_UNION_PRELUDE}{}", r##"import { toJson, fromJson } from "std/json"
import { deepClone } from "std/object"
val swapped: Tree = { "n": 4, "type": "leaf" }
print(swapped)
print(swapped == leaf(4))
val t = node()
val copy = deepClone(t)
print(copy == t)
if copy is Node then
  copy["op"] = "-"
print(copy == t)
val parsed = Tree.fromJson(t)
print(parsed == t)
"##);
    assert_eq!(run_rc_strict(&source), [r#"{"n": 4, "type": "leaf"}"#, "true", "true", "false", "true"]);
}

/// A record holding a record of a recursive union is one object whether it was written with a
/// declared type or as a literal whose type is inferred.
#[test]
fn test_an_inferred_record_holding_a_recursive_union_is_shared_with_the_declared_record() {
    let src = r#"import { print } from "std/io"

type A = { "k": "a", "n": Int32, "in": S | Null, "o": S | Int32 }
type S = A | { "k": "b" }
type H = { "g": S, "v": Int32 }
type Nested = { "g": { "w": S }, "v": Int32 }
type OrNull = { "g": H | Null, "v": Int32 }

val bump = (h: H): Null =>
  h["v"] = h["v"] + 1
  null
val bumpNested = (h: Nested): Null =>
  h["v"] = h["v"] + 1
  null
val bumpOrNull = (h: OrNull): Null =>
  h["v"] = h["v"] + 1
  null

val run = () =>
  val s: S = { "k": "a", "n": 1, "in": null, "o": 0 }
  val h: H = { "g": s, "v": 1 }
  val literal = { "g": s, "v": 1 }
  bump(literal)
  print(literal["v"])
  val spread = { ...h, "v": 10 }
  bump(spread)
  print(spread["v"])
  val nested = { "g": { "w": s }, "v": 20 }
  bumpNested(nested)
  print(nested["v"])
  val orNull: H | Null = h
  val holder = { "g": orNull, "v": 30 }
  bumpOrNull(holder)
  print(holder["v"])
run()
"#;
    assert_eq!(run_rc_strict(src), ["2", "11", "21", "31"]);
}

/// A record holding a record of a recursive union, or one of the union's records, stays the map it
/// was, and a field of it holds the very record stored in it.
#[test]
fn test_a_record_holding_a_recursive_union_keeps_the_record_written_to_its_field() {
    let src = r#"import { print } from "std/io"
import { push } from "std/array"
import { keys } from "std/object"

type R = { "type": "r", "u": 1 | 2, "next": T | Null }
type L = { "type": "l", "n": Int32 }
type T = L | R
type Box = { "r": R }

val put = (b: Box, r: R): Null =>
  b["r"] = r
  null

val run = () =>
  val g: R = { "type": "r", "u": 1, "next": null }
  val first: R = { "type": "r", "u": 1, "next": null }
  val b: Box = { "r": first }
  b["r"] = g
  b["r"]["u"] = 2
  print(g["u"])
  put(b, g)
  g["u"] = 1
  print(b["r"]["u"])
  val bs: Box[] = []
  bs.push({ "r": first })
  bs[0]["r"] = g
  g["u"] = 2
  print(bs[0]["r"]["u"])
  val dynamic: AnyVal = b
  dynamic["more"] = 1
  print(keys(b))
run()
"#;
    assert_eq!(run_rc_strict(src), ["2", "1", "2", r#"["r", "more"]"#]);
}

/// A recursive union whose variants are records held as records (`A`), with a value `s` of it and a holder `h`.
const RECURSIVE_RECORD_UNION: &str = r#"import { print } from "std/io"
import { frozen } from "std/async"
type A = { "k": "a", "n": Int32, "in": S | Null, "o": S | Int32 }
type S = A | { "k": "b" }
type H = { "g": S, "v": Int32 }
val s: S = { "k": "a", "n": 1, "in": null, "o": 0 }
val h: H = { "g": { "k": "b" }, "v": 1 }
"#;

#[test]
fn test_a_map_taken_from_a_recursive_union_value_is_a_read_only_copy() {
    let read = r#"val w: AnyVal = s
if w is { String: AnyVal } then
  val m: { String: AnyVal } = w
  if s is A then s["n"] = 7
  print("${m["n"]}")
  if s is A then print(s["n"])
"#;
    assert_eq!(run(&format!("{RECURSIVE_RECORD_UNION}{read}")), ["1", "7"]);
    let writes = [
        r#"val w: AnyVal = s
if w is { String: AnyVal } then
  val m: { String: AnyVal } = w
  m["n"] = 7
"#,
        r#"val w: AnyVal = s
if w is { String: AnyVal } then
  val m: { String: AnyVal } = w
  m["zz"] = 7
"#,
    ];
    for write in writes {
        let stderr = run_failing_binary(&format!("{RECURSIVE_RECORD_UNION}{write}"));
        assert!(stderr.contains("this value is a record, copied to be read as a map"), "{write}: {stderr}");
    }
    let narrowed = r#"val v: S | String = s
match v
  is String => print("s")
  is { String: AnyVal } =>
    val m: { String: AnyVal } = v
    m["n"] = 7
  else => print("o")
"#;
    let stderr = run_failing_binary(&format!("{RECURSIVE_RECORD_UNION}{narrowed}"));
    assert!(stderr.contains("cannot write to this copy"), "{stderr}");
}

#[test]
fn test_a_write_a_recursive_union_value_cannot_take_faults_as_on_a_record() {
    let cases = [
        ("val w: AnyVal = s\nw[\"zz\"] = 1\n", "cannot add the field `zz` to a record"),
        ("val w: AnyVal = s\nw[\"n\"] = \"x\"\n", "the value written to the record field `n` is not of the field's type"),
        ("val w: AnyVal = s\nw[\"k\"] = \"b\"\n", "the value written to the record field `k` is not of the field's type"),
        ("val x = frozen(s)\nval f = (v: S, go: Boolean): Null => if go then\n  if v is A then v[\"n\"] = 7\nf(s, true)\n", "cannot write to a frozen value"),
        ("val x = frozen(s)\nval f = (w: AnyVal, go: Boolean): Null => if go then w[\"n\"] = 7\nf(s, true)\n", "cannot write to a frozen value"),
    ];
    for (write, message) in cases {
        let stderr = run_failing_binary(&format!("{RECURSIVE_RECORD_UNION}{write}"));
        assert!(stderr.contains(message), "{write}: {stderr}");
    }
}

/// A record that holds a recursive union, without being a member of one, is still a map: it takes a new key through
/// `AnyVal`, and a map taken from it is the value itself.
#[test]
fn test_a_holder_of_a_recursive_union_keeps_its_identity_as_a_map() {
    let source = r#"val w: AnyVal = h
w["zz"] = 1
if w is { String: AnyVal } then
  val m: { String: AnyVal } = w
  m["v"] = 7
  print(h["v"])
  h["v"] = 9
  print("${m["v"]} ${m["zz"]}")
val narrower = ((p: { "v": Int32 }) => p)(h)
narrower["v"] = 11
print(h["v"])
"#;
    assert_eq!(run_rc_strict(&format!("{RECURSIVE_RECORD_UNION}{source}")), ["7", "9 1", "11"]);
}

/// The variants of a union that is not recursive are not made records by being written at the union.
#[test]
fn test_a_union_of_records_that_is_not_recursive_is_still_built_as_a_map() {
    let source = r#"import { print } from "std/io"
type A = { "k": "a", "n": Int32, "x": AnyVal }
type S = A | { "m": Int32 }
val s: S = { "k": "a", "n": 1, "x": 1 }
val w: AnyVal = s
w["zz"] = 2
if w is { String: AnyVal } then
  val m: { String: AnyVal } = w
  m["n"] = 7
  print("${m["zz"]}")
if s is A then print(s["n"])
"#;
    assert_eq!(run_rc_strict(source), ["2", "7"]);
}

#[test]
fn test_variants_of_one_layout_in_a_recursive_union_are_told_apart() {
    let source = r#"import { print } from "std/io"
import { for, map } from "std/iter"
type All = { "type": "all", "rules": Rule[] }
type Any = { "type": "any", "rules": Rule[] }
type Not = { "type": "not", "rule": Rule }
type Leaf = { "type": "leaf", "n": Int32 }
type Rule = All | Any | Not | Leaf
val leaf = (n: Int32): Rule => { "type": "leaf", "n": n }
val show = (r: Rule): String =>
  match r
    is All => "all(${r["rules"].map(show)})"
    is Any => "any(${r["rules"].map(show)})"
    is Not => "not(${show(r["rule"])})"
    is Leaf => "${r["n"]}"
val shape = (r: Rule): String =>
  match r
    has { "type": "all" } => "all"
    has { "type": "any" } => "any"
    else => "other"
val built: Rule[] = [
  { "type": "all", "rules": [leaf(1)] },
  { "type": "any", "rules": [leaf(2)] },
  { "type": "not", "rule": leaf(3) },
  leaf(4)
]
built.for(r => print("${show(r)} ${shape(r)}"))
val text: AnyVal = [{ "type": "any", "rules": [{ "type": "all", "rules": [] }] }]
val decoded = Rule[].fromJson(text)
match decoded
  is Error => print("error")
  else => decoded.for(r => print("${show(r)} ${shape(r)}"))
"#;
    assert_eq!(
        run_rc_strict(source),
        [r#"all(["1"]) all"#, r#"any(["2"]) any"#, "not(3) other", "4 other", r#"any(["all([])"]) any"#]
    );
}

#[test]
fn test_a_record_test_the_static_type_answers_gives_the_same_answer() {
    let source = r##"import { print } from "std/io"
import { range, for, map } from "std/iter"
type In = { "a": Float64, "s": String }
type R = { "id": Int32, "n": In, "o": Int64 | Null, "m": In | Null }
type Node = { "v": Int32, "next": Node | Null }
type Wide = { "id": Int32, "n": In, "o": Int64 | Null, "m": In | Null, "extra": String }
type S = { "id": Int32, "f": Float32 }
type T = { "id": Int64 }
val show = (r: R): Null =>
  print("${r is R} ${r has R} ${r["n"] is In} ${r["m"] is In}")
  match r
    is R => print("R ${r["id"]}")
    else => print("no")
val w: Wide = { "id": 1, "n": { "a": 1.5, "s": "q" }, "o": 4i64, "m": null, "extra": "e" }
show(w)
show({ "id": 2, "n": { "a": 2.0, "s": "" }, "o": null, "m": { "a": 0.0, "s": "z" } })
var v: R = w
v = { "id": 3, "n": { "a": 2.0, "s": "" }, "o": null, "m": null }
show(v)
val node: Node = { "v": 1, "next": { "v": 2, "next": null } }
print("${node is Node} ${node has Node}")
val s: S = { "id": 1, "f": 2.0f32 }
print("${s is S} ${s is T} ${s has T}")
val a: AnyVal = { "id": 9, "n": { "a": 1.0, "s": "s" }, "o": null, "m": null }
val alias: AnyVal = a
if a is R then
  print("${a is R} ${a has R}")
  alias["id"] = "str"
  print("${a is R} ${a has R}")
"##;
    assert_eq!(
        run(source),
        vec![
            "true true true false",
            "R 1",
            "true true true true",
            "R 2",
            "true true true false",
            "R 3",
            "true true",
            "true true true",
            "true true",
            "false true",
        ]
    );
}

#[test]
fn test_a_record_test_the_static_type_answers_does_no_work() {
    let ir = build_ir(
        r##"
import { print } from "std/io"
type In = { "a": Float64 }
type R = { "id": Int32, "name": String, "n": In, "o": Int64 | Null }
val f = (r: R): Boolean =>
  val by_match = match r
    is R => true
    else => false
  return r is R && r has R && by_match
val make = (id: Int32): R => { "id": id, "name": "x", "n": { "a": 1.0 }, "o": null }
print("${f(make(1))}")
"##,
    );
    for test in ["@lin_matches_schema(", "@lin_value_has_field("] {
        assert!(!ir.lines().any(|l| l.contains("call") && l.contains(test)), "{test} is still called");
    }
}
