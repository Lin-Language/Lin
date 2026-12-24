//! Constant record literals of an immutable layout are one immortal global, not an allocation per
//! evaluation (`Codegen::static_record`). A layout the program writes must keep allocating.

#[allow(unused_imports)]
use super::*;

const CONSTANT_LITERALS: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { push, length, slice, reverse } from "std/array"
import { range, for } from "std/iter"
import { async, await } from "std/async"

type Tok = { "kind": String, "text": String, "n": Int32, "w": Float64, "b": Boolean, "small": UInt8 }
type Pair = { "tok": Tok, "id": Int64 }

val pair = (): Pair => { "tok": { "kind": "k", "text": "t", "n": 9, "w": 0.25, "b": true, "small": 1 }, "id": 77i64 }

val mk = (i: Int32): Tok[] =>
  val out: Tok[] = []
  if i % 2 == 0 then
    push(out, { "kind": "even", "text": "e", "n": 424242, "w": 1.5, "b": true, "small": 200 })
  else
    push(out, { "kind": "odd", "text": "o", "n": -3, "w": 2.5, "b": false, "small": 7 })
  return out

val toks: Tok[] = []
range(0, 6).for(i => push(toks, mk(i)[0]))
print(toString(toks))
print(toString(toks[0] == toks[2]))
print(toString(toks[0] == toks[1]))
val boxed: AnyVal = toks[1]
print(toString(boxed))
print(toString(toks[2]["n"] + toks[3]["n"]))
print("${toks[4]["kind"]}${toks[5]["text"]}")
val global: Tok = { "kind": "g", "text": "G", "n": 5, "w": 0.5, "b": false, "small": 3 }
print(toString(global))
print(toString(slice(toks, 1, 3)))
print(toString(reverse(toks)[0]))
val p = pair()
val q = pair()
print(toString(p == q))
print(toString(p))
print(toString(q["tok"]["w"]))
val sendFirst = (t: Tok) => await(async(() => t["n"]))
print(toString(sendFirst(toks[0])))
print(toString(await(async(() => mk(2)[0]))))
"#;

const WRITTEN_LAYOUT: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"

type Cnt = { "label": String, "n": Int32 }

val fresh = (): Cnt => { "label": "c", "n": 424242 }

val a = fresh()
val b = fresh()
a["n"] = 5
print(toString(a["n"]))
print(toString(b["n"]))
print(toString(fresh()["n"]))
"#;

fn static_record_lines(ir: &str) -> Vec<&str> {
    ir.lines().filter(|l| l.contains("@static_record")).collect()
}

#[test]
fn test_constant_record_literals_are_static_and_behave_like_heap_records() {
    let want = run_env(CONSTANT_LITERALS, &[("LIN_NO_IMMUT", "1")]);
    assert!(want.len() >= 10, "unexpected output: {want:?}");
    assert_eq!(run(CONSTANT_LITERALS), want);
    let ir = build_ir(CONSTANT_LITERALS);
    let statics = static_record_lines(&ir);
    assert!(statics.iter().any(|l| l.contains("i32 424242")), "the constant Tok literal should be emitted as a global:\n{}", statics.join("\n"));
    assert!(statics.iter().any(|l| l.contains("i64 77")), "the nested constant literal's parent should be a global:\n{}", statics.join("\n"));
}

#[test]
fn test_static_record_literals_are_not_shared_when_the_layout_is_written() {
    assert_eq!(run(WRITTEN_LAYOUT), vec!["5", "424242", "424242"]);
    let ir = build_ir(WRITTEN_LAYOUT);
    assert!(
        !static_record_lines(&ir).iter().any(|l| l.contains("i32 424242")),
        "a layout the program writes must not be emitted as a global"
    );
}

const IS_ON_RAW_RECORDS: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { parseInt32 } from "std/number"
import { push, length } from "std/array"
import { range, for } from "std/iter"

type Rec = { "kind": String, "n": Int32 }
type Other = { "kind": String, "n": Int32, "extra": Boolean }

val label = <T>(v: T): String =>
  return if v is Null then "null" else if v is String then "str" else if v is Int32 then "int" else if v is Rec then "rec" else "other"

val probeNullable = (v: Rec | Null): String =>
  return match v
    is Null => "null"
    else => "rec"

val probeString = (v: Rec | String): String =>
  return match v
    is String => "str"
    else => "rec"

