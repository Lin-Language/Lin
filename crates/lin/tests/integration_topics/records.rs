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
val viaWorker = (i: Int32) =>
  val c = mk("w", i)
  await(async(() => c["pos"] + 1))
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
  r["leaf"]["n"] + tags.length() + leaf["label"].length() + r["name"].length()
val twoFields = (i: Int64): Int64 =>
  val leaf = mkLeaf(i)
  val a: Rec = { "name": leaf["label"], "tags": [], "leaf": leaf, "next": null }
  val b: Rec = { "name": a["name"], "tags": a["tags"], "leaf": leaf, "next": a }
  b["leaf"]["n"] + a["leaf"]["n"] + b["name"].length()
val branchOnly = (i: Int64, c: Boolean): Int64 =>
  val leaf = mkLeaf(i)
  if c then
    val r: Rec = { "name": "x", "tags": [], "leaf": leaf, "next": null }
    r["leaf"]["n"]
  else
    leaf["n"] + 1
val dupKey = (i: Int64): Int64 =>
  val first = "a${toString(i)}"
  val second = "b${toString(i)}"
  val r: Rec = { "name": first, "tags": [], "leaf": mkLeaf(i), "name": second, "next": null }
  r["name"].length() + r["leaf"]["n"]
val chain = (i: Int64): Int64 =>
  val inner = lastUse(i)
  val outer: Rec = { "name": "outer", "tags": [], "leaf": inner["leaf"], "next": inner }
  outer["leaf"]["n"] + inner["leaf"]["n"] + outer["name"].length()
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
  if i > 0 then a else b
val use = (i: Int32): Int32 =>
  val c = pick(i, "a long string to avoid small-string opts")
  c["pos"]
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
  if i > 0 then
    { "node": "${s}-A", "pos": 1 }
  else
    { "node": "${s}-B", "pos": 2 }
val use = (i: Int32): String =>
  val c = pick(i, "a long string to avoid small-string opts")
  "${c["node"]}/${c["pos"]}"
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
  if x > 5 then r else mk("other", 1)
val use = (i: Int32): Int32 =>
  val c = mk3("a long string to avoid small-string opts", i)
  c["pos"]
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
  v
val q = (id: Int32, nick: String | Null): AnyVal =>
  val v: Q = { "id": id, "nick": nick }
  v
val w = (id: Int32, xs: Int32[]): AnyVal =>
  val v: W = { "id": id, "xs": xs }
  v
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
  v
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
  if i % 3 == 0 then error("zero") else i
val classify = (r: Int64 | Error): String =>
  match r
    is Error => "err"
    else => "int"
val sealed = (r: Res): String =>
  match r
    is { "kind": "ok", "n": n } => "ok${toString(n)}"
    is { "kind": "bad", "why": w } => "bad ${w}"
val loose = (m: { String: String } | Null): String =>
  match m
    is { "type": "error" } => "e"
    else => "other"
val named = (v: AnyVal): String =>
  match v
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
  if b == 0 then error("division by zero") else a / b
val forward = (v: Int64 | Error): Int64 | Error =>
  match v
    is Error => v
    else => v + 1
val widen = (r: Int64 | Error): AnyVal | Error =>
  match r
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
  if i > 0 then y else x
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
  total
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
  if x % 4 == 0 then error("bad") else x / 2
val bump = (v: Int64 | Error): Int64 | Error =>
  match v
    is Error => v
    else => v + 1
val walk = (v: Int64 | Error, n: Int64): Int64 | Error =>
  if n == 0 then v else walk(bump(v), n - 1)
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
  match v
    is Error => "E:${v["message"]}"
    else => "F:${toString(v)}"
val showi = (v: Int64 | Error): String =>
  match v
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
  if n == 0 then v else tl(i64v, n - 1)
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
  if i == 0 then
    acc
  else
    var n = i
    val g = () => n
    inArm(i - 1, acc + g())
val atTop = (i: Int32, acc: Int32): Int32 =>
  var n = i
  val g = () => n
  if i == 0 then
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
    let defs = ll.lines().filter(|l| l.starts_with("define") && l.contains("b1$Lp0_")).count();
    assert!(defs > 0 && !ll.contains("__g"), "b1 was specialised more than once:\n{}", ll);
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
  g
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