// A constant literal (a static, refcount IMMORTAL_RC), one built at run time (refcount 1) and one
// retained until its refcount is exactly 256 (low byte 0) must classify identically.
val build = (n: Int32): Rec => { "kind": "k", "n": n }
val held: Rec[] = []

val staticRec: Rec | Null = { "kind": "k", "n": 424242 }
val fresh: Rec | Null = build(parseInt32("5"))
val shared: Rec = build(parseInt32("6"))
range(0, 255).for(i => push(held, shared))
val sharedNullable: Rec | Null = shared

print(probeNullable(staticRec))
print(probeNullable(fresh))
print(probeNullable(sharedNullable))
print(probeNullable(null))
val sStr: Rec | String = { "kind": "k", "n": 1 }
print(probeString(sStr))
print(probeString("s"))
print(label(staticRec))
print(label(fresh))
print(label(sharedNullable))
print(label(5))
print(label("x"))
print(label(null))
print(toString(length(held)))
"#;

#[test]
fn test_is_on_static_and_heap_records_never_reads_the_header_as_a_tag() {
    let want: Vec<&str> = vec!["rec", "rec", "rec", "null", "rec", "str", "rec", "rec", "rec", "int", "str", "null", "255"];
    for (asan, leaks) in [(false, false), (true, true)] {
        if let Some(out) = run_asan_case(IS_ON_RAW_RECORDS, asan, leaks) {
            assert_eq!(out, want, "asan={asan}");
        }
    }
    assert_eq!(run_env(IS_ON_RAW_RECORDS, &[("LIN_NO_IMMUT", "1")]), want);
}

const FROZEN_STATICS: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { frozen } from "std/async"

type Pt = { "label": String, "x": Int32 }

val build = (): Pt[] =>
  val points: Pt[] = []
  push(points, { "label": "a", "x": 1 })
  push(points, { "label": "b", "x": 2 })
  push(points, { "label": "c", "x": 3 })
  return frozen(points)

val pts = build()
print(toString(length(pts)))
print(toString(pts[1]["x"]))
print(pts[2]["label"])
"#;

#[test]
fn test_frozen_array_of_constant_records_is_repacked_inline() {
    let (out, stats) = run_with_stderr(FROZEN_STATICS, &[("LIN_FREEZE_STATS", "1")]);
    assert_eq!(out, vec!["3", "2", "c"]);
    assert!(stats.contains("repacked_0xfd_arrays=1"), "an array of immortal constant records should repack to inline: {stats}");
    assert!(static_record_lines(&build_ir(FROZEN_STATICS)).iter().any(|l| l.contains("i32 3")), "the literals should be static records");
    for (asan, leaks) in [(false, false), (true, true)] {
        if let Some(o) = run_asan_case(FROZEN_STATICS, asan, leaks) {
            assert_eq!(o, vec!["3", "2", "c"], "asan={asan}");
        }
    }
}

fn run_with_stderr(source: &str, runtime_env: &[(&str, &str)]) -> (Vec<String>, String) {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_stderr_{id}.lin"));
    let bin_path = ws.join(format!("target/lin_test_stderr_{id}"));
    fs::write(&src_path, source).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "build failed: {}", String::from_utf8_lossy(&compile.stderr));
    let out = std::process::Command::new(&bin_path).envs(runtime_env.iter().copied()).output().expect("failed to run binary");
    let _ = fs::remove_file(&bin_path);
    assert!(out.status.success(), "binary failed: {}", String::from_utf8_lossy(&out.stderr));
    (String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect(), String::from_utf8_lossy(&out.stderr).to_string())
}
const RECORD_PUSH_GROWTH: &str = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { push, length, partition } from "std/array"
import { range, for } from "std/iter"

type Row = { "id": Int32, "tag": String }

val rows: Row[] = []
range(0, 1000).for(i => push(rows, { "id": i, "tag": "t${toString(i % 7)}" }))
val parts = rows.partition(r => r["id"] % 3 == 0)
print(toString(length(parts[0])))
print(toString(length(parts[1])))
print(toString(parts[0][333]["id"]))
print(toString(parts[1][665]["tag"]))
"#;

#[test]
fn test_record_array_push_inline_path_grows_and_keeps_every_element() {
    assert_eq!(run(RECORD_PUSH_GROWTH), vec!["334", "666", "999", "t4"]);
    assert!(build_ir(RECORD_PUSH_GROWTH).contains("spush_fast"), "a pointer-backed record push should have an inline fast path");
}


const STATIC_RECORD_IN_UNION_SLOTS: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { parseInt32 } from "std/number"

type Addr = { "street": String, "n": Int32 }
type Person = { "name": String, "addr": Addr | Null }

val viaIndex = (a: Addr | Null): String | Null => a["street"]
val viaAny = (a: AnyVal): String => toString(a)
val build = (n: Int32): Addr => { "street": "h", "n": n }

val s: Addr | Null = { "street": "s", "n": 1 }
val h: Addr | Null = build(parseInt32("2"))
print(toString(viaIndex(s)))
print(toString(viaIndex(h)))
print(toString(s["street"]))
print(toString(h["street"]))
val sa: AnyVal = s
val ha: AnyVal = h
print(viaAny(sa))
print(viaAny(ha))
print(viaAny(s))
print(toString(s == h))
val p1: Person = { "name": "p", "addr": { "street": "x", "n": 3 } }
val p2: Person | Null = { "name": "q", "addr": { "street": "y", "n": 4 } }
print(toString(p1["addr"]["street"]))
print(toString(p2["addr"]["street"]))
print(toString(p2["name"]))
val arr: (Addr | Null)[] = [{ "street": "z", "n": 5 }, null]
print(toString(arr))
val j: AnyVal = { "street": "m", "n": 6 }
print(toString(j["street"]))
val sum = if parseInt32("1") == 1 then s else h
print(toString(sum["street"]))
"#;

#[test]
fn test_static_record_through_union_typed_slots_reads_like_a_heap_record() {
    let want: Vec<&str> = vec![
        "s", "h", "s", "h",
        r#"{"street": "s", "n": 1}"#, r#"{"street": "h", "n": 2}"#, r#"{"street": "s", "n": 1}"#,
        "false", "x", "y", "q", r#"[{"street": "z", "n": 5}, null]"#, "m", "s",
    ];
    for (asan, leaks) in [(false, false), (true, true)] {
        if let Some(out) = run_asan_case(STATIC_RECORD_IN_UNION_SLOTS, asan, leaks) {
            assert_eq!(out, want, "asan={asan}");
        }
    }
    assert_eq!(run_env(STATIC_RECORD_IN_UNION_SLOTS, &[("LIN_NO_IMMUT", "1")]), want);
}

/// #1328: a function value taken at a narrower parameter type is given the caller's records, so a
/// write it makes counts against their layout.
#[test]
fn test_a_record_written_only_through_a_function_value_is_not_frozen() {
    let head = r##"import { print } from "std/io"
type R = { "n": Int32 }
type W = { "n": Int32, "s": String }
val w = (p: R | String): Null =>
  if p is R then p["n"] = 9
  return null
val box = { "f": w }
val v: W = { "n": 1, "s": "s" }
val run = (f: (W) => Null): Null => f(v)
"##;
    for call in [
        "run(box[\"f\"])",
        "run(w)",
        "val h: { \"g\": (W) => Null } = { \"g\": box[\"f\"] }\nh[\"g\"](v)",
        "val fs: ((W) => Null)[] = [w]\nfs[0](v)",
    ] {
        assert_eq!(run(&format!("{head}{call}\nprint(v[\"n\"])\n")), vec!["9"], "{call}");
    }
}

/// #1342: a sum's node written under its variant's record type counts against the sum's layout. The
/// immutability verifier aborts the program otherwise.
#[test]
fn test_a_write_through_a_variants_record_type_counts_against_the_sum() {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_{id}"));
    let program = r##"import { print } from "std/io"
import { for } from "std/iter"
type L = { "type": "l", "n": Int32 }
type R = { "type": "r", "u": Int32, "next": T | Null }
type T = L | R
val h: T | Null = { "type": "r", "u": 1, "next": null }
val g = h
if g is L then
  print("l")
else
  [g].for(x =>
    x["u"] = 2
    return null
  )
print(h)
"##;
    fs::write(&src, program).unwrap();
    let compile = lin_cmd()
        .env("LIN_VERIFY_IMMUT", "1")
        .args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .unwrap();
    let _ = fs::remove_file(&src);
    assert!(compile.status.success(), "{}", String::from_utf8_lossy(&compile.stderr));
    let out = Command::new(&bin).output().unwrap();
    let _ = fs::remove_file(&bin);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), r#"{"type": "r", "u": 2, "next": null}"#);
}
