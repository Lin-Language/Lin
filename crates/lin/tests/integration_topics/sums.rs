//! Sum types, tagged unions, and union narrowing.

#[allow(unused_imports)]
use super::*;

// `arrayAllocateFilled(n, node)` over a sum type stored the raw node pointer as if it were a box, so
// every element read failed with "value is not of the expected sum type". The node is stored in a
// keep-packed slot, one reference per slot.
#[test]
fn test_array_allocate_filled_with_a_sum_node() {
    let src = r##"import { print } from "std/io"
import { arrayAllocateFilled, set } from "std/array"
type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "w": String }
type S = A | B
val mk = (i: Int32): S => if i % 2 == 0 then { "k": "a", "v": i } else { "k": "b", "w": "x${i}" }
val show = (s: S): String =>
  return match s
    is A => "a${s["v"]}"
    is B => s["w"]
val filled: S[] = arrayAllocateFilled(3, mk(4))
print(show(filled[2]))
set(filled, 1, mk(3))
print(show(filled[1]))
print(filled)
val strs: S[] = arrayAllocateFilled(2, mk(7))
print(show(strs[0]))
val none: S[] = arrayAllocateFilled(0, mk(1))
print(none)
"##;
    let expected = run(src);
    assert_eq!(
        expected,
        vec![
            "a4",
            "x3",
            r#"[{"k": "a", "v": 4}, {"k": "b", "w": "x3"}, {"k": "a", "v": 4}]"#,
            "x7",
            "[]",
        ]
    );
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// #883: an element read of a module-level sum-array literal that is only ever indexed makes no form
// check and has no general-read fallback (`lin_ir::array_form`), so nothing in a dispatch loop over it
// is a call. The same program runs under `LIN_VERIFY_ARRAY_FORM`, which compiles the checks back in
// and aborts if such a read misses.
#[test]
fn test_read_of_an_index_only_module_sum_array_is_unchecked() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { while } from "std/iter"
type Push = { "op": "push", "arg": Int64 }
type Add = { "op": "add" }
type Jmp = { "op": "jmp", "target": Int32 }
type Halt = { "op": "halt" }
type Ins = Push | Add | Jmp | Halt
val program: Ins[] = [
  { "op": "push", "arg": 5i64 },
  { "op": "add" },
  { "op": "jmp", "target": 3 },
  { "op": "halt" }
]
var pc = 0
var acc = 0i64
var running = true
while(() =>
  if running then
    val ins = program[pc]
    pc = pc + 1
    match ins
      is Push => acc = acc + ins["arg"]
      is Add => acc = acc + 1i64
      is Jmp => pc = ins["target"]
      is Halt => running = false
    true
  else
    false
)
print(toString(acc))
"##;
    assert_eq!(run(src), vec!["6"]);
    assert_eq!(run_env(src, &[("LIN_VERIFY_ARRAY_FORM", "1")]), vec!["6"]);
    assert_eq!(run_rc_exact(src), vec!["6"]);
    let ir = build_ir(src);
    let main = ir_function(&ir, "main");
    assert!(!main.contains("@lin_array_get_tagged"), "the read of `program` must have no general-read fallback:\n{main}");
    assert!(!main.contains("ir_aget_kp_issum"), "the read of `program` must not test the slot's form:\n{main}");
    // Out of range is still the bounds fault.
    let err = run_expecting_fault(&src.replace(r#"{ "op": "jmp", "target": 3 }"#, r#"{ "op": "jmp", "target": 9 }"#));
    assert!(err.contains("array index 9 out of bounds (len 4)"), "{err}");
}

// #883: an array built by `map` or by pushing packed nodes, in a module slot or a local, and only
// indexed, read and measured afterwards, has unchecked element reads as well; the verifier agrees.
#[test]
fn test_sum_arrays_built_by_map_and_push_have_unchecked_reads() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map } from "std/iter"
import { push, length } from "std/array"
type Circle = { "k": "c", "r": Int32 }
type Rect = { "k": "r", "w": Int32, "h": Int32 }
type Shape = Circle | Rect
val mk = (i: Int32): Shape =>
  return if i % 2 == 0 then
    { "k": "c", "r": i }
  else
    { "k": "r", "w": i, "h": 2 }
val area = (s: Shape): Int32 =>
  return match s
    is Circle => s["r"] * 3
    is Rect => s["w"] * s["h"]
val shapes: Shape[] = range(0, 10).map(mk)
val local = (n: Int32): Int32 =>
  val built: Shape[] = []
  range(0, n).for(i => push(built, mk(i)))
  var total = 0
  range(0, length(built)).for(i => total = total + area(built[i]))
  return total
var sum = 0
range(0, 10).for(i => sum = sum + area(shapes[i]))
print(toString(sum))
print(toString(local(6)))
"##;
    assert_eq!(run(src), vec!["110", "36"]);
    assert_eq!(run_env(src, &[("LIN_VERIFY_ARRAY_FORM", "1")]), vec!["110", "36"]);
    assert_eq!(run_rc_exact(src), vec!["110", "36"]);
    let ir = build_ir(src);
    assert!(!ir.contains("ir_aget_kp_issum"), "no element read of these arrays tests the slot's form");
}

// #883: a sum array that the module does anything else with keeps the checked read, because it can
// then hold an element that is not a packed node: here a map written through an `AnyVal` alias, a
// decoded array, and arrays that are passed on, reassigned or built by a spread.
#[test]
fn test_sum_array_reads_stay_checked_when_the_array_escapes() {
    let prelude = r##"import { print } from "std/io"
import { push } from "std/array"
type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "w": String }
type S = A | B
val show = (s: S): String =>
  return match s
    is A => "a${s["v"]}"
    is B => s["w"]
"##;
    let cases: [(&str, &str, &[&str]); 5] = [
        (
            "written through an AnyVal alias",
            r#"val xs: S[] = [{ "k": "a", "v": 1 }, { "k": "b", "w": "q" }]
val alias: AnyVal = xs
alias[0] = { "k": "b", "w": "patched" }
print(show(xs[0]))
print(show(xs[1]))"#,
            &["patched", "q"],
        ),
        (
            "decoded from AnyVal",
            r#"val raw: AnyVal = [{ "k": "a", "v": 7 }, { "k": "b", "w": "z" }]
val xs: S[] = raw
print(show(xs[0]))
print(show(xs[1]))"#,
            &["a7", "z"],
        ),
        (
            "passed to a function",
            r#"val xs: S[] = [{ "k": "a", "v": 1 }]
val grow = (ys: S[]): Null =>
  val any: AnyVal = ys
  any[0] = { "k": "a", "v": 42 }
  null
grow(xs)
print(show(xs[0]))"#,
            &["a42"],
        ),
        (
            "a mutable binding",
            r#"var xs: S[] = [{ "k": "a", "v": 1 }]
val raw: AnyVal = [{ "k": "b", "w": "later" }]
xs = raw
print(show(xs[0]))"#,
            &["later"],
        ),
        (
            "built with a spread of a decoded array",
            r#"val raw: AnyVal = [{ "k": "b", "w": "s" }]
val decoded: S[] = raw
val xs: S[] = [{ "k": "a", "v": 1 }, ...decoded]
print(show(xs[1]))"#,
            &["s"],
        ),
    ];
    for (name, body, want) in cases {
        let src = format!("{prelude}{body}\n");
        let want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
        assert_eq!(run(&src), want, "{name}");
        assert_eq!(run_env(&src, &[("LIN_VERIFY_ARRAY_FORM", "1")]), want, "{name} (verifier)");
        let main = ir_function(&build_ir(&src), "main");
        assert!(main.contains("ir_aget_kp_issum"), "{name}: the read must keep its form check:\n{main}");
    }
}

// #826: a sum node assigned into an element of an `AnyVal[]` (or any array of boxes) is boxed like a
// pushed one; the bare node pointer used to be stored in the slot and printed as an integer.
#[test]
fn test_sum_node_assigned_into_an_anyval_array_element_is_boxed() {
    let src = r##"import { print } from "std/io"
type Circle = { "k": "circle", "r": Int32 }
type Sq = { "k": "sq", "s": Int32 }
type Shape = Circle | Sq
val mk = (r: Int32): Shape => { "k": "circle", "r": r }
val s = mk(1)
val anys: AnyVal[] = [1, "a", mk(3)]
anys[0] = s
anys[1] = mk(5)
anys[2] = mk(9)
print(anys)
print(s)
val maybe: (Shape | Null)[] = [null, mk(2)]
maybe[0] = mk(4)
maybe[1] = null
print(maybe)
val mixed: (Int32 | String)[] = [1, "b"]
mixed[0] = 7
print(mixed)
"##;
    let expected = run(src);
    assert_eq!(
        expected,
        vec![
            r#"[{"k": "circle", "r": 1}, {"k": "circle", "r": 5}, {"k": "circle", "r": 9}]"#,
            r#"{"k": "circle", "r": 1}"#,
            r#"[{"k": "circle", "r": 4}, null]"#,
            r#"[7, "b"]"#,
        ]
    );
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

const SUM_ELEMENT_READ_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map } from "std/iter"
import { push, length, at } from "std/array"
type Circle = { "kind": "circle", "r": Int32 }
type Rect = { "kind": "rect", "w": Int32, "h": Int32 }
type Shape = Circle | Rect
val area = (s: Shape): Int32 =>
  return match s
    is Circle => s["r"] * 3
    is Rect => s["w"] * s["h"]
val lit: Shape[] = [{ "kind": "circle", "r": 2 }, { "kind": "rect", "w": 3, "h": 4 }]
val pushed: Shape[] = []
range(0, 5).for(i => push(pushed, if i % 2 == 0 then { "kind": "circle", "r": i } else { "kind": "rect", "w": i, "h": 2 }))
val mapped: Shape[] = [1, 2, 3].map((i: Int32): Shape => if i == 2 then { "kind": "rect", "w": i, "h": i } else { "kind": "circle", "r": i })
val empty: Shape[] = []
var total: Int32 = 0
range(0, 300).for(i =>
  total = total + area(lit[i % 2]) + area(pushed[i % 5]) + area(mapped[i % 3])
)
print(toString(total))
print(toString(empty.length()))
print(toString(lit[1]["kind"] == "rect"))
"#;

#[test]
fn test_sum_element_reads_cover_keep_packed_materialised_and_empty_arrays() {
    let out = run(SUM_ELEMENT_READ_SRC);
    assert_eq!(out, vec!["5860", "0", "true"]);
}

#[test]
fn test_sum_element_read_out_of_bounds_still_faults() {
    let src = SUM_ELEMENT_READ_SRC.replace(r#"print(toString(lit[1]["kind"] == "rect"))"#, "print(toString(area(lit[7 + length(lit)])))");
    let err = run_expecting_fault(&src);
    assert!(!err.is_empty(), "an out-of-bounds sum element read must fault");
}

const DISCARDED_MATCH_RESULT_SRC: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { set, arrayAllocateFilled } from "std/array"
type Inc = { "op": "inc", "by": Int32 }
type Dec = { "op": "dec", "by": Int32 }
type Reset = { "op": "reset" }
type Op = Inc | Dec | Reset
val ops: Op[] = [{ "op": "inc", "by": 3 }, { "op": "dec", "by": 1 }, { "op": "reset" }, { "op": "inc", "by": 5 }]
var acc: Int32 = 0
var hits: Int32 = 0
val slots: Int32[] = arrayAllocateFilled(4, 0)
val step = (i: Int32): Int32 =>
  val op = ops[i % 4]
  match op
    is Inc =>
      acc = acc + op["by"]
      hits = hits + 1
    is Dec =>
      acc = acc - op["by"]
      set(slots, 1, acc)
    else =>
      acc == 0
  return acc + slots[1]
var total: Int64 = 0
range(0, 400).for(i =>
  total = total + step(i % 4)
)
print(toString(total))
print(toString(acc))
print(toString(hits))
"#;

#[test]
fn test_discarded_match_result_is_not_boxed() {
    let out = run(DISCARDED_MATCH_RESULT_SRC);
    assert_eq!(out, vec!["278705", "700", "200"]);
    let ir = build_ir(DISCARDED_MATCH_RESULT_SRC);
    let start = ir.find("define internal i32 @step(").expect("step function");
    let body = &ir[start..];
    let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
    for sym in ["@lin_box_int32(", "@lin_box_null(", "@lin_box_bool("] {
        assert_eq!(body.matches(sym).count(), 0, "the discarded match result is still boxed ({sym})");
    }
    // `ops` is a module-level literal that is only indexed, so its element read has no general path
    assert_eq!(body.matches("@lin_tagged_release(").count(), 0, "unexpected box releases in step");
    let few = leak_counts_with_leak_runtime_env(DISCARDED_MATCH_RESULT_SRC, "disc_match_a", &[]);
    let many = leak_counts_with_leak_runtime_env(&DISCARDED_MATCH_RESULT_SRC.replace("range(0, 400)", "range(0, 800)"), "disc_match_b", &[]);
    if let (Some((live_a, _)), Some((live_b, _))) = (few, many) {
        assert_eq!(live_a, live_b, "discarded match results leaked per iteration");
    }
}

// #813: a sum value stored into an integer-keyed map is materialised into a boxed map like a
// string-keyed store; the raw node used to be stored as if it were a box and failed to read back.
#[test]
fn test_sum_value_in_an_integer_keyed_map_reads_back() {
    let src = r##"import { print } from "std/io"
import { for, range } from "std/iter"
type Circle = { "k": "c", "r": Float64 }
type Rect = { "k": "r", "w": Float64, "h": Float64, "name": String }
type Shape = Circle | Rect
val mk = (i: Int32): Shape =>
  return if i % 2 == 0 then { "k": "c", "r": i * 1.0 } else { "k": "r", "w": i * 1.0, "h": 2.0, "name": "r${i}" }
val area = (s: Shape): Float64 =>
  return match s
    is Circle => s["r"]
    is Rect => s["w"] * s["h"]
var m: { Int32: Shape } = {}
var wide: { Int64: Shape | Null } = {}
var total: Float64 = 0.0
range(0, 40).for(i =>
  m[i % 5] = mk(i)
  wide[i % 3] = if i % 4 == 0 then null else mk(i)
  val s = m[i % 5]
  match s
    is Null => null
    else => total = total + area(s)
)
val kept = mk(7)
m[100] = kept
print(m[1])
print(m[100])
print(kept)
print(wide[2])
print(wide[9])
print(total)
"##;
    let expected = run(src);
    assert_eq!(expected.len(), 6);
    assert_eq!(expected[1], r#"{"k": "r", "w": 7.0, "h": 2.0, "name": "r7"}"#);
    assert_eq!(expected[1], expected[2]);
    assert_eq!(expected[4], "null");
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// #807: a local narrowed to ONE variant of a sum whose variants have nullable sum children, passed to
// a parameter of the sum (or `S | Null`), is the same node. It used to be converted into the variant
// record and back, which rc_insert could not model for a variant with nullable sum children.
#[test]
fn test_narrowed_single_variant_with_nullable_children_passes_as_the_sum() {
    let src = r##"import { print } from "std/io"
type Leaf = { "k": "leaf", "v": Int32 }
type Bin = { "k": "bin", "l": Tr | Null, "r": Tr | Null }
type Tr = Leaf | Bin
val size = (t: Tr | Null): Int32 =>
  return match t
    is Null => 0
    is Leaf => 1
    is Bin => 1 + size(t["l"]) + size(t["r"])
val sizeNN = (t: Tr): Int32 => size(t)
val f = (t: Tr): Int32 =>
  return match t
    is Bin => size(t)
    else => 0
val g = (t: Tr): Int32 =>
  return match t
    is Bin => sizeNN(t)
    is Leaf => sizeNN(t)
val x: Tr = { "k": "bin", "l": { "k": "leaf", "v": 1 }, "r": { "k": "bin", "l": null, "r": { "k": "leaf", "v": 2 } } }
val y: Tr = { "k": "leaf", "v": 3 }
print(f(x))
print(f(y))
print(g(x))
print(g(y))
"##;
    let expected = vec!["4", "0", "4", "1"];
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// #591: `arr[i] = node` into a `Shape[]` stores the node itself in a keep-packed box instead of
// materialising a map, and a later read shares it. The stored node, the source variable, the
// assignment's own value and an element read back keep distinct references.
#[test]
fn test_sum_array_element_assignment_stores_the_node_itself() {
    let src = r##"import { print } from "std/io"
import { for, range, map } from "std/iter"
import { push } from "std/array"
type Circle = { "k": "c", "r": Float64 }
type Rect = { "k": "r", "w": Float64, "h": Float64, "name": String }
type Shape = Circle | Rect
val mk = (i: Int32): Shape =>
  return if i % 2 == 0 then { "k": "c", "r": i * 1.0 } else { "k": "r", "w": i * 1.0, "h": 2.0, "name": "r${i}" }
val area = (s: Shape): Float64 =>
  return match s
    is Circle => s["r"]
    is Rect => s["w"] * s["h"]
val label = (s: Shape): String =>
  return match s
    is Circle => "c"
    is Rect => s["name"]
val shapes: Shape[] = range(0, 4).map(mk)
val fresh = mk(7)
shapes[1] = fresh
shapes[3] = mk(8)
val echoed = (shapes[2] = fresh)
var total: Float64 = 0.0
range(0, 50).for(r =>
  range(0, 4).for(i =>
    shapes[i] = mk(i + r)
    total = total + area(shapes[i])
  )
)
print(label(fresh))
print(label(echoed))
print(label(shapes[0]))
print(area(fresh))
print(total)
print(shapes)
"##;
    let expected = run(src);
    assert_eq!(expected.len(), 6);
    assert_eq!(expected[0], "r7");
    assert_eq!(expected[1], "r7");
    assert_eq!(expected[3], "14.0");
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
    let prog = |reps: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ for, range, map }} from "std/iter"
type Circle = {{ "k": "c", "r": Float64 }}
type Rect = {{ "k": "r", "w": Float64, "h": Float64 }}
type Shape = Circle | Rect
val mk = (i: Int32): Shape => if i % 2 == 0 then {{ "k": "c", "r": i * 1.0 }} else {{ "k": "r", "w": i * 1.0, "h": 2.0 }}
val shapes: Shape[] = range(0, 8).map(mk)
range(0, {reps}).for(r =>
  range(0, 8).for(i =>
    shapes[i] = mk(i + r)
  )
)
print(shapes)
"#
        )
    };
    if let (Some((_, few)), Some((_, many))) = (
        leak_counts_with_leak_runtime_env(&prog(2), "sumset_a", &[]),
        leak_counts_with_leak_runtime_env(&prog(20), "sumset_b", &[]),
    ) {
        // The node `mk` builds plus the 16-byte keep-packed box are the only allocations per assignment.
        assert!(many - few <= 18 * 8 * 2 + 8, "assignment allocated beyond the node itself ({few} vs {many})");
    }
}

/// True when `ir` allocates a sum node: the raw `lin_obj_alloc` call whose
/// result is named `%sumnode*` (sealed records share the allocator but name theirs `%sealed_obj*`).
pub(crate) fn has_sumnode_alloc(ir: &str) -> bool {
    ir.lines().any(|l| l.trim_start().starts_with("%sumnode") && l.contains("ptr @lin_obj_alloc("))
}

/// #648: a `{ String: T }` map field of a sum variant is released, frozen and transferred as a map, not as a child sum node.
#[test]
fn test_sum_variant_map_field_drops_and_reads_cleanly() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"
type A = { "k": "a", "m": { String: Int32 } }
type B = { "k": "b", "n": Int32 }
type E = A | B
val mk = (i: Int32): E => { "k": "a", "m": { "x": i } }
val total = (e: E): Int32 =>
  return match e
    is { "k": "a", "m": m } => m["x"] ?? 0
    is { "k": "b", "n": n } => n
var n = 0
var t = 0
range(0, 100).for(i =>
  val e = mk(i)
  n = n + 1
  t = t + total(e)
)
print(n)
print(toString(t))
print(toString(total({ "k": "b", "n": 7 })))
"##;
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, vec!["100", "4950", "7"]);
    }
}

#[test]
fn test_sum_shared_field_array_and_recursive_child() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

type P = { "type": "p", "v": Int32[] }
type Q = { "type": "q", "v": String }
type R = P | Q
val show = (r: R): String =>
  return match r
    has { "v": v } => toString(v)
    else => "none"
val p: R = { "type": "p", "v": [1, 2, 3] }
val q: R = { "type": "q", "v": "hi" }
print(show(p))
print(show(q))

type L = { "k": "leaf", "v": Int32 }
type N = { "k": "node", "v": T }
type T = L | N
val inner = (t: T): String =>
  return match t
    has { "v": v } => toString(v)
    else => "none"
val leaf: T = { "k": "leaf", "v": 5 }
val node: T = { "k": "node", "v": leaf }
print(inner(leaf))
print(inner(node))
"#);
    assert_eq!(output, vec!["[1, 2, 3]", "hi", "5", r#"{"k": "leaf", "v": 5}"#]);
}

#[test]
fn test_sum_shared_field_value_escapes_the_read() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { range, for } from "std/iter"

type A = { "type": "a", "v": Int32 }
type B = { "type": "b", "v": String }
type S = A | B

val direct = (s: S): Int32 | String => s["v"]
val viaVal = (s: S): Int32 | String =>
  val x = s["v"]
  return x
val boxed = (s: S): { "w": Int32 | String } => { "w": s["v"] }
val capt = (s: S): () => Int32 | String =>
  val x = s["v"]
  return () => x

val mk = (i: Int32): S =>
  return if i % 2 == 0 then { "type": "a", "v": i } else { "type": "b", "v": "s${i}" }

val keep: (Int32 | String)[] = []
range(0, 4).for(i =>
  push(keep, direct(mk(i)))
  push(keep, viaVal(mk(i)))
  push(keep, boxed(mk(i))["w"])
  push(keep, capt(mk(i))())
)
keep.for(k => print(toString(k)))
"#;
    let expect: Vec<String> = ["0", "s1", "2", "s3"]
        .iter()
        .flat_map(|s| std::iter::repeat(s.to_string()).take(4))
        .collect();
    for asan in [false, true] {
        if let Some(out) = run_asan_case(src, asan, asan) {
            assert_eq!(out, expect, "asan={asan}");
        }
    }
}

// Sum variants carrying tagged-slot fields (`T | Null`, unions, function types) are packed
// `SumNode`s: build, match, field read, equality, print, `toJson`/`fromJson` (including rejection of
// a wrongly typed field), records/arrays/maps holding them, worker transfer, freeze, async, and a
// recursive sum with a tagged field. The expected output is what the boxed representation
// (`LIN_NO_SUM_TAGGED=1`) produces.
#[test]
fn test_sum_variants_with_tagged_slot_fields() {
    let out = run(r##"import { print } from "std/io"
import { toJson, fromJson } from "std/json"
import { for, range, map } from "std/iter"
import { push } from "std/array"
import { worker, request, frozen, async, await } from "std/async"

type A = { "k": "a", "label": String | Null, "n": Int32 }
type B = { "k": "b", "opt": Int32 | Null, "f": Float64 | Null }
type C = { "k": "c", "any": Int32 | String[] | Null, "tail": Int32 }
type D = { "k": "d", "u": Int64 | String, "name": String }
type E = { "k": "e", "fn": (Int32) => Int32, "base": Int32 }
type G = { "k": "g", "n": Int32 }
type S = A | B | C | D
type F = E | G

val mk = (i: Int32): S =>
  val r = i % 5
  return if r == 0 then { "k": "a", "label": if i % 2 == 0 then "L${i}" else null, "n": i }
  else if r == 1 then { "k": "b", "opt": if i % 3 == 0 then null else i, "f": if i % 2 == 0 then 1.5 else null }
  else if r == 2 then { "k": "c", "any": if i % 2 == 0 then ["a${i}", "b"] else if i % 3 == 0 then i else null, "tail": i }
  else { "k": "d", "u": if i % 2 == 0 then 7i64 else "s${i}", "name": "nm${i}" }

val mkF = (i: Int32): F =>
  return if i % 2 == 0 then { "k": "e", "fn": (x: Int32) => x + i, "base": i } else { "k": "g", "n": i }

val showF = (f: F): String =>
  return match f
    is E => "E ${f["fn"](10)} ${f["base"]}"
    is G => "G ${f["n"]}"

val show = (s: S): String =>
  return match s
    is A => "A ${s["label"]} ${s["n"]}"
    is B => "B ${s["opt"]} ${s["f"]}"
    is C => "C ${s["any"]} ${s["tail"]}"
    is D => "D ${s["u"]} ${s["name"]}"

range(0, 10).for(i => print(show(mk(i))))
range(0, 4).for(i => print(showF(mkF(i))))

type Holder = { "a": S, "b": S[] }
val h: Holder = { "a": mk(0), "b": [mk(0), mk(1), mk(2), mk(3), mk(4)] }
print(show(h["a"]))
h["b"].for(x => print(show(x)))

val m = { "p": mk(5), "q": mk(6) }
print(show(m["p"]))
print(show(m["q"]))

print(mk(0) == mk(0))
print(mk(0) == mk(10))
print(mk(0) == mk(1))
print(toJson(mk(0)))
print(toJson(mk(1)))
print(toJson(mk(3)))
print(mk(2))
print(mk(0))

val back = (j: AnyVal): String =>
  val r = S.fromJson(j)
  return match r
    is Error => "ERR"
    else => show(r)
print(back(mk(0)))
print(back(mk(1)))
print(back({ "k": "a", "label": "x", "n": 1 }))
print(back({ "k": "a", "n": 2 }))
print(back({ "k": "b", "opt": 4, "f": 2.5 }))
print(back({ "k": "c", "any": ["z", "y"], "tail": 3 }))
print(back({ "k": "c", "any": { "z": 1 }, "tail": 3 }))
print(back({ "k": "d", "u": "str", "name": "q" }))
print(back({ "k": "d", "u": 12, "name": "q" }))
print(back({ "k": "a", "label": 5, "n": 1 }))
print(back({ "k": "b", "opt": "x", "f": null }))
print(back({ "k": "d", "u": true, "name": "q" }))

val w = worker((msg: S) => show(msg), () => null)
print(request(w, mk(0)))
print(request(w, mk(1)))
print(request(w, mk(3)))
print(await(async(() => show(mk(4)))))

val fz = frozen(mk(1))
print(show(fz))
val fz2 = frozen([mk(0), mk(2), mk(3)])
fz2.for(x => print(show(x)))

val p = async(() => show(mk(2)))
print(await(p))

type Leaf = { "k": "leaf", "tag": String | Null, "v": Int32 }
type Node = { "k": "node", "meta": Int32[] | Null, "l": Tree, "r": Tree | Null }
type Tree = Leaf | Node
val build = (d: Int32): Tree =>
  return if d == 0 then { "k": "leaf", "tag": if true then "t" else null, "v": d }
  else { "k": "node", "meta": [d], "l": build(d - 1), "r": if d % 2 == 0 then build(d - 1) else null }
val sum = (t: Tree): Int32 =>
  return match t
    is Leaf => t["v"] + 1
    is Node =>
      val r = t["r"]
      sum(t["l"]) + (if r == null then 0 else sum(r))
print(sum(build(6)))
print(build(2))
print(build(3) == build(3))
"##);
    assert_eq!(
        out,
        vec![
            "A L0 0",
            "B 1 null",
            "C [\"a2\", \"b\"] 2",
            "D s3 nm3",
            "D 7 nm4",
            "A null 5",
            "B null 1.5",
            "C null 7",
            "D 7 nm8",
            "D s9 nm9",
            "E 10 0",
            "G 1",
            "E 12 2",
            "G 3",
            "A L0 0",
            "A L0 0",
            "B 1 null",
            "C [\"a2\", \"b\"] 2",
            "D s3 nm3",
            "D 7 nm4",
            "A null 5",
            "B null 1.5",
            "true",
            "false",
            "false",
            "{\"k\":\"a\",\"label\":\"L0\",\"n\":0}",
            "{\"k\":\"b\",\"opt\":1,\"f\":null}",
            "{\"k\":\"d\",\"u\":\"s3\",\"name\":\"nm3\"}",
            "{\"k\": \"c\", \"any\": [\"a2\", \"b\"], \"tail\": 2}",
            "{\"k\": \"a\", \"label\": \"L0\", \"n\": 0}",
            "A L0 0",
            "B 1 null",
            "A x 1",
            "A null 2",
            "B 4 2.5",
            "C [\"z\", \"y\"] 3",
            "ERR",
            "D str q",
            "D 12 q",
            "ERR",
            "ERR",
            "ERR",
            "A L0 0",
            "B 1 null",
            "D s3 nm3",
            "D 7 nm4",
            "B 1 null",
            "A L0 0",
            "C [\"a2\", \"b\"] 2",
            "D s3 nm3",
            "C [\"a2\", \"b\"] 2",
            "8",
            "{\"k\": \"node\", \"meta\": [2], \"l\": {\"k\": \"node\", \"meta\": [1], \"l\": {\"k\": \"leaf\", \"tag\": \"t\", \"v\": 0}, \"r\": null}, \"r\": {\"k\": \"node\", \"meta\": [1], \"l\": {\"k\": \"leaf\", \"tag\": \"t\", \"v\": 0}, \"r\": null}}",
            "true",
        ]
    );
}

#[test]
fn test_sum_with_tagged_field_matches_without_map_lookups() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_sumtag_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_sumtag_{}", id));
    let ll_path = bin_path.with_extension("ll");
    fs::write(
        &src_path,
        r#"import { print } from "std/io"
type Circle = { "k": "c", "r": Float64, "label": String | Null }
type Rect = { "k": "r", "w": Float64, "h": Float64 }
type Shape = Circle | Rect
val area = (s: Shape): Float64 =>
  return match s
    is Circle => s["r"] * s["r"] * 3.0
    is Rect => s["w"] * s["h"]
val c: Shape = { "k": "c", "r": 2.0, "label": null }
val r: Shape = { "k": "r", "w": 2.0, "h": 3.0 }
print(area(c) + area(r))
"#,
    )
    .unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}", String::from_utf8_lossy(&compile.stderr));
    let ll = fs::read_to_string(&ll_path).expect("LLVM IR not emitted");
    let run_out = Command::new(&bin_path).output().expect("run built binary");
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(&ll_path);
    assert_eq!(String::from_utf8_lossy(&run_out.stdout).trim(), "18.0");
    let start = ll.find("define internal double @area").or_else(|| ll.find("define double @area")).expect("area function");
    let body = &ll[start..];
    let body = &body[..body.find("\n}").unwrap_or(body.len())];
    assert!(body.contains("sumnode_tag"), "area must switch on the inline tag:\n{body}");
    assert!(!body.contains("lin_map_get"), "area must not look fields up in a map:\n{body}");
}

fn emitted_ir(src: &str, tag: &str) -> String {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_{tag}_{id}.lin"));
    let bin_path = ws.join(format!("target/lin_test_{tag}_{id}"));
    let ll_path = bin_path.with_extension("ll");
    fs::write(&src_path, src).unwrap();
    let compile = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "compilation failed:\n{}", String::from_utf8_lossy(&compile.stderr));
    let ll = fs::read_to_string(&ll_path).expect("LLVM IR not emitted");
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(&ll_path);
    ll
}

// A recursive sum with a tagged field and a nullable child is a packed node; the same sum with an
// `AnyVal` nested anywhere in a field type (array, record, function) stays boxed.
#[test]
fn test_recursive_sum_with_tagged_field_is_packed_and_nested_anyval_stays_boxed() {
    let packed = |field: &str| {
        let src = format!(
            r##"import {{ print }} from "std/io"
type Leaf = {{ "k": "leaf", "v": Int32 }}
type Node = {{ "k": "node", "meta": {field}, "l": Tree, "r": Tree | Null }}
type Tree = Leaf | Node
val build = (d: Int32): Tree =>
  return if d == 0 then {{ "k": "leaf", "v": d }}
  else {{ "k": "node", "meta": null, "l": build(d - 1), "r": null }}
val depth = (t: Tree): Int32 =>
  return match t
    is Leaf => 0
    is Node => 1 + depth(t["l"])
print(depth(build(3)))
"##
        );
        emitted_ir(&src, "sumpk").contains("@__sumdesc_")
    };
    assert!(packed("Int32[] | Null"), "a recursive sum with a tagged field must be packed");
    for field in ["AnyVal[] | Null", "{ \"x\": AnyVal } | Int32 | Null", "((AnyVal) => Int32) | Null"] {
        assert!(!packed(field), "a field `{field}` mentioning AnyVal must keep the sum boxed");
    }
}

// A function-typed variant field survives a sub-union conversion (materialise then project): the
// projector hands the node the boxed copy of the entry, so the closure itself is stored and called.
#[test]
fn test_sum_function_field_survives_sub_union_conversion() {
    let src = r##"import { print } from "std/io"
type Leaf = { "t": "leaf", "s": String }
type Wrap = { "t": "wrap", "n": Int32, "f": (Int32) => Int32 }
type Pair = { "t": "pair", "a": Val, "b": Val }
type Val = Leaf | Wrap | Pair
val name = (v: Val): String => match v
  is Leaf => v["s"]
  else =>
    val w = v
    "w(${inner(w)})"
val inner = (v: Val): String => match v
  is Wrap => "wrap ${v["f"](v["n"])}"
  is Pair => "${name(v["a"])},${name(v["b"])}"
  else => "?"
val v: Val = { "t": "wrap", "n": 2, "f": (n: Int32): Int32 => n + 40 }
print(name(v))
val p: Val = { "t": "pair", "a": v, "b": { "t": "leaf", "s": "x" } }
print(name(p))
"##;
    let expected = vec!["w(wrap 42)", "w(w(wrap 42),x)"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// calc's shape: a recursive AST sum whose variant has a union-of-literals field (a tagged slot), read
// without narrowing through a `Success<Ast> | Failure` result. The un-narrowed string-key read of a
// sum node is a fresh owned box, and the exact RC model must say so.
#[test]
fn test_sum_unnarrowed_key_read_through_result_sum_is_owned() {
    let src = r##"import { print } from "std/io"
type Failure = { "type": "failure", "error": String }
type Success<T> = { "type": "success", "value": T }
type Operator = "+" | "-" | "*" | "/"
type Num = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "binop", "op": Operator, "left": Ast, "right": Ast }
type Ast = Num | BinOp
type Parsed = Success<Ast> | Failure
val mk = (o: Operator, a: Int32, b: Int32): Parsed =>
  return { "type": "success", "value": { "kind": "binop", "op": o, "left": { "kind": "num", "value": a }, "right": { "kind": "num", "value": b } } }
val ast = mk("+", 1, 2)["value"]
print(ast["kind"])
print(ast["op"])
print(ast["left"]["value"])
print(ast["right"]["value"])
"##;
    let expected = vec!["binop", "+", "1", "2"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// `lin_obj_alloc` does not zero its block: a sum node's tagged slots must be zeroed before the slot
// store, which reads the old content to release it. The debug runtime fills new blocks with
// `LIN_POISON_BYTE`; filling with a live tag byte (TAG_STR = 6, TAG_ARRAY = 8) turns any slot that
// is read before it is written into a wild release. Every variant shape: a tagged field, several,
// next to plain fields, built directly and through the sub-union projector.
#[test]
fn test_sum_tagged_slots_are_zeroed_on_construction_under_poisoned_allocator() {
    let src = r##"import { print } from "std/io"
type A = { "k": "a", "label": String | Null, "n": Int32 }
type B = { "k": "b", "opt": Int32 | Null, "g": Float64 | Null, "s": String }
type W = { "k": "w", "n": Int32, "f": (Int32) => Int32, "tail": Int32[] | Null }
type P = { "k": "p", "a": S, "b": S }
type S = A | B | W | P
val show = (s: S): String =>
  return match s
    is A => "A ${s["label"]} ${s["n"]}"
    is B => "B ${s["opt"]} ${s["g"]} ${s["s"]}"
    is W => "W ${s["f"](s["n"])} ${s["tail"]}"
    is P => "P(${show(s["a"])},${show(s["b"])})"
val wrap = (s: S): String =>
  return match s
    is A => show(s)
    else =>
      val w = s
      "w:${show(w)}"
val a: S = { "k": "a", "label": "x", "n": 1 }
val b: S = { "k": "b", "opt": 2, "g": null, "s": "q" }
val w: S = { "k": "w", "n": 3, "f": (n: Int32): Int32 => n + 1, "tail": [1, 2] }
val p: S = { "k": "p", "a": a, "b": w }
print(wrap(a))
print(wrap(b))
print(wrap(w))
print(wrap(p))
"##;
    let expected = ["A x 1", "w:B 2 null q", "w:W 4 [1, 2]", "w:P(A x 1,W 4 [1, 2])"];
    let ir = emitted_ir(src, "poisonpk");
    assert!(ir.contains("@__sumdesc_"), "the sum must be packed for this test to mean anything");
    for poison in ["6", "8", "165"] {
        let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let ws = workspace_root();
        let src_path = ws.join(format!("target/lin_test_poison_{id}.lin"));
        let bin_path = ws.join(format!("target/lin_test_poison_{id}"));
        fs::write(&src_path, src).unwrap();
        let compile = lin_cmd()
            .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
            .current_dir(&ws)
            .output()
            .expect("failed to invoke lin binary — run `cargo build -p lin` first");
        let _ = fs::remove_file(&src_path);
        assert!(compile.status.success(), "compilation failed:\n{}", String::from_utf8_lossy(&compile.stderr));
        let out = Command::new(&bin_path).env("LIN_POISON_BYTE", poison).output().expect("run built binary");
        let _ = fs::remove_file(&bin_path);
        assert!(
            out.status.success(),
            "poison {poison}: the binary died ({:?}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        let lines: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.to_string()).collect();
        assert_eq!(lines, expected, "poison {poison}");
    }
}

/// #682: an int-literal-union field has a 4-byte slot, so a following smaller field does not overlap it and a literal-union field last in the largest variant stays inside the node.
#[test]
fn test_sum_variant_int_literal_union_field_does_not_overlap_neighbours() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
type E = { "k": "a", "lvl": 1 | 2, "ok": Boolean } | { "k": "b", "flag": Boolean, "mode": 1 | 2 } | { "k": "c" }
val show = (e: E): String =>
  return match e
    is { "k": "a", "lvl": l, "ok": o } => "a ${toString(l)} ${toString(o)}"
    is { "k": "b", "mode": l, "flag": o } => "b ${toString(l)} ${toString(o)}"
    else => "c"
val a: E = { "k": "a", "lvl": 2, "ok": true }
val b: E = { "k": "b", "flag": true, "mode": 2 }
val c: E = { "k": "a", "lvl": 1, "ok": false }
print(show(a))
print(show(b))
print(show(c))
"##;
    if let Some(output) = run_rc_insert(src, true) {
        assert_eq!(output, vec!["a 2 true", "b 2 true", "a 1 false"]);
    }
}

#[test]
fn test_anyval_sealed_array_in_sum_variant_field_reads_back_packed_without_leak() {
    // An `AnyVal` array stored in a `Cfg[]` field of a sum variant must be a packed sealed array (a
    // packed reader indexes it by element offset) and the projection must be released exactly once.
    let prog = |body: &str| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ length }} from "std/array"
type Cfg = {{ "host": String, "port": Int32 }}
type Ok = {{ "type": "success", "value": Cfg[] }}
type Bad = {{ "type": "failure", "error": String }}
type Res = Ok | Bad
val mk = (raw: AnyVal): AnyVal => raw
val check = (raw: AnyVal): Int32 => 0
val tag = (r: Res): Int32 =>
  return match r
    is Ok => 1
    is Bad => 2
val first = (r: Res): String =>
  return match r
    is Ok => "${{r["value"][0]["host"]}}:${{r["value"][1]["port"]}}:${{r["value"].length()}}"
    is Bad => r["error"]
{body}
range(0, 3).for(i =>
  val r = load([{{ "host": "h${{i}}", "port": i }}, {{ "host": "k", "port": i + 10 }}])
  val t = tag(r)
  return print("${{t}} ${{first(r)}}")
)
"#);
    let construct = prog(r#"val load = (raw: AnyVal): Res =>
  val cfg = mk(raw)
  val c = check(cfg)
  return if c == 0 then
    { "type": "success", "value": cfg }
  else
    { "type": "failure", "error": "bad" }"#);
    let projector = prog(r#"val load = (raw: AnyVal): Res =>
  val cfg = mk(raw)
  return { "type": "success", "value": cfg }"#);
    let expect = vec!["1 h0:10:2", "1 h1:11:2", "1 h2:12:2"];
    for src in [&construct, &projector] {
        if let Some(out) = run_asan_case(src, true, true) {
            assert_eq!(out, expect);
        }
    }
}

const SUB_UNION_PRELUDE: &str = r#"type Num = { "k": "num", "v": Int64 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
type Op = Neg | Add
val build = (d: Int32): Ex =>
  return if d <= 0 then { "k": "num", "v": 1 }
  else if d % 5 == 0 then { "k": "neg", "x": build(d - 1) }
  else { "k": "add", "l": build(d - 1), "r": build(d - 1) }
val evalOp = (e: Op): Int64 =>
  return match e
    is Neg => 0 - eval(e["x"])
    is Add => eval(e["l"]) + eval(e["r"])
val eval = (e: Ex): Int64 =>
  return match e
    is Num => e["v"]
    else => evalOp(e)
"#;

// #607: a recursive sub-union (`Op = Neg | Add` of `Ex = Num | Neg | Add`) is laid out as a node of
// its parent sum, so passing a value narrowed out of the parent to a parameter of the sub-union is an
// alias. It used to re-project the whole subtree on every call; the allocation count must not grow
// with the number of narrowings.
#[test]
fn test_recursive_sub_union_narrowing_does_not_convert_the_subtree() {
    let prog = |reps: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ for, range }} from "std/iter"
{SUB_UNION_PRELUDE}val t = build(10)
var total: Int64 = 0
range(0, {reps}).for(i =>
  total = total + eval(t)
)
print(total)
"#
        )
    };
    let expected = run(&prog(3));
    assert_eq!(expected.len(), 1);
    if let (Some((_, few)), Some((_, many))) = (
        leak_counts_with_leak_runtime_env(&prog(3), "subunion_alias_a", &[]),
        leak_counts_with_leak_runtime_env(&prog(30), "subunion_alias_b", &[]),
    ) {
        assert_eq!(few, many, "narrowing allocated per evaluation ({few} vs {many} total allocations)");
    }
}

// #607: every way a sub-union value is used shares the parent sum's node layout: a declared parameter,
// a `Sub | Null` parameter and return, a binding, a store into `Sub[]` and `{ String: Sub }`, `==`,
// printing, widening back to the parent, and a literal built at the sub-union type with nested
// children. Under the exact verifier and ASan with leak detection, with the allocator poisoned.
#[test]
fn test_recursive_sub_union_shares_the_parent_node_layout() {
    let src = format!(
        r##"import {{ print }} from "std/io"
import {{ for, map }} from "std/iter"
import {{ push }} from "std/array"
{SUB_UNION_PRELUDE}val opN = (o: Op | Null): Int64 =>
  return match o
    is Null => 0
    else => evalOp(o)
val pick = (e: Ex): Op | Null =>
  return match e
    is Num => null
    else => e
val widen = (o: Op): Ex => o
val t = build(7)
val lit: Op = {{ "k": "add", "l": {{ "k": "neg", "x": {{ "k": "num", "v": 3 }} }}, "r": {{ "k": "num", "v": 9 }} }}
val ops: Op[] = []
match t
  is Num => null
  else => ops.push(t)
ops.push(lit)
val m: {{ String: Op }} = {{ "lit": lit }}
val bound = pick(t)
print(eval(t))
print(opN(pick(t)))
print(opN(pick({{ "k": "num", "v": 5 }})))
print(ops.map(o => evalOp(o)))
print(evalOp(lit))
print(eval(widen(lit)))
print(m["lit"] == lit)
print(lit == ops[0])
print(lit)
print(opN(bound))
"##
    );
    let expected = run(&src);
    assert_eq!(expected.len(), 10);
    assert_eq!(expected[0], expected[1]);
    assert_eq!(expected[2], "0");
    assert_eq!(expected[4], "6");
    assert_eq!(expected[5], "6");
    assert_eq!(expected[6], "true");
    assert_eq!(expected[8], r#"{"k": "add", "l": {"k": "neg", "x": {"k": "num", "v": 3}}, "r": {"k": "num", "v": 9}}"#);
    assert_eq!(run_rc_exact(&src), expected);
    for poison in ["6", "8", "165"] {
        if let Some(out) = run_asan_case_full_env(&src, None, true, true, true, &[("LIN_POISON_BYTE", poison)]) {
            assert_eq!(out, expected, "LIN_POISON_BYTE={poison}");
        }
    }
}

#[test]
fn test_record_field_typed_as_the_sum_shares_the_sum_descriptor() {
    // A record field typed `Ast` carries the sum one level expanded (its children are the union, not `Named`),
    // while every other site spells it with `Named` children. Both build the same node layout, so they must
    // share one descriptor: with two, the record's generated drop saw a foreign descriptor on the root node and
    // handed the whole tree to the runtime's iterative walk.
    let src = r#"import { print } from "std/io"
type Num = { "kind": "num", "value": Int32 }
type Bin = { "kind": "bin", "left": Ast, "right": Ast }
type Ast = Num | Bin
type Cursor = { "node": Ast, "pos": Int32 }
val mk = (d: Int32): Ast =>
  return if d == 0 then { "kind": "num", "value": 1 } else { "kind": "bin", "left": mk(d - 1), "right": mk(d - 1) }
val ev = (e: Ast): Int32 =>
  return match e
    is Num => e["value"]
    is Bin => ev(e["left"]) + ev(e["right"])
val step = (d: Int32): Cursor => { "node": mk(d), "pos": d }
val total = (c: Cursor): Int32 => ev(c["node"]) + c["pos"]
print(total(step(4)))
"#;
    let ir = build_ir(src);
    let descs = ir
        .lines()
        .filter(|l| l.starts_with("@__sumdesc_") && !l.contains("_vf =") && l.contains(" = constant"))
        .count();
    assert_eq!(descs, 1, "one sum descriptor per layout expected:\n{}", ir.lines().filter(|l| l.starts_with("@__sumdesc_")).collect::<Vec<_>>().join("\n"));
    assert_eq!(run(src), vec!["20"]);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, vec!["20"]);
    }
}

#[test]
fn test_a_different_union_with_child_shaped_fields_is_not_canonicalised_onto_the_sum() {
    // `Bin2`'s right child is a different union (`P | Q`), not the sum itself: the sum-descriptor sharing must
    // only apply to the exact one-level expansion of a registered sum.
    let src = r#"import { print } from "std/io"
type Num = { "kind": "num", "value": Int32 }
type Bin = { "kind": "bin", "l": Ast, "r": Ast }
type Ast = Num | Bin
type P = { "kind": "p", "x": Int32 }
type Q = { "kind": "q", "y": String }
type PQ = P | Q
type Bin2 = { "kind": "bin", "l": Ast, "r": PQ }
type Mix = Num | Bin2
val mkAst = (d: Int32): Ast =>
  return if d == 0 then { "kind": "num", "value": 1 } else { "kind": "bin", "l": mkAst(d - 1), "r": mkAst(d - 1) }
val ev = (e: Ast): Int32 =>
  return match e
    is Num => e["value"]
    is Bin => ev(e["l"]) + ev(e["r"])
val showPQ = (x: PQ): String =>
  return match x
    is P => "P${x["x"]}"
    is Q => "Q${x["y"]}"
val use = (m: Mix): String =>
  return match m
    is Num => "num"
    is Bin2 => "${ev(m["l"])} ${showPQ(m["r"])}"
val a: Mix = { "kind": "bin", "l": mkAst(3), "r": { "kind": "q", "y": "hello" } }
val b: Mix = { "kind": "bin", "l": mkAst(2), "r": { "kind": "p", "x": 42 } }
print(use(a))
print(use(b))
"#;
    assert_eq!(run(src), vec!["8 Qhello", "4 P42"]);
    assert_eq!(run_rc_exact(src), vec!["8 Qhello", "4 P42"]);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, vec!["8 Qhello", "4 P42"]);
    }
}

// #709: a sum value bound by an array pattern, a recursive child bound beside a `...rest` arm, and `val { .. , ...rest } = sum`.
#[test]
fn test_sum_values_in_array_patterns_rest_arms_and_destructuring() {
    let src = r##"import { print } from "std/io"
import { keys } from "std/object"
import { length } from "std/array"
type Num = { "k": "num", "n": Int32 }
type Add = { "k": "add", "l": Expr, "r": Expr }
type Expr = Num | Add
type H = { "fs": Expr[] }
val ev = (e: Expr | Null): Int32 => match e
  is Null => 0
  is { "k": "num", "n": n } => n
  is { "k": "add", "l": { "k": "num", "n": 99 }, ...rest } => length(keys(rest))
  is { "k": "add", "l": l, "r": r } => ev(l) + ev(r)
val h: H = { "fs": [{ "k": "num", "n": 3 }] }
val f = (hh: H): Int32 => match hh
  is { "fs": [a] } => ev(a)
  else => -1
val a: Expr = { "k": "add", "l": { "k": "num", "n": 99 }, "r": { "k": "num", "n": 2 } }
val b: Expr = { "k": "add", "l": { "k": "num", "n": 1 }, "r": { "k": "num", "n": 2 } }
print(f(h))
print(ev(a))
print(ev(b))
val { "k": k, ...rest } = b
print(length(keys(rest)))
"##;
    let expected = vec!["3", "1", "3", "2"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_tuple_in_union_map_slot_roundtrips() {
    // Regression: an all-scalar tuple stored as a value in a union-typed map slot must round-trip
    // intact. The literal `[a, b, c, d]` was inferred as a homogeneous `Int64[]` (elements widened
    // to i64 at i64 stride) instead of being coerced to the union's tuple member
    // (`[UInt32,Int32,Int32,Int32]`, i32 stride). The store wrote i64-stride bytes; the read used
    // the declared tuple's i32 stride -> elements 2-3 came back as garbage. (Surfaced in the RAPTOR
    // port: `kConnections[stop][round] = [routeId, tripIndex, start, end]`.)
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

type Rec = { "name": String, "dur": Int32 }
type Tup = [UInt32, Int32, Int32, Int32]

val main = () =>
  // (a) direct assignment into a union-typed map slot (this previously failed to type-check).
  val m: { UInt8: Tup | Rec } = {}
  val a: UInt32 = 7u32
  m[1u8] = [a, 3, 486, 586]
  val v = m[1u8]
  if v is Rec then
    print("WRONG-A")
  else
    val [w, x, y, z] = v
    print("${ toString(w) } ${ toString(x) } ${ toString(y) } ${ toString(z) }")

  // (b) assignment through a nullable nested map slot (the RAPTOR shape).
  val outer: { UInt32: { UInt8: Tup | Rec } } = {}
  if outer[5u32] == null then
    outer[5u32] = {}
  outer[5u32][2u8] = [a, 9, 100, 200]
  val v2 = outer[5u32][2u8]
  if v2 is Rec then
    print("WRONG-B")
  else
    val [w2, x2, y2, z2] = v2
    print("${ toString(w2) } ${ toString(x2) } ${ toString(y2) } ${ toString(z2) }")

main()
"#);
    assert_eq!(output, vec!["7 3 486 586", "7 9 100 200"]);
}

// The type-check fix also enables MUTUAL local recursion (two inner function-vals calling
// each other) with union returns to TYPE-CHECK. (Runtime mutual local recursion is gated by a
// separate, pre-existing closure-env construction-order limitation that also affects non-union
// mutual local recursion; this test asserts only the type-check.)
#[test]
fn test_mutual_local_recursive_union_fn_typechecks() {
    let (ok, out) = check_source(r#"type T = { "x": Int32 }
val outer = (n: Int32): T | Null =>
  val isEven = (k: Int32): T | Null => if k == 0 then { "x": 1 } else isOdd(k - 1)
  val isOdd = (k: Int32): T | Null => if k == 0 then null else isEven(k - 1)
  return isEven(n)
val r = outer(10)
"#);
    assert!(ok, "mutual local recursion with union returns should type-check:\n{}", out);
}

// Follow-up: a self-tail-recursive function with a UNION return that passes a FRESHLY-
// CREATED record as a NullableRecord accumulator arg. The fresh `{ "x": n }` literal is typed
// UNSEALED by the checker; the param slot's repr is NullableRecord (a raw packed-struct pointer).
// Before the fix the unresolved-`Named` union param (`T | Null` on a TOP-LEVEL directly-called fn)
// caused the Coerce to box the object as TAG_MAP, while the slot's RC release used `lin_sealed_release`
// — a representation mismatch that freed the box once too often: garbage at shallow depth (`got 33`)
// and a SEGFAULT deep. Assert the exact FIELD VALUE (not just `is T`, which a corrupt box can still
// satisfy) AND survival of a deep TCO run (no stack overflow / no UAF / no per-iteration leak).
#[test]
fn test_tco_fresh_record_nullable_union_arg_value_and_deep() {
    // Shallow: the last accumulator built is `{ "x": 1 }` at n == 1 — the field must read back as 1.
    let shallow = run(r#"import { print } from "std/io"
type T = { "x": Int32 }
val go = (n: Int32, acc: T | Null): T | Null =>
  return if n <= 0 then acc else go(n - 1, { "x": n })
val r = go(10, null)
print(if r == null then "null" else "got ${ r["x"] }")
"#);
    assert_eq!(shallow, vec!["got 1"]);

    // Deep: 3,000,000 iterations must TCO (no stack overflow) and still produce the right value.
    let deep = run(r#"import { print } from "std/io"
type T = { "x": Int32 }
val go = (n: Int32, acc: T | Null): T | Null =>
  return if n <= 0 then acc else go(n - 1, { "x": n })
val r = go(3000000, null)
print(if r == null then "null" else "got ${ r["x"] }")
"#);
    assert_eq!(deep, vec!["got 1"]);
}

// Regression (dynamic-arith union result released): a `Binary` op whose RESULT type is a union
// (`AnyVal`) — the dynamic `lin_tagged_arith` path, or bitwise-on-union — produces a FRESHLY boxed
// `TaggedVal*` (+1). `rc_insert` defines it owned so scope exit (or a move) reclaims it; previously its consumers (a cell store, a return) each `CloneBox`'d a
// fresh +1 and the original arith-result box was orphaned (the residual after the operand-box
// leak-#4b fix — `acc = acc + x` with an `AnyVal` `acc` leaked one box/iteration). The accumulator
// must still compute correctly; an over-eager free would corrupt or crash it.
#[test]
fn test_dynamic_arith_union_result_released_and_correct() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for } from "std/iter"

val sumDyn = (): AnyVal =>
  var acc: AnyVal = 0
  range(0, 50).for(stop => acc = acc + stop)
  return acc

var total: AnyVal = 0
range(0, 20).for(i => total = total + sumDyn())
print(toString(total))
"#);
    // sumDyn() = 0+1+..+49 = 1225; summed 20 times = 24500.
    assert_eq!(output, vec!["24500"]);
}

#[test]
fn test_scalar_error_union_error_branch_not_narrowed() {
    // The COMPLEMENT of the narrowing: in the `then` (Error) branch of `is Error` the binding is
    // NOT refined to the scalar — it stays `Int64 | Error` — so passing it where an `Int64` is
    // expected is a type error. Guards against the narrowing leaking into the wrong branch.
    let err = run_expect_err(r#"import { print } from "std/io"
val mk = (n: Int64): Int64 | Error => if n < 0 then { "type": "error", "message": "neg" } else n
val use = (n: Int64): Int64 => n
val r = mk(5)
val out = if r is Error then use(r) else 0
print(toString(out))
"#);
    assert!(
        err.contains("expected Int64") || err.contains("Argument 1 has type"),
        "expected a narrowing type error in the Error branch, got:\n{err}"
    );
}

#[test]
fn test_crossmod_recursive_union_type_does_not_hang() {
    // Regression: importing a recursive named union type from another module used to hang the
    // type-checker in an infinite compatibility loop. The root cause was that the export-collection
    // pass re-resolved type bodies with a fresh `visiting` set, causing `Named("Ast")` references
    // inside `BinOp` to be expanded one level deeper than the same-file representation. That
    // structural mismatch prevented the fast-path equality check in `is_compatible_env`, triggering
    // exponential recursion (2^depth paths × many checks). The fix: expand already-resolved env
    // bodies with the type name pre-seeded in `visiting`, keeping cross-module bodies structurally
    // identical to same-file bodies.
    let dir = std::env::temp_dir().join(format!("lin_crossmod_rectype_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(
        dir.join("ast.lin"),
        "export type Num = { \"kind\": \"num\", \"value\": Int32 }\n\
         export type BinOp = { \"kind\": \"binop\", \"op\": String, \"left\": Ast, \"right\": Ast }\n\
         export type Ast = Num | BinOp\n",
    )
    .unwrap();
    let main = format!(
        r#"import {{ print }} from "std/io"
import {{ Ast }} from "{dir}/ast"

val ev = (node: Ast): Int32 =>
  return if node["kind"] == "num" then node["value"] ?? 0
  else
    val left: Ast = node["left"] ?? {{ "kind": "num", "value": 0 }}
    val right: Ast = node["right"] ?? {{ "kind": "num", "value": 0 }}
    ev(left) + ev(right)

val lit: Ast = {{ "kind": "num", "value": 42 }}
print(ev(lit))
"#,
        dir = dir.to_str().unwrap()
    );
    // Must type-check quickly (the old code hung indefinitely); we only care that check succeeds.
    let main_path = dir.join("main.lin");
    std::fs::write(&main_path, &main).unwrap();
    let out = lin_cmd()
        .args(["check", main_path.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        out.status.success(),
        "cross-module recursive type should type-check cleanly: {combined}"
    );
}

#[test]
fn test_cross_module_flat_union_return_call_signature_matches() {
    // Regression (codegen): a function returning a scalar-nullable union (`T | Null`) uses the flat
    // `{ i1, i64 }` return ABI (VA.1 CPR). When such a function is CALLED across a module boundary
    // and the caller's module compiles BEFORE the callee's definition (e.g. inside an import cycle),
    // the call site forward-declares the callee. That forward declaration must use the SAME flat
    // `{ i1, i64 }` signature as the definition — otherwise it declared the callee `ptr`-returning,
    // the definition reused the decl via `get_function`, and emitted a `{ i1, i64 }` body, tripping
    // LLVM's verifier: "Function return type does not match operand type of return inst". Surfaced by
    // the manually-typed RAPTOR scan-results ↔ raptor-algorithm cycle (`bestArrival: Time | Null`).
    // Three modules with a `defs ↔ algo` cycle. `defs` DEFINES the flat-union-return `lookup`;
    // `algo` CALLS it; `defs` imports a type from `algo` (closing the cycle). `main` imports `defs`
    // FIRST, so the post-order-DFS compile order registers the CALLER (`algo`) before the DEFINER
    // (`defs`) — the order that makes `algo`'s call site forward-declare `lookup` before `defs`
    // emits its body. This mirrors RAPTOR's scan-results ↔ raptor-algorithm cycle.
    let dir = std::env::temp_dir().join(format!("lin_fu_cycle_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("defs.lin"),
        "import { Ctx } from \"algo\"\n\
         export type M = { String: Int32 }\n\
         export val lookup = (m: M, k: String): Int32 | Null => m[k]\n").unwrap();
    std::fs::write(dir.join("algo.lin"),
        "import { lookup, M } from \"defs\"\n\
         export type Ctx = { \"m\": M }\n\
         export val best = (c: Ctx, k: String): Int32 | Null => lookup(c[\"m\"], k)\n").unwrap();
    std::fs::write(dir.join("main.lin"),
        "import { print } from \"std/io\"\n\
         import { toString } from \"std/string\"\n\
         import { M } from \"defs\"\n\
         import { best, Ctx } from \"algo\"\n\
         var m: M = {  }\n\
         m[\"x\"] = 42\n\
         val c: Ctx = { \"m\": m }\n\
         print(toString(best(c, \"x\")))\n\
         print(toString(best(c, \"missing\")))\n").unwrap();

    let bin_path = dir.join("main.out");
    let compile = lin_cmd()
        .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let combined = format!("{}{}",
        String::from_utf8_lossy(&compile.stderr), String::from_utf8_lossy(&compile.stdout));
    assert!(compile.status.success(),
        "expected the cross-module flat-union return to compile, got: {combined}");

    let run_out = Command::new(&bin_path).output().expect("failed to run compiled binary");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(run_out.status.success(),
        "expected clean run, got stderr: {}", String::from_utf8_lossy(&run_out.stderr));
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["42", "null"], "present key → 42, missing key → null");
}

#[test]
fn test_union_if_null_nested_dedups_to_single_null() {
    // `if … then null else (if … then v else null)` unions a literal Null with a nested
    // union that also ends in Null. `flatten_union` must drop the NON-adjacent duplicate
    // Null (it uses order-preserving set-insert, not consecutive `Vec::dedup`), so the
    // missing-arm diagnostic reads "not covered: Null", never the malformed "Null | Null".
    let err = run_expect_err(r#"import { print } from "std/io"
import { toString } from "std/string"

val a = true
val b = false
val x = if a then null else (if b then 5 else null)
val y = match x
  is Int32 => x
print(toString(y))
"#);
    assert!(err.contains("not covered: Null") && !err.contains("Null | Null"), "got: {}", err);
}

#[test]
fn test_narrowing_a_non_sum_anyval_to_a_sum_reports_a_type_error() {
    // #410: projecting an AnyVal whose discriminant matches no variant used to read the last
    // variant's fields out of a foreign map and recurse until the stack overflowed (segfault).
    // The original reproduction: the AnyVal is the Error reply of a request to a closed worker
    // (typed `AnyVal` handler since ADR-040).
    let err = run_expect_err(r#"import { worker, request, close } from "std/async"

type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Ex = Num | Neg
val t: Ex = { "k": "num", "v": 3 }
val w = worker((m: AnyVal): AnyVal => m, () => null)
close(w)
val r: AnyVal = request(w, t)
val e: Ex = r
"#);
    assert!(err.contains("matched none of the expected variants"), "unexpected error: {err}");
    // The same projection from an AnyVal built directly.
    let err2 = run_expect_err(r#"import { print } from "std/io"

type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Ex = Num | Neg
val j: AnyVal = { "k": "bogus", "v": 1 }
val e: Ex = j
print("unreachable")
"#);
    assert!(err2.contains("matched none of the expected variants"), "unexpected error: {err2}");
}

#[test]
fn test_narrowing_anyval_to_a_sum_range_checks_integer_payloads() {
    // #429: an integer payload that does not fit the field's width is rejected, not silently truncated
    // (5000000000 -> 705032704 for Int32, -1 -> 255 for UInt8). In-range values, including the
    // boundaries, still narrow.
    let hdr = r#"import { print } from "std/io"
import { toString } from "std/string"

type Small = { "k": "small", "v": Int32 }
type Byte = { "k": "byte", "b": UInt8 }
type Wide = { "k": "wide", "w": Int64 }
type Item = Small | Byte | Wide
val show = (i: Item): Int64 => match i
  is Small => i["v"]
  is Byte => i["b"]
  is Wide => i["w"]
"#;
    let too_big = run_expect_err(&format!("{hdr}val j: AnyVal = {{ \"k\": \"small\", \"v\": 5000000000 }}\nval e: Item = j\nprint(\"unreachable\")\n"));
    assert!(too_big.contains("integer at $.v is out of range"), "unexpected error: {too_big}");
    let negative_unsigned = run_expect_err(&format!("{hdr}val j: AnyVal = {{ \"k\": \"byte\", \"b\": -1 }}\nval e: Item = j\nprint(\"unreachable\")\n"));
    assert!(negative_unsigned.contains("integer at $.b is out of range"), "unexpected error: {negative_unsigned}");
    let too_big_unsigned = run_expect_err(&format!("{hdr}val j: AnyVal = {{ \"k\": \"byte\", \"b\": 256 }}\nval e: Item = j\nprint(\"unreachable\")\n"));
    assert!(too_big_unsigned.contains("integer at $.b is out of range"), "unexpected error: {too_big_unsigned}");
    let ok = run(&format!(
        "{hdr}val a: AnyVal = {{ \"k\": \"small\", \"v\": 2147483647 }}\nval b: AnyVal = {{ \"k\": \"small\", \"v\": -2147483648 }}\nval c: AnyVal = {{ \"k\": \"byte\", \"b\": 255 }}\nval d: AnyVal = {{ \"k\": \"wide\", \"w\": 5000000000 }}\nval ia: Item = a\nval ib: Item = b\nval ic: Item = c\nval id: Item = d\nprint(toString(show(ia)))\nprint(toString(show(ib)))\nprint(toString(show(ic)))\nprint(toString(show(id)))\n"
    ));
    assert_eq!(ok, vec!["2147483647", "-2147483648", "255", "5000000000"]);
}

#[test]
fn test_narrowing_anyval_to_a_sum_checks_integer_literal_fields() {
    // #440: an integer-literal field accepts only that value (it used to accept any integer).
    let hdr = r#"import { print } from "std/io"
import { toString } from "std/string"

type A = { "k": "a", "n": Int32 }
type B = { "k": "b", "ver": 1 }
type Item = A | B
val show = (i: Item): String => match i
  is A => toString(i["n"])
  is B => toString(i["ver"])
"#;
    let lit = run_expect_err(&format!("{hdr}val j: AnyVal = {{ \"k\": \"b\", \"ver\": 2 }}\nval e: Item = j\nprint(\"unreachable\")\n"));
    assert!(lit.contains("expected 1 at $.ver"), "unexpected error: {lit}");
    let ok = run(&format!(
        "{hdr}val a: AnyVal = {{ \"k\": \"a\", \"n\": -2147483648 }}\nval d: AnyVal = {{ \"k\": \"b\", \"ver\": 1 }}\nval ia: Item = a\nval id: Item = d\nprint(show(ia))\nprint(show(id))\n"
    ));
    assert_eq!(ok, vec!["-2147483648", "1"]);
}

#[test]
fn test_narrowing_anyval_to_a_sum_range_check_slow_and_inline_paths_agree() {
    // #440: the tag decides the common cases inline (TAG_INT32 / TAG_INT64 payload bounds); a UInt64
    // source takes the runtime slow path. Both must give the same answer.
    let hdr = r#"import { print } from "std/io"
import { toString } from "std/string"

type S16 = { "k": "s16", "v": Int16 }
type U8 = { "k": "u8", "v": UInt8 }
type W = { "k": "w", "v": Int64 }
type L = { "k": "l", "v": -3 }
type T = { "k": "t", "s": String }
type Item = S16 | U8 | W | L | T
val show = (i: Item): Int64 => match i
  is S16 => i["v"]
  is U8 => i["v"]
  is W => i["v"]
  is L => i["v"]
  is T => 0
"#;
    let narrow = |body: &str| format!("{hdr}{body}\nval e: Item = j\nprint(\"unreachable\")\n");
    // UInt32 source (boxed as TAG_INT64) into an Int16 field: inline bounds compare rejects it.
    let u32_into_i16 = run_expect_err(&narrow("val u: UInt32 = 70000\nval j: AnyVal = { \"k\": \"s16\", \"v\": u }"));
    assert!(u32_into_i16.contains("integer at $.v is out of range"), "{u32_into_i16}");
    // Narrow signed source (Int8 -1, boxed TAG_INT32) into an unsigned field.
    let i8_into_u8 = run_expect_err(&narrow("val n: Int8 = -1\nval j: AnyVal = { \"k\": \"u8\", \"v\": n }"));
    assert!(i8_into_u8.contains("integer at $.v is out of range"), "{i8_into_u8}");
    // UInt64 above i64::MAX (TAG_UINT64: runtime slow path) into Int64.
    let u64_into_i64 = run_expect_err(&narrow("val u: UInt64 = 18446744073709551615\nval j: AnyVal = { \"k\": \"w\", \"v\": u }"));
    assert!(u64_into_i64.contains("integer at $.v is out of range"), "{u64_into_i64}");
    // Negative integer literal field: inline compare rejects a different value.
    let lit_bad = run_expect_err(&narrow("val j: AnyVal = { \"k\": \"l\", \"v\": 3 }"));
    assert!(lit_bad.contains("expected -3 at $.v"), "{lit_bad}");
    let ok = run(&format!(
        "{hdr}val u32: UInt32 = 32767\nval i8: Int8 = 127\nval u64: UInt64 = 5\nval a: AnyVal = {{ \"k\": \"s16\", \"v\": u32 }}\nval b: AnyVal = {{ \"k\": \"u8\", \"v\": i8 }}\nval c: AnyVal = {{ \"k\": \"w\", \"v\": u64 }}\nval d: AnyVal = {{ \"k\": \"l\", \"v\": -3 }}\nval f: AnyVal = {{ \"k\": \"t\", \"s\": \"yes\" }}\nval ia: Item = a\nval ib: Item = b\nval ic: Item = c\nval id: Item = d\nval iff: Item = f\nprint(toString(show(ia)))\nprint(toString(show(ib)))\nprint(toString(show(ic)))\nprint(toString(show(id)))\nprint(toString(show(iff)))\n"
    ));
    assert_eq!(ok, vec!["32767", "127", "5", "-3", "0"]);
}

#[test]
fn test_narrowing_anyval_to_a_sum_checks_payload_and_children() {
    // #412: scalar payload fields are tag-checked, a missing required child is reported by name
    // (not blamed on the discriminant), and there is no fake `0:0` location.
    let hdr = r#"import { print } from "std/io"

type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Ex = Num | Neg
"#;
    let wrong_type = run_expect_err(&format!("{hdr}val j: AnyVal = {{ \"k\": \"num\", \"v\": \"hello\" }}\nval e: Ex = j\nprint(\"unreachable\")\n"));
    assert!(wrong_type.contains("expected an integer at $.v"), "unexpected error: {wrong_type}");
    assert!(!wrong_type.contains("0:0"), "fake location leaked: {wrong_type}");
    let missing_scalar = run_expect_err(&format!("{hdr}val j: AnyVal = {{ \"k\": \"num\" }}\nval e: Ex = j\nprint(\"unreachable\")\n"));
    assert!(missing_scalar.contains("missing required field \"v\" at $"), "unexpected error: {missing_scalar}");
    let missing_child = run_expect_err(&format!("{hdr}val j: AnyVal = {{ \"k\": \"neg\" }}\nval e: Ex = j\nprint(\"unreachable\")\n"));
    assert!(missing_child.contains("missing required field \"x\" at $"), "unexpected error: {missing_child}");
    let bad_nested = run_expect_err(&format!("{hdr}val j: AnyVal = {{ \"k\": \"neg\", \"x\": {{ \"k\": \"num\", \"v\": true }} }}\nval e: Ex = j\nprint(\"unreachable\")\n"));
    assert!(bad_nested.contains("expected an integer at $.x.v"), "unexpected error: {bad_nested}");
}

#[test]
fn test_sum_node_of_a_different_sum_type_is_not_reused_on_narrowing() {
    // #412: a kept-packed node of another sum type must not be reinterpreted as the target type.
    let err = run_expect_err(r#"import { print } from "std/io"

type A = { "k": "a", "n": Int32 }
type B = { "k": "b", "s": String }
type SumAB = A | B
type C = { "k": "c", "n": Int32 }
type D = { "k": "d", "n": Int32, "m": Int32 }
type SumCD = C | D
type Box = { "v": SumAB }
val b: Box = { "v": { "k": "a", "n": 7 } }
val j: AnyVal = b
val x: SumCD = j["v"]
print("unreachable")
"#);
    assert!(err.contains("matched none of the expected variants"), "unexpected error: {err}");
}

// Regression: compound index-set `outer["key"][int_key] = value` where the outer read produces a
// `{ K: V } | Null` union type — codegen must route the integer key to the LinMap path
// (`lin_map_set_int`), NOT the array path (`lin_array_set`). Likewise the read-back
// `outer["key"][int_key]` must call `lin_map_get_int`, and the IR ownership convention for that
// result must be `Borrow` (interior slot pointer) to avoid a scope-exit double-free.
// Also covers the NKIND fix: narrow-integer sealed-record fields (UInt16/UInt32) use native-width
// NKIND codes so `materialize_named_payload_to_map` reads the correct byte widths — the bug that
// previously caused a misaligned pointer panic in `toBe` deep-equality on a sealed record held in
// a `[Int32,Int32] | Rec` union map slot.
#[test]
fn test_sealed_union_map_int_key_compound_index() {
    // Basic compound write-then-read through a nested typed Map with UInt8 key.
    let basic = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type Inner = { UInt8: String }
type Outer = { String: Inner }
var o: Outer = {}
o["B"] = {}
val k: UInt8 = 1
o["B"][k] = "hello"
val v = o["B"][k]
print(toString(v))
"#);
    assert_eq!(basic, vec!["hello"]);

    // Sealed record with narrow-integer fields (UInt16, UInt32) stored into a union-typed
    // map slot `{ UInt8: [Int32,Int32] | Rec }`. `toBe` materializes both sides and compares
    // all five fields. Previously crashed with misaligned pointer (NKIND bug) and then returned
    // null for the actual (compound int-key map routing bug).
    let sealed = run(r#"import { expect, toBe, test, suite, run } from "std/test"
type Rec = { "origin": String, "destination": String, "duration": UInt16, "startTime": UInt32, "endTime": UInt32 }
type Inner = { UInt8: [Int32, Int32] | Rec }
type Outer = { String: Inner }
val s = suite("s", [ test("sealed union map", () =>
  val o: Outer = {}
  val rec: Rec = { "origin": "A", "destination": "B", "duration": 120, "startTime": 0, "endTime": 86400 }
  o["B"] = o["B"] ?? {}
  val k: UInt8 = 1
  o["B"][k] = rec
  return [ expect(o["B"][k]).toBe(rec) ]
) ])
run(s)
"#);
    assert!(sealed.last().map(|s| s.as_str()) == Some("1 passed"),
        "expected '1 passed', got {:?}", sealed);
}

#[test]
fn test_for_element_box_tagged_array_churn_correct() {
    // Regression for the for-element box reclaim on a TAGGED array (heap-inner String elements).
    // Here the per-iteration element box wraps a refcounted String; reclaiming only the box SHELL
    // (never the inner) must NOT corrupt the source array — the strings stay owned by `xs` and are
    // read again on every pass. Also covers a callback that PASSES the element to another function
    // (`contains`), proving the shared inner is intact. 20000 passes over the 3-element array; a
    // wrong inner release would free a live string and abort/corrupt the count.
    let out = run(r#"import { for, range } from "std/iter"
import { contains } from "std/string"
import { print } from "std/io"
import { toString } from "std/string"

val xs = ["alpha", "beta", "gamma"]
var total = 0
range(0, 20000).for(j => xs.for(s => if contains(s, "a") then total = total + 1 else total = total))
print(toString(total))
"#);
    // "alpha", "beta", "gamma" all contain "a" → 3 per pass * 20000 = 60000.
    assert_eq!(out, vec!["60000"]);
}

#[test]
fn test_is_union_alias_of_records_structural_check() {
    // Soundness regression: when a named type alias resolves to a Union whose members include
    // non-empty Object types, `is <Alias>` must use structural field-type validation (MatchesSchema)
    // per member, not a bare tag check. The bare-tag path (master) made every record match every
    // Object member of the union, so:
    //   - `squareVal is Shape` → true (correct, it is a Shape)
    //   - an unrelated record `is Shape` → true (WRONG — bare tag == any record)
    //   - `intVal is CircleOrInt32` → true (WRONG — bare tag matches record member even for Int)
    //
    // Cases exercised:
    //   1. `is <UnionAlias>` (pattern = union-alias name): a value that IS a member matches; an
    //      unrelated record does NOT match; a scalar does not match the record alias.
    //   2. match arm dispatch with individual record arms (A|B union scrutinee): correct arm fires.
    //   3. Narrowed field-read after a successful `is` check is sound.
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"

type Circle = { "kind": String, "radius": Int32 }
type Square = { "kind": String, "side": Int32 }
type Rect = { "w": Int32, "h": Int32 }
type Shape = Circle | Square
type CircleOrInt32 = Circle | Int32

// `is Shape` (union alias as pattern): Circle matches, Square matches,
// but an unrelated record (Rect, no "kind"/"radius"/"side") must NOT match.
val c: AnyVal = { "kind": "circle", "radius": 5 }
val s: AnyVal = { "kind": "square", "side": 10 }
val r: AnyVal = { "w": 3, "h": 4 }
print(if c is Shape then "c-is-shape" else "WRONG-c-not-shape")
print(if s is Shape then "s-is-shape" else "WRONG-s-not-shape")
print(if r is Shape then "WRONG-r-is-shape" else "r-not-shape")

// match arm dispatch on an A|B union: correct arm fires for each record member
val circleVal: Shape = { "kind": "circle", "radius": 5 }
val squareVal: Shape = { "kind": "square", "side": 10 }
val describeShape = (v: Shape): Null =>
  match v
    is Circle => print("circle:r=${toString(v["radius"])}")
    is Square => print("square:side=${toString(v["side"])}")
describeShape(circleVal)
describeShape(squareVal)

// A|Int32: scalar does not match the record alias
val intVal: CircleOrInt32 = 42
val recVal: CircleOrInt32 = { "kind": "circle", "radius": 7 }
print(if intVal is Circle then "WRONG-int-matched-circle" else "int-not-circle")
print(if recVal is Circle then "circle-matched" else "WRONG-circle-not-matched")

// narrowed field read after is must be sound
val narrow = (v: CircleOrInt32): Null =>
  if v is Circle then print("narrowed-radius=${toString(v["radius"])}") else print("not-circle")
narrow(recVal)
narrow(intVal)
"#);
    assert_eq!(
        out,
        vec![
            "c-is-shape", "s-is-shape", "r-not-shape", // union-alias is check
            "circle:r=5", "square:side=10",             // match arm dispatch
            "int-not-circle", "circle-matched",         // A|Int32 discrimination
            "narrowed-radius=7", "not-circle",          // narrowed field read
        ]
    );
}

#[test]
fn test_foreign_decl_scalar_union_return_is_callable() {
    // Regression: a function TYPE with a union return (`(A) => B | C`) parsed the return with
    // single-leaf precedence, so `(AnyVal) => Int64 | Error` became `((AnyVal) => Int64) | Error` —
    // a non-callable union. The foreign val was then typed as that union and any call failed with
    // "Cannot call non-function type (?T) => Int64 | { ... }". `=>` is the lowest-precedence type
    // operator, so the return must bind the whole union. This blocked `std/bignum`/`std/decimal`
    // whose `lin_*_to_int64` intrinsics are declared `(BigInt) => Int64 | Error`.
    //
    // Trigger confirmed: ANY function-type union return, scalar arm (`Int64 | Error`,
    // `Int64 | Null`, `Float64 | Error`) or otherwise, in a `foreign` decl OR a normal `type`
    // alias / function annotation. Foreign scalar-union was simply the only place it surfaced,
    // since other stdlib intrinsics return `AnyVal` (no union) and wrap to `T | Error` in Lin.
    let (ok, output) = check_source(
        r#"import foreign "lin-runtime"
  val lin_demo_to_int: (AnyVal) => Int64 | Error

export val toIntDemo = (x: AnyVal): Int64 | Error => lin_demo_to_int(x)

val r = toIntDemo(5)
val out = match (r)
  is Error => 0
  else => r + 1
"#,
    );
    assert!(
        ok,
        "expected a foreign decl with a scalar-union return `(AnyVal) => Int64 | Error` to type-check \
         and be callable (result narrowing under `is Error`), got:\n{}",
        output
    );

    // Other union-return shapes must also check (scalar | Null, float | Error, multi-arm, and a
    // non-foreign `type` alias — same parse site).
    for src in [
        "import foreign \"lin-runtime\"\n  val f: (AnyVal) => Int64 | Null\nexport val g = (x: AnyVal): Int64 | Null => f(x)\n",
        "import foreign \"lin-runtime\"\n  val f: (AnyVal) => Float64 | Error\nexport val g = (x: AnyVal): Float64 | Error => f(x)\n",
        "import foreign \"lin-runtime\"\n  val f: (AnyVal) => Int64 | Null | Error\nexport val g = (x: AnyVal): Int64 | Null | Error => f(x)\n",
        "type Fn = (AnyVal) => Int64 | Error\nexport val g = (f: Fn, x: AnyVal): Int64 | Error => f(x)\n",
    ] {
        let (ok, output) = check_source(src);
        assert!(ok, "expected union-return decl to type-check:\n{}\n---\n{}", src, output);
    }

    // Regression guard: a plain (non-union) scalar foreign return must still check.
    let (ok, output) = check_source(
        "import foreign \"lin-runtime\"\n  val f: (AnyVal) => Int64\nexport val g = (x: AnyVal): Int64 => f(x)\n",
    );
    assert!(ok, "plain scalar foreign return regressed:\n{}", output);
}

// -------------------------------------------------------------------------
// Closed-concrete-union discrimination fast path (perf/union-discrimination)
//
// `is V` over a closed concrete union no longer recursively re-validates V's
// fields (`lin_matches_schema`); when V is distinguished from its siblings by a
// StrLit discriminant field it lowers to a cheap `scrut[key] == "lit"` test. The
// optimisation MUST be behaviour-preserving and MUST NOT weaken the `:AnyVal`
// (untrusted-shape) case, which still needs full recursive validation.
// -------------------------------------------------------------------------

#[test]
fn test_union_discrim_forms() {
    // Consolidated union-discrimination behaviours (6 former one-build tests → one program; each
    // case keeps uniquely-named types/functions and its assertions in order).
    let out = run(r#"
import { print } from "std/io"

// strlit_closed_concrete: closed concrete union discriminated by a StrLit field VALUE; both arms
// select the correct variant and the narrowed binding reads the right field.
type COk = { "type": "ok", "value": Int32 }
type CErr = { "type": "err", "msg": String }
type CRes = COk | CErr
val describeC = (r: CRes): String =>
  return match r
    is COk => "ok=${r["value"]}"
    is CErr => "err=${r["msg"]}"
val ca: CRes = { "type": "ok", "value": 42 }
val cb: CRes = { "type": "err", "msg": "boom" }
print(describeC(ca))
print(describeC(cb))

// strlit_three_variants: each `is` arm distinguished from BOTH siblings by its StrLit discriminant.
type TA = { "tag": "a", "x": Int32 }
type TB = { "tag": "b", "y": String }
type TC = { "tag": "c", "z": Boolean }
type ABC = TA | TB | TC
val f3 = (v: ABC): String =>
  return match v
    is TA => "A:${v["x"]}"
    is TB => "B:${v["y"]}"
    is TC => "C:${v["z"]}"
val t3a: ABC = { "tag": "a", "x": 7 }
val t3b: ABC = { "tag": "b", "y": "hi" }
val t3c: ABC = { "tag": "c", "z": true }
print(f3(t3a))
print(f3(t3b))
print(f3(t3c))

// presence_only_falls_back_but_correct: variants disjoint ONLY by field PRESENCE (unsound under
// width-subtyping) FALL BACK to the full recursive MatchesSchema — must still match correctly.
type Num = { "kind": String, "value": Int32 }
type BinOp = { "kind": String, "op": String, "left": Int32, "right": Int32 }
type Ast = Num | BinOp
val evalAst = (n: Ast): Int32 =>
  return match n
    is Num => n["value"]
    is BinOp => n["left"] + n["right"]
val pa: Ast = { "kind": "num", "value": 5 }
val pb: Ast = { "kind": "binop", "op": "+", "left": 3, "right": 4 }
print("${evalAst(pa)}")
print("${evalAst(pb)}")

// json_scrutinee_full_validation: a :AnyVal scrutinee keeps full recursive validation — extra-field
// values match, but a right-discriminant/WRONG-field-type value must NOT match (recursive
// MatchesSchema catches it; the fast path is not used here).
type JOk = { "type": "ok", "value": Int32 }
type JErr = { "type": "err", "msg": String }
val classify = (r: AnyVal): String =>
  return match r
    is JOk => "ok"
    is JErr => "err"
    else => "neither"
print(classify({ "type": "ok", "value": 42 }))
print(classify({ "type": "ok", "value": 42, "extra": 1 }))
print(classify({ "type": "ok", "value": "wrong" }))
print(classify({ "type": "ok" }))
print(classify({ "random": 1 }))
print(classify({ "type": "err", "msg": "boom" }))

// standalone_is_expr: the fast path also applies to a standalone `is` boolean expression.
type SOk = { "type": "ok", "value": Int32 }
type SErr = { "type": "err", "msg": String }
type SRes = SOk | SErr
val label = (r: SRes): String => if r is SOk then "yes" else "no"
val sa: SRes = { "type": "ok", "value": 1 }
val sb: SRes = { "type": "err", "msg": "x" }
print(label(sa))
print(label(sb))

// nullable_union: a closed concrete union WITH a Null member — Null is stripped for the
// discriminator analysis, the object variants still discriminate by StrLit.
type MOk = { "type": "ok", "value": Int32 }
type MErr = { "type": "err", "msg": String }
type MaybeRes = MOk | MErr | Null
val describeM = (r: MaybeRes): String =>
  return match r
    is MOk => "ok=${r["value"]}"
    is MErr => "err"
    else => "null"
val ma: MaybeRes = { "type": "ok", "value": 9 }
print(describeM(ma))
print(describeM(null))
"#);
    assert_eq!(
        out,
        vec![
            "ok=42", "err=boom",                          // strlit_closed_concrete
            "A:7", "B:hi", "C:true",                      // strlit_three_variants
            "5", "7",                                     // presence_only
            "ok", "ok", "neither", "neither", "neither", "err", // json_scrutinee
            "yes", "no",                                  // standalone_is_expr
            "ok=9", "null",                               // nullable_union
        ]
    );
}

#[test]
fn test_sealed_tail_recursive_self_call_record_literal_arg() {
    // REGRESSION (found adding the `records` cross-language benchmark): a TAIL-recursive function
    // taking a sealed-record param and passing a fresh record LITERAL as the self-call argument.
    // The outer binding's function type resolves the param to the sealed `Object`, but inside the
    // body the self-reference carries the unexpanded `Named` alias — so at the recursive tail call
    // `func.ty()` reports `Named(_)` while the callee reads the param as a sealed struct. The arg
    // literal was being boxed as AnyVal (the `Named`-is-union-ish path), which the TCO loop header
    // then misread at constant struct offsets → heap corruption / segfault past ~a few thousand
    // iterations. The fix constructs/projects the literal into the sealed layout at the boundary.
    // A small N here exercises the path; the benchmark runs 50M iterations under ASan in CI.
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
type State = { "a": Int64, "b": Int64, "c": Int64 }
val step = (i: Int64, s: State): State =>
  return if i == 0i64 then
    s
  else
    step(i - 1i64, { "a": s["a"] + 1i64, "b": s["b"] + s["a"], "c": s["c"] + 2i64 })
val init: State = { "a": 1i64, "b": 0i64, "c": 0i64 }
val final = step(10000i64, init)
print("${toString(final["a"] + final["b"] + final["c"])}")
"#);
    // a: 1 + 10000 = 10001; b: sum of a over iters; c: 2*10000 = 20000. The exact total is not the
    // point — the point is it RUNS (no segfault) and is deterministic.
    assert_eq!(out, vec!["50035001"]);
}

#[test]
fn test_tail_recursive_if_json_branch_vs_concrete_branch_not_mistyped() {
    // A tail-recursive function whose body is an `if`/`else` where ONE terminal branch returns a
    // freshly-built `AnyVal` value (an error OBJECT) and the OTHER returns the owned ARRAY param.
    // The checker's `infer_if` merge collapsed `AnyVal | String[][]` onto the CONCRETE branch
    // (`String[][]`) because `AnyVal` (the dynamic top `TypeVar(u32::MAX)`) is `types_compatible`
    // with everything — so the if-expression was mistyped as `String[][]`. lin-ir then boxed BOTH
    // branches with the concrete array representation (`lin_box_array`), mis-tagging the AnyVal error
    // object as an array; reading the result (here, string-interpolating it) dereferenced the
    // object as an array header → null-deref/corruption. Fix: when exactly one branch is the
    // dynamic `AnyVal` top type, the merged type IS `AnyVal` (it subsumes the concrete branch), so each
    // branch boxes into its own correct representation and the merge is a uniform AnyVal box.
    //
    // Asserts BOTH terminal paths: state==0 returns the array unchanged; state==1 returns the
    // error object. ASan (ci.yml `asan` leg over this exact shape) is the leak/double-free guard;
    // this pins the OBSERVABLE result — the correct value comes back from BOTH branches.
    let out = run(r#"
import { print } from "std/io"

val mkErr = (msg: String): AnyVal => { "type": "error", "message": msg }

val step = (rows: String[][], i: Int64, n: Int64, state: Int64): AnyVal =>
  return if i >= n then
    if state == 1 then mkErr("unterminated") else rows
  else
    step(rows, i + 1, n, state)

val ok = step([["a"]], 0, 1, 0)
val err = step([["a"]], 0, 1, 1)
print("${ok}")
print("${err}")
"#);
    // state==0: the owned `rows` param threads through and is returned as the array.
    // state==1: the fresh error object is returned (correctly tagged as an object, not an array).
    assert_eq!(
        out,
        vec![
            r#"[["a"]]"#.to_string(),
            // Phase 2: open objects use LinMap (hash-ordered keys → alphabetical in toString).
            r#"{"type": "error", "message": "unterminated"}"#.to_string(),
        ]
    );
}

#[test]
fn test_st0_match_union_missing_variant_still_errors() {
    // SOUNDNESS GUARD: a genuinely non-exhaustive match (the `BinOp`/`C` variant
    // is not covered and there is no `else`) must STILL be a hard error. The
    // StrLit-discriminant coverage must not turn a partial cover exhaustive.
    let (ok, output) = check_source(r#"import { print } from "std/io"
type A = { "kind": "a", "x": Int32 }
type B = { "kind": "b", "x": Int32 }
type C = { "kind": "c", "x": Int32 }
type T = A | B | C
val f = (v: T): Int32 =>
  return match v
    is A => 1
    is B => 2
val a: T = { "kind": "a", "x": 1 }
print(f(a))
"#);
    assert!(!ok, "missing-variant match must fail to type-check");
    assert!(
        output.contains("non-exhaustive"),
        "expected a non-exhaustive error, got:\n{}",
        output
    );
}

#[test]
fn test_st0_match_recursive_union_missing_variant_still_errors() {
    // SOUNDNESS GUARD on the recursive `Ast`: covering only `Num` (omitting
    // `BinOp`) with no `else` must STILL error despite the discriminant logic.
    let (ok, output) = check_source(r#"import { print } from "std/io"
type Num   = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "op",  "op": String, "left": Ast, "right": Ast }
type Ast   = Num | BinOp
val ev = (node: Ast): Int32 =>
  return match node
    is Num => node["value"]
val n: Ast = { "kind": "num", "value": 5 }
print(ev(n))
"#);
    assert!(!ok, "recursive missing-variant match must fail to type-check");
    assert!(
        output.contains("non-exhaustive"),
        "expected a non-exhaustive error, got:\n{}",
        output
    );
}

#[test]
fn test_st3_cursor_record_store_read_eval() {
    // (b) A parser-style cursor record `{ "node": Expr, "pos": Int32 }`: store a tree
    // in the `node` field, read it back, traverse it, and read the scalar `pos` field.
    // ((3+4)*(10-6)) = 28; pos = 7.
    let src = format!(
        r#"{ST3_AST_PRELUDE}
type Cursor = {{ "node": Expr, "pos": Int32 }}
val main = () =>
  val tree: Expr = {{
    "kind": "op", "op": 2,
    "left": {{ "kind": "op", "op": 0, "left": {{ "kind": "num", "value": 3 }}, "right": {{ "kind": "num", "value": 4 }} }},
    "right": {{ "kind": "op", "op": 1, "left": {{ "kind": "num", "value": 10 }}, "right": {{ "kind": "num", "value": 6 }} }}
  }}
  val cur: Cursor = {{ "node": tree, "pos": 7 }}
  print(eval(cur["node"]).toString())
  return print(cur["pos"].toString())
main()
"#
    );
    let out = run(&src);
    assert_eq!(out, vec!["28", "7"]);
}

#[test]
fn test_st3_map_string_expr_round_trip_eval() {
    // (a) A `{ String: Expr }` map: store a tree under a key, read it back (typed
    // `Expr | Null`), narrow with `is`, and evaluate. (3+4) = 7.
    let src = format!(
        r#"{ST3_AST_PRELUDE}
val evalOpt = (e: Expr | Null): Int32 =>
  return match e
    is Num => eval(e)
    is BinOp => eval(e)
    else => 0 - 1
val main = () =>
  val tree: Expr = {{ "kind": "op", "op": 0, "left": {{ "kind": "num", "value": 3 }}, "right": {{ "kind": "num", "value": 4 }} }}
  var m: {{ String: Expr }} = {{}}
  m["root"] = tree
  return print(evalOpt(m["root"]).toString())
main()
"#
    );
    let out = run(&src);
    assert_eq!(out, vec!["7"]);
}

#[test]
fn test_st3_sum_value_through_nullable_param() {
    // A recursive sum value passed to a `sum | Null` parameter must materialize to a
    // real boxed object so the callee's `match` reads the correct discriminant. (3+4) = 7.
    let src = format!(
        r#"{ST3_AST_PRELUDE}
val evalOpt = (e: Expr | Null): Int32 =>
  return match e
    is Num => eval(e)
    is BinOp => eval(e)
    else => 0 - 1
val main = () =>
  val tree: Expr = {{ "kind": "op", "op": 0, "left": {{ "kind": "num", "value": 3 }}, "right": {{ "kind": "num", "value": 4 }} }}
  print(evalOpt(tree).toString())
  val leaf: Expr = {{ "kind": "num", "value": 42 }}
  return print(evalOpt(leaf).toString())
main()
"#
    );
    let out = run(&src);
    assert_eq!(out, vec!["7", "42"]);
}

#[test]
fn test_st3_same_tree_to_string_materializes_correctly() {
    // (c) The SAME tree fed to `toString` (a genuinely-dynamic consumer) must still
    // MATERIALIZE to a real LinObject and print its fields correctly — not a raw
    // SumNode pointer (which would print garbage). A field read still evaluates to 7.
    let src = format!(
        r#"{ST3_AST_PRELUDE}
val main = () =>
  val tree: Expr = {{ "kind": "op", "op": 0, "left": {{ "kind": "num", "value": 3 }}, "right": {{ "kind": "num", "value": 4 }} }}
  val j: AnyVal = tree
  print(j["kind"].toString())
  return print(eval(tree).toString())
main()
"#
    );
    let out = run(&src);
    assert_eq!(out, vec!["op", "7"]);
}

#[test]
fn test_st3_cursor_in_loop_repeated_store_read() {
    // Repeated build → store-in-record → read → eval in a loop: stresses the
    // materialize/project round-trip's RC across many iterations (no leak/UAF scaling,
    // verified separately under ASan). Each iteration evaluates ((i)+(1)) and sums.
    let src = format!(
        r#"{ST3_AST_PRELUDE}
import {{ range, for }} from "std/iter"
type Cursor = {{ "node": Expr, "pos": Int32 }}
val main = () =>
  var total: Int32 = 0
  range(0, 200).for((i) =>
    val tree: Expr = {{ "kind": "op", "op": 0, "left": {{ "kind": "num", "value": i }}, "right": {{ "kind": "num", "value": 1 }} }}
    val cur: Cursor = {{ "node": tree, "pos": i }}
    total = total + eval(cur["node"])
  )
  return print(total.toString())
main()
"#
    );
    let out = run(&src);
    // sum over i in [0,200) of (i + 1) = (199*200/2) + 200 = 19900 + 200 = 20100
    assert_eq!(out, vec!["20100"]);
}

#[test]
fn test_st3_untyped_object_store_read_eval() {
    // SOUNDNESS HOLE (this fix): a statically-sum-typed value stored into an UNTYPED object
    // literal (no type annotation on the binding → inferred `Object`, not a sealed/named record).
    // The store materializes the SumNode to a boxed LinObject; the read-back PROJECTS it to a
    // FRESH +1 SumNode. Before the fix the IR-lowering relocation `CloneBox` ran on the projected
    // raw SumNode via `lin_tagged_clone` (reading offset 0/8 as a TaggedVal tag/payload) → garbage
    // result + heap-buffer-overflow on the later `lin_sumnode_release`. The repr pass now seeds the
    // Index dst `Packed(SumNode)` and the lowering registers the fresh projection owned directly.
    // (3+4) = 7.
    let src = format!(
        r#"{ST3_AST_PRELUDE}
val main = () =>
  val tree: Expr = {{ "kind": "op", "op": 0, "left": {{ "kind": "num", "value": 3 }}, "right": {{ "kind": "num", "value": 4 }} }}
  val cursor = {{ "node": tree, "pos": 0 }}
  val back: Expr = cursor["node"]
  return print(eval(back).toString())
main()
"#
    );
    let out = run(&src);
    assert_eq!(out, vec!["7"]);
}

#[test]
fn test_st3_untyped_object_sum_to_string() {
    // Sibling case: a sum value stored into an UNTYPED object then read back and fed to a
    // genuinely-dynamic consumer (`toString`). The read-back must materialize the REAL tree, not a
    // raw SumNode pointer (which printed garbage `{"kind":"num","value":33}` before the fix).
    let src = format!(
        r#"{ST3_AST_PRELUDE}
val main = () =>
  val tree: Expr = {{ "kind": "op", "op": 0, "left": {{ "kind": "num", "value": 3 }}, "right": {{ "kind": "num", "value": 4 }} }}
  val cursor = {{ "node": tree, "pos": 0 }}
  return print(cursor["node"].toString())
main()
"#
    );
    let out = run(&src);
    // Phase 2: open (BinOp has Expr union fields → unsealed → LinMap → alphabetical toString).
    assert_eq!(
        out,
        vec![r#"{"kind": "op", "op": 0, "left": {"kind": "num", "value": 3}, "right": {"kind": "num", "value": 4}}"#]
    );
}

#[test]
fn test_st3_untyped_object_in_loop_repeated_store_read() {
    // The untyped-object store/read round-trip in a loop: stresses the materialize/project RC across
    // many iterations (no SumNode leak/UAF scaling — verified separately under ASan: the per-iter
    // 48-byte projected node is freed, not retained-and-leaked). Each iteration evaluates (i + 1).
    let src = format!(
        r#"{ST3_AST_PRELUDE}
import {{ range, for }} from "std/iter"
val main = () =>
  var total: Int32 = 0
  range(0, 200).for((i) =>
    val tree: Expr = {{ "kind": "op", "op": 0, "left": {{ "kind": "num", "value": i }}, "right": {{ "kind": "num", "value": 1 }} }}
    val cursor = {{ "node": tree, "pos": i }}
    val back: Expr = cursor["node"]
    total = total + eval(back)
  )
  return print(total.toString())
main()
"#
    );
    let out = run(&src);
    // sum over i in [0,200) of (i + 1) = (199*200/2) + 200 = 20100
    assert_eq!(out, vec!["20100"]);
}

#[test]
fn test_sum_product_reject_non_numeric_elements_929() {
    for call in ["sum", "product"] {
        let err = run_expect_err(&format!(
            r#"import {{ {call} }} from "std/array"
import {{ print }} from "std/io"
val xs: Int32[][] = [[1], [2]]
print(xs.{call}())
"#
        ));
        assert!(err.contains("does not type-check") && err.contains(&format!("`{call}`")), "got: {err}");
    }
    let err = run_expect_err(
        r#"import { sum } from "std/array"
import { print } from "std/io"
val xs: String[] = ["a"]
print(xs.sum())
"#,
    );
    assert!(err.contains("does not type-check") && err.contains("`sum`"), "got: {err}");
}

// ---------------------------------------------------------------------------
// Diagnostic drill-down tests
// ---------------------------------------------------------------------------

/// A union-into-non-null-param mismatch (the `keys()` case): passing `M | Null` where only
/// `M` is expected should produce a drill-down mentioning `Null` or "not assignable".
#[test]
fn test_check_drill_down_union_null_mismatch() {
    // keys() expects { String: AnyVal } | {}; m[k] returns M | Null.
    // The drill-down should explain that Null is the problematic variant.
    let (ok, output) = check_source(
        r#"import { keys } from "std/object"
type M = { String: UInt32 }
val f = (m: { UInt8: M }, k: UInt8): String[] =>
  return m[k].keys()
"#,
    );
    assert!(!ok, "expected type error, but check passed:\n{}", output);
    assert!(
        output.contains("\u{21b3}") && (output.contains("Null") || output.contains("not assignable")),
        "expected drill-down with ↳ mentioning Null/not assignable, got:\n{}",
        output
    );
}

/// The drill-down must also fire on ASSIGNMENT / annotation mismatches (the `check_expr` against
/// an expected type path), not just call arguments and returns. Regression for extending the
/// breakdown to `Expected type X, got Y` sites.
#[test]
fn test_check_drill_down_assignment_union_null() {
    let (ok, output) = check_source(
        r#"type M = { String: UInt32 }
val m: { UInt8: M } = {}
val a: M = m[0]
"#,
    );
    assert!(!ok, "expected type error, got:\n{}", output);
    assert!(
        output.contains("\u{21b3}") && output.contains("Null"),
        "expected an assignment-site drill-down mentioning Null, got:\n{}",
        output
    );
}

// ADR-017 SOUNDNESS guard: the expected-result-driven seeding must NOT back-propagate through a
// UNION declared return. `at<T, D>(…): T | D` with the default OMITTED is `T | Null`; binding
// `ints.at(9)` to a bare `Int32` must STILL be rejected (a `Union` return is excluded from
// seeding, so `D` is not unsoundly pinned to `Int32` from the expected `Int32`).
#[test]
fn test_expected_result_union_return_not_seeded_soundness() {
    let err = run_expect_err(r#"import { at } from "std/array"
import { print } from "std/io"
val ints: Int32[] = [1, 2, 3]
val bad: Int32 = ints.at(9)
print("unreachable")
"#);
    assert!(
        err.contains("Null"),
        "expected a `T | Null` soundness error for an omitted-default `at`, got: {}",
        err
    );
}

// Tuple-literal directing also covers an array-of-tuples param and a union param with such an
// arm (`b: T[] | Iterator`), once `T` is determined to a tuple by a sibling argument.
#[test]
fn test_tuple_array_literal_into_determined_union_param() {
    let output = run(r#"import { print } from "std/io"
import { push } from "std/array"
import { for } from "std/iter"
val catU = <T>(a: T[], b: T[] | Iterator): T[] =>
  b.for(x => a.push(x))
  return a
val catA = <T>(a: T[], b: T[]): T[] =>
  b.for(x => a.push(x))
  return a
val acc: [String, Int64][] = [["a", 1]]
print(catA(acc, [["y", 5000000000]]))
print(catU(acc, [["z", 6]]))
"#);
    assert_eq!(
        output,
        vec![
            r#"[["a", 1], ["y", 5000000000]]"#,
            r#"[["a", 1], ["y", 5000000000], ["z", 6]]"#,
        ]
    );
}

#[test]
fn test_map_spread_recursive_nullable_record() {
    // Issue #48: a self-recursive record (`l: Tree | Null`) spread into a map must materialize the
    // Named-nullable child field (not box it as a raw pointer/garbage), and null stays a no-op.
    let output = run_rc_strict(r#"import { print } from "std/io"
type Tree = { "v": Int32, "l": Tree | Null }
val leaf: Tree = { "v": 2, "l": null }
val t: Tree = { "v": 1, "l": leaf }
val tn: Tree | Null = t
val nn: Tree | Null = null
val k = "a"
val sp = (x: Tree | Null) => { ...x, [k]: 9 }
print({ ...tn, [k]: 9 })
print({ ...nn, [k]: 9 })
print({ ...t, [k]: 9 })
print({ ...leaf, [k]: 9 })
print(sp(t))
print(sp(null))
"#);
    assert_eq!(
        output,
        vec![
            r#"{"v": 1, "l": {"v": 2, "l": null}, "a": 9}"#,
            r#"{"a": 9}"#,
            r#"{"v": 1, "l": {"v": 2, "l": null}, "a": 9}"#,
            r#"{"v": 2, "l": null, "a": 9}"#,
            r#"{"v": 1, "l": {"v": 2, "l": null}, "a": 9}"#,
            r#"{"a": 9}"#,
        ]
    );
}

#[test]
fn test_map_spread_recursive_record_depth3_outlives_source() {
    // Issue #48 review: a depth-3 recursive record (`l.l` non-null) spread into a map, where the
    // map OUTLIVES the source tree (the tree is a function-local freed on return), so the
    // materialized nested children must own their own references (TAG_RECORD box retains).
    let output = run_rc_strict(r#"import { print } from "std/io"
type Tree = { "v": Int32, "l": Tree | Null }
val k = "a"
val build = () =>
  val l3: Tree = { "v": 3, "l": null }
  val l2: Tree = { "v": 2, "l": l3 }
  val l1: Tree = { "v": 1, "l": l2 }
  val n: Tree | Null = l1
  return { ...n, [k]: 9 }
val m = build()
val m2 = build()
print(m)
print(m2)
"#);
    assert_eq!(
        output,
        vec![
            r#"{"v": 1, "l": {"v": 2, "l": {"v": 3, "l": null}}, "a": 9}"#,
            r#"{"v": 1, "l": {"v": 2, "l": {"v": 3, "l": null}}, "a": 9}"#,
        ]
    );
}

#[test]
fn test_map_spread_union_of_sealed_records() {
    // Issue #48 (not reproducible as a crash; locked in as a regression): spreading a `P | Q`
    // (optionally `| Null`) union of different sealed records into a map.
    let output = run_rc_strict(r#"import { print } from "std/io"
type P = { "x": Int32 }
type Q = { "y": Int32 }
val k = "a"
val f = (b: Boolean): P | Q => if b then { "x": 1 } else { "y": 2 }
val g = (b: Boolean): P | Q | Null => if b then { "x": 1 } else null
val h = (u: P | Q): { String: Int32 } => { ...u, [k]: 1 }
print({ ...f(true), [k]: 1 })
print({ ...f(false), [k]: 1 })
print({ ...g(true), [k]: 1 })
print({ ...g(false), [k]: 1 })
print(h(f(false)))
"#);
    assert_eq!(
        output,
        vec![
            r#"{"x": 1, "a": 1}"#,
            r#"{"y": 2, "a": 1}"#,
            r#"{"x": 1, "a": 1}"#,
            r#"{"a": 1}"#,
            r#"{"y": 2, "a": 1}"#,
        ]
    );
}

#[test]
fn test_recursive_nullable_record_literal_into_nullable_target() {
    // Issue #64: `val t: Tree | Null = { ... "l": leaf }` built the child as an empty record.
    let output = run_rc_strict(r#"import { print } from "std/io"
type Tree = { "v": Int32, "l": Tree | Null }
val leaf: Tree = { "v": 3, "l": null }
val mid: Tree = { "v": 2, "l": leaf }
val t: Tree | Null = { "v": 1, "l": mid }
print(t)
print(t["l"]["v"])
print(t["l"]["l"]["v"])
print(t["l"]["l"]["l"])
val u: Tree | Null = { "v": 9, "l": null }
print(u)
val mk = (n: Int32): Tree | Null =>
  return if n == 0 then null else { "v": n, "l": mk(n - 1) }
print(mk(3))
print(mk(0))
print(mk(1))
"#);
    assert_eq!(
        output,
        vec![
            r#"{"v": 1, "l": {"v": 2, "l": {"v": 3, "l": null}}}"#,
            "2",
            "3",
            "null",
            r#"{"v": 9, "l": null}"#,
            r#"{"v": 3, "l": {"v": 2, "l": {"v": 1, "l": null}}}"#,
            "null",
            r#"{"v": 1, "l": null}"#,
        ]
    );
}

#[test]
fn test_recursive_nullable_record_variable_print_and_eq() {
    // Issue #64: `print(tn)` / `tn == t1` on a `Tree | Null` variable printed garbage / false.
    let output = run_rc_strict(r#"import { print } from "std/io"
type Tree = { "v": Int32, "l": Tree | Null }
val l3: Tree = { "v": 3, "l": null }
val l2: Tree = { "v": 2, "l": l3 }
val t1: Tree = { "v": 1, "l": l2 }
val t2: Tree = { "v": 1, "l": { "v": 2, "l": { "v": 3, "l": null } } }
val t3: Tree = { "v": 1, "l": { "v": 2, "l": null } }
val tn: Tree | Null = t1
val nn: Tree | Null = null
print(tn)
print(nn)
print(tn == t1)
print(tn == t2)
print(tn == t3)
print(t1 == tn)
print(nn == null)
print(tn == null)
print(tn != null)
print(tn == nn)
"#);
    assert_eq!(
        output,
        vec![
            r#"{"v": 1, "l": {"v": 2, "l": {"v": 3, "l": null}}}"#,
            "null",
            "true",
            "true",
            "false",
            "true",
            "true",
            "false",
            "true",
            "false",
        ]
    );
}

#[test]
fn test_typed_map_equality_with_recursive_record_values() {
    // Issue #64: `m == m2` was false for two maps with equal nested record children (typed-map
    // `==` compared pointers).
    let output = run_rc_strict(r#"import { print } from "std/io"
type Tree = { "v": Int32, "l": Tree | Null }
val k = "a"
val l3: Tree = { "v": 3, "l": null }
val t: Tree = { "v": 1, "l": { "v": 2, "l": l3 } }
val tn: Tree | Null = t
val m = { ...tn, [k]: 9 }
val m2 = { ...tn, [k]: 9 }
val m3 = { ...t, [k]: 8 }
print(m == m2)
print(m == m3)
print(m != m3)
val a: { String: Tree } = { "x": t }
val b: { String: Tree } = { "x": t }
val c: { String: Tree } = { "x": l3 }
print(a == b)
print(a == c)
val i1: { String: Int32 } = { "a": 1 }
val i2: { String: Int32 } = { "a": 1 }
print(i1 == i2)
"#);
    assert_eq!(output, vec!["true", "false", "true", "true", "false", "true"]);
}

#[test]
fn test_sum_type_with_nullable_record_child_fields() {
    // Issue #64: a recursive SUM type with an `E | Null` child segfaulted when built; a sum with a
    // `P | Null` field did too. Such sums now use the boxed union representation.
    let output = run_rc_strict(r#"import { print } from "std/io"
type E = { "k": "a" } | { "k": "b", "c": E | Null }
val a: E = { "k": "a" }
val x: E = { "k": "b", "c": a }
val y: E = { "k": "b", "c": null }
val z: E = { "k": "b", "c": x }
print(x)
print(y)
print(z)
print(x == x)
print(z == x)
val mk = (n: Int32): E => if n == 0 then { "k": "a" } else { "k": "b", "c": mk(n - 1) }
print(mk(3))
print(mk(2) == mk(2))
val en: E | Null = x
print(en)
print([en, null])
type P = { "v": Int32 }
type F = { "k": "a" } | { "k": "b", "c": P | Null }
val f1: F = { "k": "b", "c": { "v": 1 } }
val f2: F = { "k": "b", "c": null }
print(f1)
print(f2)
"#);
    assert_eq!(
        output,
        vec![
            r#"{"k": "b", "c": {"k": "a"}}"#,
            r#"{"k": "b", "c": null}"#,
            r#"{"k": "b", "c": {"k": "b", "c": {"k": "a"}}}"#,
            "true",
            "false",
            r#"{"k": "b", "c": {"k": "b", "c": {"k": "b", "c": {"k": "a"}}}}"#,
            "true",
            r#"{"k": "b", "c": {"k": "a"}}"#,
            r#"[{"k": "b", "c": {"k": "a"}}, null]"#,
            r#"{"k": "b", "c": {"v": 1}}"#,
            r#"{"k": "b", "c": null}"#,
        ]
    );
}

#[test]
fn test_sum_type_nullable_child_read() {
    // PR #70 review: `x["c"]` on a boxed sum with an `E | Null` child was typed as a raw nullable
    // sealed pointer while the slot held a boxed E (segfault).
    let output = run_rc_strict(r#"import { print } from "std/io"
type E = { "k": "a" } | { "k": "b", "c": E | Null }
val a: E = { "k": "a" }
val z: E = { "k": "b", "c": a }
val y: E = { "k": "b", "c": null }
val w: E = { "k": "b", "c": z }
val f = (e: E): Int32 => match e
  is { "k": "b" } =>
    print(e["c"])
    print(e["c"]["k"])
    1
  else => 0
print(f(z))
print(f(w))
print(z["c"])
print(z["c"]["k"])
print(y["c"])
print(y["c"] == null)
print(w["c"]["c"]["k"])
print(w["c"] == z)
"#);
    assert_eq!(
        output,
        vec![
            r#"{"k": "a"}"#, "a", "1",
            r#"{"k": "b", "c": {"k": "a"}}"#, "b", "1",
            r#"{"k": "a"}"#, "a", "null", "true", "a", "true",
        ]
    );
}

#[test]
fn test_sum_nullable_children_construct_read_eq_containers() {
    // Issue #87: a recursive sum whose variant children are `Expr | Null`. Exact-output coverage of the
    // shapes the unboxed nullable-child representation must preserve: construction (nested literals
    // against `Expr | Null`, null children, built in a function), match + child reads, `== null`,
    // structural `==`, print/toString, arrays and maps, AnyVal round-trip, `fromJson`, depth >= 3 and
    // a tail-recursive walk.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { fromJson } from "std/json"
type Num = { "k": "num", "v": Int64 }
type Add = { "k": "add", "l": Expr | Null, "r": Expr | Null }
type Expr = Num | Add
val build = (d: Int32): Expr =>
  return if d == 0 then { "k": "num", "v": 1 } else { "k": "add", "l": build(d - 1), "r": build(d - 1) }
val sumN = (e: Expr | Null): Int64 => match e
  is Num => e["v"]
  is Add => sumN(e["l"]) + sumN(e["r"])
  else => 0
val sumE = (e: Expr): Int64 => match e
  is Num => e["v"]
  is Add =>
    val l = e["l"]
    val r = e["r"]
    val a = if l == null then 0 else sumE(l)
    val b = if r == null then 0 else sumE(r)
    a + b
val depth = (e: Expr | Null, acc: Int32): Int32 => match e
  is Add => depth(e["l"], acc + 1)
  else => acc
val leftOf = (e: Expr): Expr | Null => match e
  is Add => e["l"]
  else => null
val t = build(3)
print(sumN(t))
print(sumE(t))
print(depth(t, 0))
val half: Expr = { "k": "add", "l": { "k": "num", "v": 5 }, "r": null }
print(half)
print(toString(half))
print(sumN(half))
print(sumE(half))
print(leftOf(half))
print(leftOf(half) == null)
print(leftOf({ "k": "num", "v": 2 }) == null)
val both: Expr = { "k": "add", "l": null, "r": null }
print(both)
print(sumE(both))
val half2: Expr = { "k": "add", "l": { "k": "num", "v": 5 }, "r": null }
print(half == half2)
print(half == both)
print(build(2) == build(2))
val n: Expr | Null = null
print(n)
print(sumN(n))
val xs: Expr[] = [half, both, build(1)]
print(xs)
var ys: (Expr | Null)[] = [half, null]
ys.push(both)
print(ys)
print(length(ys))
var m: { String: Expr } = {}
m["h"] = half
m["b"] = both
print(m["h"])
print(sumN(m["h"]))
print(sumN(m["zz"]))
val a: AnyVal = half
print(a)
val back = Expr.fromJson(a)
match back
  is Error => print("error")
  else => print(sumN(back))
val parsed = Expr.fromJson({ "k": "add", "l": { "k": "num", "v": 7 }, "r": null })
match parsed
  is Error => print("error")
  else =>
    print(parsed)
    print(sumN(parsed))
val wrap = (e: Expr | Null): Expr => { "k": "add", "l": e, "r": { "k": "num", "v": 1 } }
print(wrap(null))
print(wrap(half))
print(sumE(wrap(wrap(wrap(null)))))
"#);
    assert_eq!(
        output,
        vec![
            r#"8"#,
            r#"8"#,
            r#"3"#,
            r#"{"k": "add", "l": {"k": "num", "v": 5}, "r": null}"#,
            r#"{"k": "add", "l": {"k": "num", "v": 5}, "r": null}"#,
            r#"5"#,
            r#"5"#,
            r#"{"k": "num", "v": 5}"#,
            r#"false"#,
            r#"true"#,
            r#"{"k": "add", "l": null, "r": null}"#,
            r#"0"#,
            r#"true"#,
            r#"false"#,
            r#"true"#,
            r#"null"#,
            r#"0"#,
            r#"[{"k": "add", "l": {"k": "num", "v": 5}, "r": null}, {"k": "add", "l": null, "r": null}, {"k": "add", "l": {"k": "num", "v": 1}, "r": {"k": "num", "v": 1}}]"#,
            r#"[{"k": "add", "l": {"k": "num", "v": 5}, "r": null}, null, {"k": "add", "l": null, "r": null}]"#,
            r#"3"#,
            r#"{"k": "add", "l": {"k": "num", "v": 5}, "r": null}"#,
            r#"5"#,
            r#"0"#,
            r#"{"k": "add", "l": {"k": "num", "v": 5}, "r": null}"#,
            r#"5"#,
            r#"{"k": "add", "l": {"k": "num", "v": 7}, "r": null}"#,
            r#"7"#,
            r#"{"k": "add", "l": null, "r": {"k": "num", "v": 1}}"#,
            r#"{"k": "add", "l": {"k": "add", "l": {"k": "num", "v": 5}, "r": null}, "r": {"k": "num", "v": 1}}"#,
            r#"3"#,
        ]
    );
}

#[test]
fn test_sum_nullable_children_record_cycle_and_nested_union_field() {
    // Issue #87: a sum whose variant is itself a recursive record through ITS OWN alias (`B | Null`,
    // a nullable record child, not a sum child), a record field typed `Ex | Null` built from a nested
    // literal, and a 20000-deep tail-recursive walk over nullable sum children.
    let output = run_rc_strict(r#"import { print } from "std/io"
type A = { "k": "a", "n": Int32 }
type B = { "k": "b", "c": B | Null, "n": Int32 }
type E = A | B
val count = (b: B | Null, acc: Int32): Int32 => match b
  is B => count(b["c"], acc + b["n"])
  else => acc
val f = (e: E): Int32 => match e
  is A => e["n"]
  is B => count(e, 0)
val b1: B = { "k": "b", "c": null, "n": 1 }
val b2: B = { "k": "b", "c": b1, "n": 2 }
val e1: E = { "k": "b", "c": b2, "n": 3 }
val e2: E = { "k": "a", "n": 9 }
print(e1)
print(f(e1))
print(f(e2))
val es: E[] = [e1, e2]
print(es)
type Num = { "k": "num", "v": Int32 }
type Pair = { "k": "pair", "l": Ex | Null, "r": Ex | Null }
type Ex = Num | Pair
type Box = { "e": Ex | Null, "tag": Int32 }
val total = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Pair => total(e["l"]) + total(e["r"])
  else => 0
val bx: Box = { "e": { "k": "pair", "l": { "k": "num", "v": 4 }, "r": null }, "tag": 1 }
print(bx)
print(total(bx["e"]))
val chain = (n: Int32, acc: Ex): Ex => if n == 0 then acc else chain(n - 1, { "k": "pair", "l": acc, "r": null })
val len = (e: Ex | Null, acc: Int32): Int32 => match e
  is Pair => len(e["l"], acc + 1)
  else => acc
print(len(chain(20000, { "k": "num", "v": 1 }), 0))
"#);
    assert_eq!(
        output,
        vec![
            r#"{"k": "b", "c": {"k": "b", "c": {"k": "b", "c": null, "n": 1}, "n": 2}, "n": 3}"#,
            r#"6"#,
            r#"9"#,
            r#"[{"k": "b", "c": {"k": "b", "c": {"k": "b", "c": null, "n": 1}, "n": 2}, "n": 3}, {"k": "a", "n": 9}]"#,
            r#"{"e": {"k": "pair", "l": {"k": "num", "v": 4}, "r": null}, "tag": 1}"#,
            r#"4"#,
            r#"20000"#,
        ]
    );
}

#[test]
fn test_sum_nullable_child_slots_combinators_and_arrays() {
    // Issue #87 stage 2 (PERFORMANCE.md § Nullable sum children): arrays of a sum with nullable children through `map` (identity,
    // scalar, rebuilding), `filter`, `reduce`, `for` and direct index reads.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { map, filter, for, reduce } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Add = { "k": "add", "l": Ex | Null, "r": Ex | Null }
type Ex = Num | Add
val ev = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Add => ev(e["l"]) + ev(e["r"])
  else => 0
val num = (v: Int32): Ex => { "k": "num", "v": v }
val add = (l: Ex | Null, r: Ex | Null): Ex => { "k": "add", "l": l, "r": r }
val xs: Ex[] = [add(num(1), null), num(2), add(add(num(3), num(4)), null)]
print(xs.map(x => ev(x)))
print(xs.map(x => x))
print(xs.filter(x => ev(x) > 1))
print(xs.map(x => add(x, null)))
print(xs.reduce(0, (acc, x) => acc + ev(x)))
xs.for(x => print(ev(x)))
print(xs[2])
print(ev(xs[0]))
"#);
    assert_eq!(
        output,
        vec![
            r#"[1, 2, 7]"#,
            r#"[{"k": "add", "l": {"k": "num", "v": 1}, "r": null}, {"k": "num", "v": 2}, {"k": "add", "l": {"k": "add", "l": {"k": "num", "v": 3}, "r": {"k": "num", "v": 4}}, "r": null}]"#,
            r#"[{"k": "num", "v": 2}, {"k": "add", "l": {"k": "add", "l": {"k": "num", "v": 3}, "r": {"k": "num", "v": 4}}, "r": null}]"#,
            r#"[{"k": "add", "l": {"k": "add", "l": {"k": "num", "v": 1}, "r": null}, "r": null}, {"k": "add", "l": {"k": "num", "v": 2}, "r": null}, {"k": "add", "l": {"k": "add", "l": {"k": "add", "l": {"k": "num", "v": 3}, "r": {"k": "num", "v": 4}}, "r": null}, "r": null}]"#,
            r#"10"#,
            r#"1"#,
            r#"2"#,
            r#"7"#,
            r#"{"k": "add", "l": {"k": "add", "l": {"k": "num", "v": 3}, "r": {"k": "num", "v": 4}}, "r": null}"#,
            r#"1"#,
        ]
    );
}

#[test]
fn test_sum_nullable_child_slots_loop_mem_capped() {
    // Issue #87 stage 2 (PERFORMANCE.md § Nullable sum children): build / walk / rebuild / compare / stringify / map+reduce trees with
    // nullable sum children (mixed with a non-null child) in a loop under the memory cap. Each line
    // leaked on the SumNode path before (match-merge rebuild, `==` boxes, combinator elements).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map, reduce } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex | Null, "r": Ex | Null }
type Ex = Num | Neg | Add
val ev = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
  else => 0
val walk = (e: Ex | Null, acc: Int32): Int32 => match e
  is Add => walk(e["r"], acc + 1)
  is Neg => walk(e["x"], acc + 1)
  else => acc
val add = (l: Ex | Null, r: Ex | Null): Ex => { "k": "add", "l": l, "r": r }
val build = (d: Int32): Ex =>
  return if d <= 0 then { "k": "num", "v": 1 } else if d % 3 == 0 then { "k": "neg", "x": build(d - 1) } else add(build(d - 1), if d % 2 == 0 then null else build(d - 2))
val swap = (e: Ex): Ex => match e
  is Add => { "k": "add", "l": e["r"], "r": e["l"] }
  else => e
var total = 0
var same = 0
range(0, 20000).for(i =>
  val t = build(6)
  val u = swap(add(t, { "k": "num", "v": 2 }))
  total = total + ev(u) + walk(u, 0)
  if t == build(6) then same = same + 1
  if toString(u) == "" then same = same - 1
  val xs: Ex[] = [t, u]
  total = total + xs.map(x => ev(add(x, null))).reduce(0, (a, b) => a + b)
)
print(total)
print(same)
"#);
    assert_eq!(
        output,
        vec![
            r#"420000"#,
            r#"20000"#,
        ]
    );
}

#[test]
fn test_sum_match_result_arm_of_wider_union_is_projected() {
    // PERFORMANCE.md § Nullable sum children: a `match` whose result is a sum owns one reference per arm only when every arm
    // is a same-layout sum value or a literal. Here the `else` arm is a generic `err(...)` returning a
    // WIDER union (`error: String | Null`), which must still be projected into the sum (it printed
    // `{}` / `null` when that arm's boxed value reached the merge as a node).
    let output = run_rc_strict(r#"import { print } from "std/io"
type Result<T, E> = { "type": "success", "value": T } | { "type": "failure", "error": E }
val ok = <T, E>(v: T): Result<T, E> => { "type": "success", "value": v }
val err = <T, E>(e: E): Result<T, E> => { "type": "failure", "error": e }
val mapOk = <T, U, E>(r: Result<T, E>, f: (T) => U): Result<U, E> =>
  return match r
    has { "type": "success", value } => ok(f(value))
    has { "type": "failure", error } => err(error)
val dbl = (n: Int32): Int32 => n * 2
val r: Result<Int32, String> = ok(21)
print(mapOk(r, dbl))
print(mapOk(r, dbl)["value"])
val b: Result<Int32, String> = err("e")
print(mapOk(b, dbl)["error"])
"#);
    assert_eq!(output, vec![r#"{"type": "success", "value": 42}"#, "42", "e"]);
}

#[test]
fn test_sum_review_borrowed_arms_conversions_and_map_results() {
    // PR #198 review (PERFORMANCE.md § Nullable sum children): match arms forwarding a borrowed local / `var` / captured sum, a
    // `swap` of a non-`Add` argument, a nullable child slot filled through a projection
    // (`mk(1): Num` into `Ex | Null` — the projection was released by the scope while the node held
    // it), and `map(z => c)` returning a captured sum (it was released per element). The memory cap
    // catches the leaks; the final `print(t)` read freed memory before the fixes.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range, map } from "std/iter"
import { length } from "std/array"
type Num = { "k": "num", "v": Int32 }
type Add = { "k": "add", "l": Ex | Null, "r": Ex | Null }
type Ex = Num | Add
val num = (v: Int32): Ex => { "k": "num", "v": v }
val pickLocal = (n: Int32): Ex =>
  val a = num(1)
  val b = num(2)
  return match n
    is 0 => a
    else => b
val pickVar = (n: Int32): Ex =>
  var a = num(1)
  a = num(3)
  return match n
    is 0 => a
    else => num(4)
val t = num(9)
val pickCap = (n: Int32): Ex => match n
  is 0 => t
  else => t
val swap = (e: Ex): Ex => match e
  is Add => { "k": "add", "l": e["r"], "r": e["l"] }
  else => e
val mk = (v: Int32): Num => { "k": "num", "v": v }
var total = 0
range(0, 3000).for(i =>
  val p = pickLocal(i % 2)
  val q = pickVar(i % 2)
  val c = pickCap(i % 2)
  val w = swap(num(i))
  val u: Ex = { "k": "add", "l": mk(1), "r": null }
  val xs: Ex[] = [p, q]
  val ys = xs.map(z => c)
  total = total + ys.length
)
print(total)
print(t)
print(pickCap(0))
"#);
    assert_eq!(output, vec!["6000", r#"{"k": "num", "v": 9}"#, r#"{"k": "num", "v": 9}"#]);
    let output = run_rc_strict(r#"import { print } from "std/io"
type Num = { "k": "num", "v": Int32 }
type Add = { "k": "add", "l": Ex | Null, "r": Ex | Null }
type Ex = Num | Add
val num = (v: Int32): Ex => { "k": "num", "v": v }
val pick = (a: Ex, b: Ex, n: Int32): Ex => match n
  is 0 => a
  else => b
val x = num(1)
val s = pick(x, x, 0)
print(s)
print(x)
val n: Num = { "k": "num", "v": 1 }
print(x == n)
print(n == x)
"#);
    assert_eq!(output, vec![r#"{"k": "num", "v": 1}"#, r#"{"k": "num", "v": 1}"#, "true", "true"]);
}

#[test]
fn test_sum_variant_with_a_map_field_drops_cleanly() {
    for asan in [false, true] {
        if let Some(out) = run_asan_case(DROP_SUM_VARIANT_WITH_MAP, asan, asan) {
            assert_eq!(out, vec!["100"]);
        }
    }
}

#[test]
fn test_sum_alias_registry_two_modules_same_name() {
    // PR #198 review: the sum-alias registry was keyed by bare name, so two modules that each
    // define `Expr` (different variants) could admit each other's unions. Entries now carry the
    // expanded union and match by layout. Built twice (cold, then from `.lin-cache`).
    let dir = std::env::temp_dir().join(format!("lin_sum_alias_two_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.lin"), r#"type Num = { "k": "num", "v": Int32 }
type Add = { "k": "add", "l": Expr | Null, "r": Expr | Null }
export type Expr = Num | Add
val ev = (e: Expr | Null): Int32 => match e
  is Num => e["v"]
  is Add => ev(e["l"]) + ev(e["r"])
  else => 0
export val runA = (): Int32 => ev({ "k": "add", "l": { "k": "num", "v": 2 }, "r": null })
"#).unwrap();
    std::fs::write(dir.join("b.lin"), r#"type Lit = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Expr | Null, "w": Int64 }
type Mul = { "k": "add", "l": Expr | Null, "r": Expr | Null, "f": Int32 }
export type Expr = Lit | Neg | Mul
val ev = (e: Expr | Null): Int32 => match e
  is Lit => e["v"]
  is Neg => 0 - ev(e["x"])
  is Mul => (ev(e["l"]) + ev(e["r"])) * e["f"]
  else => 0
export val runB = (): Int32 => ev({ "k": "add", "l": { "k": "neg", "x": { "k": "num", "v": 3 }, "w": 1 }, "r": null, "f": 5 })
"#).unwrap();
    std::fs::write(dir.join("main.lin"), r#"import { print } from "std/io"
import { runA } from "a"
import { runB } from "b"
print(runA())
print(runB())
"#).unwrap();
    let bin = dir.join("mainbin");
    for round in 0..2 {
        let out = lin_cmd()
            .env("LIN_VERIFY_RC", "strict")
            .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .output()
            .expect("failed to invoke lin");
        assert!(out.status.success(), "build {round} failed: {}", String::from_utf8_lossy(&out.stderr));
        let run = std::process::Command::new(&bin).output().expect("run");
        assert_eq!(String::from_utf8_lossy(&run.stdout).lines().collect::<Vec<_>>(), vec!["2", "-15"], "round {round}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_sum_nullable_child_slots_are_unboxed() {
    // Issue #87 stage 2 (PERFORMANCE.md § Nullable sum children): a sum whose variant children are `Expr | Null` is a SumNode (the
    // gate admits the nullable self-child because `Expr` is a registered sum alias), and a walk reads
    // the child by constant offset — no boxed-map lookups. A variant record's OWN nullable alias
    // (`B | Null` inside `B`) is not the sum: since stage 3 (PERFORMANCE.md § Nullable record fields in sums) it is a nullable record slot.
    let ir = build_ir(r#"import { print } from "std/io"
type Num = { "k": "num", "v": Int64 }
type Add = { "k": "add", "l": Expr | Null, "r": Expr | Null }
type Expr = Num | Add
val build = (d: Int32): Expr =>
  return if d == 0 then { "k": "num", "v": 1 } else { "k": "add", "l": build(d - 1), "r": null }
val sumN = (e: Expr | Null): Int64 => match e
  is Num => e["v"]
  is Add => sumN(e["l"]) + sumN(e["r"])
  else => 0
print(sumN(build(3)))
"#);
    let start = ir.lines().position(|l| l.starts_with("define") && l.contains("@sumN(")).expect("sumN defined");
    let start = ir.lines().take(start).map(|l| l.len() + 1).sum::<usize>();
    let body = &ir[start..];
    let body = &body[..body.find("\n}\n").unwrap()];
    assert!(sums::has_sumnode_alloc(&ir), "nullable-child sum must be a SumNode");
    assert!(!body.contains("lin_map_get") && !body.contains("lin_object_get") && !body.contains("lin_summat"),
        "the walk must read children off the node, not a boxed map:\n{body}");
    let ir2 = build_ir(r#"import { print } from "std/io"
type A = { "k": "a", "n": Int32 }
type B = { "k": "b", "c": B | Null, "n": Int32 }
type E = A | B
val e1: E = { "k": "b", "c": { "k": "b", "c": null, "n": 1 }, "n": 2 }
print(e1)
"#);
    // Stage 3 (PERFORMANCE.md § Nullable record fields in sums): the variant's own `B | Null` is a nullable RECORD slot, so the sum is a SumNode.
    assert!(sums::has_sumnode_alloc(&ir2), "a variant's own nullable alias is a nullable record slot");
}

#[test]
fn test_sum_nullable_child_slots_cached_import() {
    // Issue #87 stage 2 (PERFORMANCE.md § Nullable sum children): the sum gate consults the sum-alias registry. A module defining the
    // sum is served from `.lin-cache` on the second build; its recorded aliases must be re-registered
    // so the importer (which never names `Expr`) still sees an unboxed sum and runs correctly.
    let dir = std::env::temp_dir().join(format!("lin_sum_alias_cache_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("expr.lin"), r#"type Num = { "k": "num", "v": Int64 }
type Add = { "k": "add", "l": Expr | Null, "r": Expr | Null }
export type Expr = Num | Add
val build = (d: Int32): Expr =>
  return if d == 0 then { "k": "num", "v": 1 } else { "k": "add", "l": build(d - 1), "r": if d % 2 == 0 then null else build(d - 1) }
val sumN = (e: Expr | Null): Int64 => match e
  is Num => e["v"]
  is Add => sumN(e["l"]) + sumN(e["r"])
  else => 0
export val total = (d: Int32): Int64 => sumN(build(d))
"#).unwrap();
    std::fs::write(dir.join("main.lin"), "import { total } from \"expr\"\nimport { print } from \"std/io\"\nprint(total(6))\n").unwrap();
    let bin = dir.join("mainbin");
    for round in 0..2 {
        let b = lin_cmd()
            .env("LIN_VERIFY_RC", "strict")
            .env("LIN_EMIT_IR", "1")
            .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .output()
            .expect("failed to invoke lin");
        assert!(b.status.success(), "build {round} failed: {}", String::from_utf8_lossy(&b.stderr));
        let ll = fs::read_to_string(dir.join("mainbin.ll")).unwrap_or_default();
        assert!(sums::has_sumnode_alloc(&ll), "round {round}: the imported sum must stay unboxed");
        let out = std::process::Command::new(&bin).output().expect("run");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "8", "round {round}");
    }
    assert!(dir.join(".lin-cache").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_sum_nullable_record_fields_construct_read_eq_containers() {
    // Issue #87 stage 3 (PERFORMANCE.md § Nullable record fields in sums): a sum whose variants carry a NULLABLE RECORD field (`Meta | Null`)
    // is a SumNode with an inline nullable sealed-record slot (it was a boxed union, PERFORMANCE.md § Nullable records rule 4).
    // Construction with null and non-null records (literals and calls), match + read, a tail-recursive
    // walk, depth >= 3, `==`, toString / interpolation, arrays, maps, AnyVal and `fromJson` round trips,
    // closure capture and `async`.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { async, await } from "std/async"
import { push } from "std/array"
import { map, reduce } from "std/iter"
import { fromJson } from "std/json"
type Meta = { "line": Int32, "file": String }
type Num = { "k": "num", "v": Int64, "meta": Meta | Null }
type Add = { "k": "add", "meta": Meta | Null, "l": Expr, "r": Expr }
type Expr = Num | Add
val meta = (d: Int32): Meta | Null => if d % 2 == 0 then { "line": d, "file": "f${d}" } else null
val build = (d: Int32): Expr =>
  return if d == 0 then
    { "k": "num", "v": 1, "meta": meta(d) }
  else
    { "k": "add", "meta": meta(d), "l": build(d - 1), "r": build(d - 1) }
val lines = (e: Expr): Int64 =>
  return match e
    is Num =>
      val m = e["meta"]
      match m
        is Meta => e["v"] + m["line"]
        else => e["v"]
    is Add =>
      val m = e["meta"]
      val here: Int64 = match m
        is Meta => m["line"]
        else => 0
      here + lines(e["l"]) + lines(e["r"])
// tail-recursive walk down the left spine, reading the nullable record each step
val spine = (e: Expr, acc: Int64): Int64 =>
  return match e
    is Add =>
      val m = e["meta"]
      spine(e["l"], acc + (if m == null then 100 else 1))
    is Num => acc
// construct with literal null and non-null meta
val a: Expr = { "k": "add", "meta": { "line": 7, "file": "a.lin" }, "l": { "k": "num", "v": 2, "meta": null }, "r": { "k": "num", "v": 3, "meta": { "line": 1, "file": "b" } } }
val b: Expr = { "k": "add", "meta": null, "l": a, "r": a }
print(a)
print(b)
print(lines(a))
print(lines(b))
print(lines(build(4)))
print(spine(build(5), 0))
// ==, toString
print(a == a)
print(a == b)
val a2: Expr = { "k": "add", "meta": { "line": 7, "file": "a.lin" }, "l": { "k": "num", "v": 2, "meta": null }, "r": { "k": "num", "v": 3, "meta": { "line": 1, "file": "b" } } }
print(a == a2)
print("${build(1)}")
// arrays and maps
val xs: Expr[] = [a, b, build(2)]
print(xs.map(x => lines(x)))
val ys: Expr[] = []
push(ys, build(1))
push(ys, a)
print(ys)
val m: { String: Expr } = { "a": a, "b": b }
val ma = m["a"]
match ma
  is Add => print(ma["meta"])
  else => print("none")
print(m)
// AnyVal round trip and fromJson
val j: AnyVal = a
print(j)
val back = Expr.fromJson({ "k": "add", "meta": { "line": 4, "file": "z" }, "l": { "k": "num", "v": 5, "meta": null }, "r": { "k": "num", "v": 6, "meta": null } })
match back
  is Error => print("error")
  else =>
    print(back)
    print(lines(back))
val rt = Expr.fromJson(j)
match rt
  is Error => print("error")
  else => print(rt == a)
// closures and async
val f = () => lines(a)
print(f())
val spawnLines = (x: Expr, y: Expr) => async(() => lines(x) + lines(y))
val p = spawnLines(a, b)
print(await(p))
"#);
    assert_eq!(
        output,
        vec![
            r#"{"k": "add", "meta": {"line": 7, "file": "a.lin"}, "l": {"k": "num", "v": 2, "meta": null}, "r": {"k": "num", "v": 3, "meta": {"line": 1, "file": "b"}}}"#,
            r#"{"k": "add", "meta": null, "l": {"k": "add", "meta": {"line": 7, "file": "a.lin"}, "l": {"k": "num", "v": 2, "meta": null}, "r": {"k": "num", "v": 3, "meta": {"line": 1, "file": "b"}}}, "r": {"k": "add", "meta": {"line": 7, "file": "a.lin"}, "l": {"k": "num", "v": 2, "meta": null}, "r": {"k": "num", "v": 3, "meta": {"line": 1, "file": "b"}}}}"#,
            r#"13"#,
            r#"26"#,
            r#"28"#,
            r#"302"#,
            r#"true"#,
            r#"false"#,
            r#"true"#,
            r#"{"k": "add", "meta": null, "l": {"k": "num", "v": 1, "meta": {"line": 0, "file": "f0"}}, "r": {"k": "num", "v": 1, "meta": {"line": 0, "file": "f0"}}}"#,
            r#"[13, 26, 6]"#,
            r#"[{"k": "add", "meta": null, "l": {"k": "num", "v": 1, "meta": {"line": 0, "file": "f0"}}, "r": {"k": "num", "v": 1, "meta": {"line": 0, "file": "f0"}}}, {"k": "add", "meta": {"line": 7, "file": "a.lin"}, "l": {"k": "num", "v": 2, "meta": null}, "r": {"k": "num", "v": 3, "meta": {"line": 1, "file": "b"}}}]"#,
            r#"{"line": 7, "file": "a.lin"}"#,
            r#"{"a": {"k": "add", "meta": {"line": 7, "file": "a.lin"}, "l": {"k": "num", "v": 2, "meta": null}, "r": {"k": "num", "v": 3, "meta": {"line": 1, "file": "b"}}}, "b": {"k": "add", "meta": null, "l": {"k": "add", "meta": {"line": 7, "file": "a.lin"}, "l": {"k": "num", "v": 2, "meta": null}, "r": {"k": "num", "v": 3, "meta": {"line": 1, "file": "b"}}}, "r": {"k": "add", "meta": {"line": 7, "file": "a.lin"}, "l": {"k": "num", "v": 2, "meta": null}, "r": {"k": "num", "v": 3, "meta": {"line": 1, "file": "b"}}}}}"#,
            r#"{"k": "add", "meta": {"line": 7, "file": "a.lin"}, "l": {"k": "num", "v": 2, "meta": null}, "r": {"k": "num", "v": 3, "meta": {"line": 1, "file": "b"}}}"#,
            r#"{"k": "add", "meta": {"line": 4, "file": "z"}, "l": {"k": "num", "v": 5, "meta": null}, "r": {"k": "num", "v": 6, "meta": null}}"#,
            r#"15"#,
            r#"true"#,
            r#"13"#,
            r#"39"#,
        ]
    );
}

#[test]
fn test_sum_variant_own_nullable_alias_slots() {
    // Issue #87 stage 3 (PERFORMANCE.md § Nullable record fields in sums): a variant record that refers to its OWN alias (`B | Null` inside
    // `type B`, with `E = A | B`) stores the child as a nullable RECORD slot (a raw `*sealed B`, the
    // same value a `B | Null` has everywhere else), not as a sum child. Construction, match + child read,
    // a 20000-deep tail-recursive walk, `==`, interpolation, arrays, maps, AnyVal, `fromJson`, closures,
    // `async`.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { async, await } from "std/async"
import { push } from "std/array"
import { map } from "std/iter"
import { fromJson } from "std/json"
type A = { "k": "a", "v": Int64 }
type B = { "k": "b", "x": Int64, "c": B | Null }
type E = A | B
val chain = (n: Int64): B | Null => if n == 0 then null else { "k": "b", "x": n, "c": chain(n - 1) }
val mk = (n: Int64): E => if n == 0 then { "k": "a", "v": 7 } else { "k": "b", "x": n, "c": chain(n - 1) }
val sumB = (b: B | Null, acc: Int64): Int64 =>
  return match b
    is B => sumB(b["c"], acc + b["x"])
    else => acc
val tot = (e: E): Int64 =>
  return match e
    is A => e["v"]
    is B => sumB(e, 0)
// reads the child straight off the narrowed variant
val firstChild = (e: E): Int64 =>
  return match e
    is B =>
      val c = e["c"]
      match c
        is B => c["x"]
        else => -1
    is A => -2
print(tot(mk(5)))
print(mk(3))
print(firstChild(mk(3)))
print(firstChild(mk(1)))
print(firstChild(mk(0)))
val lit: E = { "k": "b", "x": 1, "c": { "k": "b", "x": 2, "c": { "k": "b", "x": 3, "c": null } } }
print(lit)
print(tot(lit))
val nul: E = { "k": "b", "x": 4, "c": null }
print(nul)
print(lit == lit)
print(lit == nul)
print(mk(3) == mk(3))
print("${nul}")
val xs: E[] = [lit, nul, mk(2)]
print(xs.map(x => tot(x)))
val ys: E[] = []
push(ys, mk(2))
print(ys)
val m: { String: E } = { "l": lit }
print(m["l"])
val j: AnyVal = lit
print(j)
val back = E.fromJson(j)
match back
  is Error => print("error")
  else => print(tot(back))
val parsed = E.fromJson({ "k": "b", "x": 10, "c": { "k": "b", "x": 20, "c": null } })
match parsed
  is Error => print("error")
  else =>
    print(parsed)
    print(tot(parsed))
val f = () => tot(lit)
print(f())
val spawnTot = (e: E) => async(() => tot(e) + tot(mk(4)))
val p = spawnTot(lit)
print(await(p))
// deep chain, tail-recursive walk
print(tot(mk(20000)))
"#);
    assert_eq!(
        output,
        vec![
            r#"15"#,
            r#"{"k": "b", "x": 3, "c": {"k": "b", "x": 2, "c": {"k": "b", "x": 1, "c": null}}}"#,
            r#"2"#,
            r#"-1"#,
            r#"-2"#,
            r#"{"k": "b", "x": 1, "c": {"k": "b", "x": 2, "c": {"k": "b", "x": 3, "c": null}}}"#,
            r#"6"#,
            r#"{"k": "b", "x": 4, "c": null}"#,
            r#"true"#,
            r#"false"#,
            r#"true"#,
            r#"{"k": "b", "x": 4, "c": null}"#,
            r#"[6, 4, 3]"#,
            r#"[{"k": "b", "x": 2, "c": {"k": "b", "x": 1, "c": null}}]"#,
            r#"{"k": "b", "x": 1, "c": {"k": "b", "x": 2, "c": {"k": "b", "x": 3, "c": null}}}"#,
            r#"{"k": "b", "x": 1, "c": {"k": "b", "x": 2, "c": {"k": "b", "x": 3, "c": null}}}"#,
            r#"6"#,
            r#"{"k": "b", "x": 10, "c": {"k": "b", "x": 20, "c": null}}"#,
            r#"30"#,
            r#"6"#,
            r#"16"#,
            r#"200010000"#,
        ]
    );
}

#[test]
fn test_sum_unnarrowed_field_reads() {
    // Issue #87 stage 3 (PERFORMANCE.md § Nullable record fields in sums): `e["f"]` on a sum or `S | Null` value WITHOUT matching first reads
    // the field off the node (a tag switch; a variant without the field reads Null) instead of
    // materializing the whole subtree. Fields common to every variant, fields of some variants,
    // children (nullable and not), nullable records, strings, scalars; walks that never match
    // (plain and tail-recursive), a narrowed top-level `val` read from a closure, a sub-union-narrowed
    // local, arrays, maps and `async`.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { async, await } from "std/async"
import { push } from "std/array"
import { map, reduce } from "std/iter"
type Meta = { "line": Int32, "file": String }
type Num = { "k": "num", "id": Int32, "v": Int64, "meta": Meta | Null }
type Add = { "k": "add", "id": Int32, "l": Ex | Null, "r": Ex | Null, "meta": Meta | Null }
type Neg = { "k": "neg", "id": Int32, "x": Ex, "name": String }
type Ex = Num | Add | Neg
val meta = (d: Int32): Meta | Null => if d % 2 == 0 then { "line": d, "file": "m" } else null
val build = (d: Int32): Ex =>
  return if d <= 0 then { "k": "num", "id": d, "v": 1, "meta": meta(d) }
  else if d % 3 == 0 then { "k": "neg", "id": d, "x": build(d - 1), "name": "n${d}" }
  else { "k": "add", "id": d, "l": build(d - 1), "r": if d % 2 == 0 then null else build(d - 2), "meta": meta(d) }
// un-narrowed reads: a field common to every variant, a field of some variants, children
val idOf = (e: Ex): Int32 | Null => e["id"]
val leftOf = (e: Ex): Ex | Null => e["l"]
val xOf = (e: Ex): Ex | Null => e["x"]
val metaOf = (e: Ex): Meta | Null => e["meta"]
val nameOf = (e: Ex): String | Null => e["name"]
val vOf = (e: Ex | Null): Int64 | Null => e["v"]
// a walk that never matches: follow `l`, else `x`, through `Ex | Null`
val spine = (e: Ex | Null, acc: Int32): Int32 =>
  return if e == null then acc
  else
    val l = e["l"]
    if l != null then spine(l, acc + 1) else spine(e["x"], acc + 1)
// tail-recursive walk straight down the left children, reading through the un-narrowed receiver
val lefts = (e: Ex | Null, acc: Int32): Int32 => if e == null then acc else lefts(e["l"], acc + 1)
val sumIds = (e: Ex | Null): Int32 =>
  return if e == null then 0
  else
    val i = e["id"]
    val here: Int32 = if i == null then 0 else i
    here + sumIds(e["l"]) + sumIds(e["r"]) + sumIds(e["x"])
val t = build(7)
print(idOf(t))
print(leftOf(t))
print(xOf(t))
print(metaOf(t))
print(metaOf(build(1)))
print(nameOf(t))
print(nameOf(build(3)))
print(vOf(build(0)))
print(vOf(t))
print(vOf(null))
print(spine(t, 0))
print(lefts(t, 0))
print(sumIds(t))
print(sumIds(build(12)))
// chained un-narrowed reads, ==, toString
print(t["l"])
print(leftOf(t) == t["l"])
print(toString(metaOf(build(2))))
print("${t["id"]}")
// narrowed variant of a top-level val read from a closure
val f = () =>
  return match t
    is Add => t["id"]
    else => 0
print(f())
val g = () =>
  return match t
    is Add => t["l"]
    else => null
print(g())
// sub-union narrowed local
val h = (e: Ex): Int32 | Null =>
  return match e
    is Num => 0
    else => e["id"]
print(h(t))
// arrays, maps, closures and async
val xs: Ex[] = [t, build(3), build(0)]
print(xs.map(x => idOf(x)))
val m: { String: Ex } = { "t": t }
print(m["t"]["id"])
val spawnIds = (e: Ex) => async(() => sumIds(e))
val p = spawnIds(t)
print(await(p))
"#);
    assert_eq!(
        output,
        vec![
            r#"7"#,
            r#"{"k": "neg", "id": 6, "x": {"k": "add", "id": 5, "l": {"k": "add", "id": 4, "l": {"k": "neg", "id": 3, "x": {"k": "add", "id": 2, "l": {"k": "add", "id": 1, "l": {"k": "num", "id": 0, "v": 1, "meta": {"line": 0, "file": "m"}}, "r": {"k": "num", "id": -1, "v": 1, "meta": null}, "meta": null}, "r": null, "meta": {"line": 2, "file": "m"}}, "name": "n3"}, "r": null, "meta": {"line": 4, "file": "m"}}, "r": {"k": "neg", "id": 3, "x": {"k": "add", "id": 2, "l": {"k": "add", "id": 1, "l": {"k": "num", "id": 0, "v": 1, "meta": {"line": 0, "file": "m"}}, "r": {"k": "num", "id": -1, "v": 1, "meta": null}, "meta": null}, "r": null, "meta": {"line": 2, "file": "m"}}, "name": "n3"}, "meta": null}, "name": "n6"}"#,
            r#"null"#,
            r#"null"#,
            r#"null"#,
            r#"null"#,
            r#"n3"#,
            r#"1"#,
            r#"null"#,
            r#"null"#,
            r#"8"#,
            r#"2"#,
            r#"51"#,
            r#"169"#,
            r#"{"k": "neg", "id": 6, "x": {"k": "add", "id": 5, "l": {"k": "add", "id": 4, "l": {"k": "neg", "id": 3, "x": {"k": "add", "id": 2, "l": {"k": "add", "id": 1, "l": {"k": "num", "id": 0, "v": 1, "meta": {"line": 0, "file": "m"}}, "r": {"k": "num", "id": -1, "v": 1, "meta": null}, "meta": null}, "r": null, "meta": {"line": 2, "file": "m"}}, "name": "n3"}, "r": null, "meta": {"line": 4, "file": "m"}}, "r": {"k": "neg", "id": 3, "x": {"k": "add", "id": 2, "l": {"k": "add", "id": 1, "l": {"k": "num", "id": 0, "v": 1, "meta": {"line": 0, "file": "m"}}, "r": {"k": "num", "id": -1, "v": 1, "meta": null}, "meta": null}, "r": null, "meta": {"line": 2, "file": "m"}}, "name": "n3"}, "meta": null}, "name": "n6"}"#,
            r#"true"#,
            r#"{"line": 2, "file": "m"}"#,
            r#"7"#,
            r#"7"#,
            r#"{"k": "neg", "id": 6, "x": {"k": "add", "id": 5, "l": {"k": "add", "id": 4, "l": {"k": "neg", "id": 3, "x": {"k": "add", "id": 2, "l": {"k": "add", "id": 1, "l": {"k": "num", "id": 0, "v": 1, "meta": {"line": 0, "file": "m"}}, "r": {"k": "num", "id": -1, "v": 1, "meta": null}, "meta": null}, "r": null, "meta": {"line": 2, "file": "m"}}, "name": "n3"}, "r": null, "meta": {"line": 4, "file": "m"}}, "r": {"k": "neg", "id": 3, "x": {"k": "add", "id": 2, "l": {"k": "add", "id": 1, "l": {"k": "num", "id": 0, "v": 1, "meta": {"line": 0, "file": "m"}}, "r": {"k": "num", "id": -1, "v": 1, "meta": null}, "meta": null}, "r": null, "meta": {"line": 2, "file": "m"}}, "name": "n3"}, "meta": null}, "name": "n6"}"#,
            r#"7"#,
            r#"[7, 3, 0]"#,
            r#"7"#,
            r#"51"#,
        ]
    );
}

#[test]
fn test_sum_stage3_shapes_loop_mem_capped() {
    // Issue #87 stage 3 (PERFORMANCE.md § Nullable record fields in sums): build / walk / compare / stringify trees with nullable record fields,
    // a variant self-alias chain and un-narrowed reads in a loop under the memory cap.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map, reduce } from "std/iter"
type Meta = { "line": Int32, "file": String }
type Num = { "k": "num", "id": Int32, "v": Int32, "meta": Meta | Null }
type Add = { "k": "add", "id": Int32, "l": Ex | Null, "r": Ex | Null, "meta": Meta | Null }
type Neg = { "k": "neg", "id": Int32, "x": Ex }
type Ex = Num | Add | Neg
type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "x": Int32, "c": B | Null }
type E = A | B
val meta = (d: Int32): Meta | Null => if d % 2 == 0 then { "line": d, "file": "m" } else null
val build = (d: Int32): Ex =>
  return if d <= 0 then { "k": "num", "id": d, "v": 1, "meta": meta(d) }
  else if d % 3 == 0 then { "k": "neg", "id": d, "x": build(d - 1) }
  else { "k": "add", "id": d, "l": build(d - 1), "r": if d % 2 == 0 then null else build(d - 2), "meta": meta(d) }
val lines = (e: Ex | Null): Int32 => match e
  is Num =>
    val m = e["meta"]
    match m
      is Meta => e["v"] + m["line"]
      else => e["v"]
  is Add =>
    val m = e["meta"]
    val here: Int32 = match m
      is Meta => m["line"]
      else => 0
    here + lines(e["l"]) + lines(e["r"])
  is Neg => lines(e["x"])
  else => 0
val ids = (e: Ex | Null): Int32 =>
  return if e == null then 0
  else
    val i = e["id"]
    val here: Int32 = if i == null then 0 else i
    here + ids(e["l"]) + ids(e["r"]) + ids(e["x"])
val chain = (n: Int32, acc: B | Null): B | Null => if n == 0 then acc else chain(n - 1, { "k": "b", "x": n, "c": acc })
val mkE = (n: Int32): E => if n == 0 then { "k": "a", "v": 7 } else { "k": "b", "x": n, "c": chain(n - 1, null) }
val walkB = (b: B | Null, acc: Int32): Int32 => match b
  is B => walkB(b["c"], acc + b["x"])
  else => acc
val tot = (e: E): Int32 => match e
  is A => e["v"]
  is B => walkB(e["c"], e["x"])
val childOf = (e: E): B | Null => e["c"]
var total = 0
var same = 0
range(0, 20000).for(i =>
  val t = build(6)
  total = total + lines(t) + ids(t)
  val mt = t["meta"]
  if mt == null then total = total + 1
  if t == build(6) then same = same + 1
  if toString(t) == "" then same = same - 1
  val xs: Ex[] = [t, build(2)]
  total = total + xs.map(x => ids(x)).reduce(0, (a, b) => a + b)
  val e = mkE(i % 5)
  total = total + tot(e) + walkB(childOf(e), 0)
  if e == mkE(i % 5) then same = same + 1
)
print(total)
print(same)
"#);
    assert_eq!(
        output,
        vec![
            r#"1448000"#,
            r#"40000"#,
        ]
    );
}

#[test]
fn test_sum_stage3_shapes_are_unboxed() {
    // Issue #87 stage 3 (PERFORMANCE.md § Nullable record fields in sums): a nullable record field and a variant's own nullable alias keep the
    // sum a SumNode, and the walks read straight off the node: no boxed-map lookups and no subtree
    // materialization, including an un-narrowed `e["id"]` / `e["l"]` read.
    let fn_body = |ir: &str, name: &str| -> String {
        let start = ir.lines().position(|l| l.starts_with("define") && l.contains(&format!("@{name}("))).expect("fn defined");
        let start = ir.lines().take(start).map(|l| l.len() + 1).sum::<usize>();
        let body = &ir[start..];
        body[..body.find("\n}\n").unwrap()].to_string()
    };
    let ir = build_ir(r#"import { print } from "std/io"
type Meta = { "line": Int32, "col": Int32 }
type Num = { "k": "num", "id": Int32, "v": Int64, "meta": Meta | Null }
type Add = { "k": "add", "id": Int32, "meta": Meta | Null, "l": Expr | Null, "r": Expr | Null }
type Expr = Num | Add
val mk = (d: Int32): Expr =>
  return if d == 0 then { "k": "num", "id": d, "v": 1, "meta": null } else { "k": "add", "id": d, "meta": { "line": d, "col": 1 }, "l": mk(d - 1), "r": null }
val lines = (e: Expr | Null): Int64 => match e
  is Num => e["v"]
  is Add =>
    val m = e["meta"]
    val here: Int64 = match m
      is Meta => m["line"]
      else => 0
    here + lines(e["l"]) + lines(e["r"])
  else => 0
val ids = (e: Expr | Null): Int64 =>
  return if e == null then 0
  else
    val i = e["id"]
    val here: Int64 = if i == null then 0 else i
    here + ids(e["l"])
print(lines(mk(3)) + ids(mk(3)))
"#);
    assert!(sums::has_sumnode_alloc(&ir), "a sum with a nullable record field must be a SumNode");
    for f in ["lines", "ids"] {
        let body = fn_body(&ir, f);
        assert!(!body.contains("lin_map_get") && !body.contains("lin_object_get") && !body.contains("lin_summat"),
            "{f} must read fields off the node, not a boxed map:\n{body}");
    }
    let ir2 = build_ir(r#"import { print } from "std/io"
type A = { "k": "a", "n": Int64 }
type B = { "k": "b", "c": B | Null, "n": Int64 }
type E = A | B
val walk = (b: B | Null, acc: Int64): Int64 => match b
  is B => walk(b["c"], acc + b["n"])
  else => acc
val tot = (e: E): Int64 => match e
  is A => e["n"]
  is B => walk(e["c"], e["n"])
val e1: E = { "k": "b", "c": { "k": "b", "c": null, "n": 1 }, "n": 2 }
print(tot(e1))
"#);
    assert!(sums::has_sumnode_alloc(&ir2), "a variant's own nullable alias keeps the sum a SumNode");
    let body = fn_body(&ir2, "tot");
    assert!(!body.contains("lin_map_get") && !body.contains("lin_summat"), "tot must read the child slot:\n{body}");
}

#[test]
fn test_sum_variant_self_alias_cached_import() {
    // Issue #87 stage 3 (PERFORMANCE.md § Nullable record fields in sums): the sum gate admits a variant's own `B | Null` only when `B` is a
    // registered RECORD alias. A module served from `.lin-cache` must re-register its record aliases
    // (`TypedModule.sum_aliases`), or a warm build would box a sum a cold build unboxed.
    let dir = std::env::temp_dir().join(format!("lin_sum_record_alias_cache_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("chain.lin"), r#"type A = { "k": "a", "v": Int64 }
type B = { "k": "b", "x": Int64, "c": B | Null }
export type E = A | B
val chain = (n: Int64): B | Null => if n == 0 then null else { "k": "b", "x": n, "c": chain(n - 1) }
val walk = (b: B | Null, acc: Int64): Int64 => match b
  is B => walk(b["c"], acc + b["x"])
  else => acc
val mk = (n: Int64): E => if n == 0 then { "k": "a", "v": 7 } else { "k": "b", "x": n, "c": chain(n - 1) }
export val total = (n: Int64): Int64 => match mk(n)
  is A => 7
  is B => walk(mk(n)["c"], n)
"#).unwrap();
    std::fs::write(dir.join("main.lin"), "import { total } from \"chain\"\nimport { print } from \"std/io\"\nprint(total(6))\n").unwrap();
    let bin = dir.join("mainbin");
    for round in 0..2 {
        let b = lin_cmd()
            .env("LIN_VERIFY_RC", "strict")
            .env("LIN_EMIT_IR", "1")
            .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .output()
            .expect("failed to invoke lin");
        assert!(b.status.success(), "build {round} failed: {}", String::from_utf8_lossy(&b.stderr));
        let ll = fs::read_to_string(dir.join("mainbin.ll")).unwrap_or_default();
        assert!(sums::has_sumnode_alloc(&ll), "round {round}: the imported sum must stay unboxed");
        let out = std::process::Command::new(&bin).output().expect("run");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "21", "round {round}");
    }
    assert!(dir.join(".lin-cache").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_sum_spread_materializes_the_node() {
    // A sum value (a `*SumNode`) spread into an object literal is materialized first: the spread
    // walked the raw node as a map and crashed (every SumNode sum, found with #87 stage 3).
    let output = run_rc_strict(r#"import { print } from "std/io"
type Meta = { "line": Int32 }
type Num = { "k": "num", "v": Int64 }
type Add = { "k": "add", "l": Expr | Null, "r": Expr | Null, "meta": Meta | Null }
type Expr = Num | Add
val z: Expr = { "k": "add", "l": { "k": "num", "v": 5 }, "r": null, "meta": { "line": 3 } }
val sp = { ...z }
print(sp)
val n: Expr | Null = z
val sp2 = { ...n, "extra": 1 }
print(sp2)
"#);
    assert_eq!(
        output,
        vec![
            r#"{"k": "add", "l": {"k": "num", "v": 5}, "r": null, "meta": {"line": 3}}"#,
            r#"{"k": "add", "l": {"k": "num", "v": 5}, "r": null, "meta": {"line": 3}, "extra": 1}"#,
        ]
    );
}

#[test]
fn test_sum_unnarrowed_nullable_record_chains() {
    // PERFORMANCE.md § Nullable record fields in sums: a chained read through a nullable record (or a variant self-alias) field read off an
    // un-narrowed sum (`e["meta"]["line"]`, `z["c"]["c"]["x"]`) takes the null-guarded offset path;
    // the raw slot pointer was read as a boxed union and every chain read `null`.
    let output = run_rc_strict(r#"import { print } from "std/io"
type Meta = { "line": Int32, "file": String }
type Num = { "k": "num", "v": Int64, "meta": Meta | Null }
type Add = { "k": "add", "meta": Meta | Null, "l": Expr, "r": Expr }
type Expr = Num | Add
val a: Expr = { "k": "add", "meta": { "line": 7, "file": "a.lin" }, "l": { "k": "num", "v": 2, "meta": null }, "r": { "k": "num", "v": 3, "meta": { "line": 1, "file": "b" } } }
val lineOf = (e: Expr): Int32 | Null => e["meta"]["line"]
print(lineOf(a))
print(lineOf({ "k": "num", "v": 2, "meta": null }))
match a
  is Add => print(a["meta"]["file"])
  else => print("no")
val narrowed = (e: Expr): String | Null =>
  return match e
    is Add => e["meta"]["file"]
    else => null
print(narrowed(a))
val f = () =>
  return match a
    is Add => a["meta"]["line"]
    else => 0
print(f())
type A = { "k": "a", "v": Int64 }
type B = { "k": "b", "x": Int64, "c": B | Null }
type E = A | B
val z: E = { "k": "b", "x": 1, "c": { "k": "b", "x": 2, "c": { "k": "b", "x": 3, "c": null } } }
print(z["c"]["x"])
print(z["c"]["c"]["x"])
val g = (e: E): Int64 | Null => e["c"]["c"]["x"]
print(g(z))
"#);
    assert_eq!(output, vec!["7", "null", "a.lin", "a.lin", "7", "2", "3", "3"]);
}

#[test]
fn test_sum_child_named_like_an_imported_record_stays_a_sum_child() {
    // #223 review: the record-alias registry is keyed by name AND layout, and a `Named(n) | Null`
    // is a record slot only when `n` is the enclosing variant's own record. A user sum named like a
    // stdlib record (`std/datetime` exports `Duration = { "millis": Int64 }`) has `Duration | Null`
    // SUM children; they were stored as sealed-record slots (crash).
    let output = run_rc_strict(r#"import { print } from "std/io"
import { millis } from "std/datetime"
type Num = { "k": "num", "v": Int64 }
type Add = { "k": "add", "l": Duration | Null, "r": Duration | Null }
type Duration = Num | Add
val build = (d: Int32): Duration =>
  return if d == 0 then { "k": "num", "v": 1 } else { "k": "add", "l": build(d - 1), "r": if d % 2 == 0 then null else build(d - 1) }
val sumN = (e: Duration | Null): Int64 => match e
  is Num => e["v"]
  is Add => sumN(e["l"]) + sumN(e["r"])
  else => 0
print(sumN(build(5)))
print(build(2))
"#);
    assert_eq!(
        output,
        vec![
            r#"8"#,
            r#"{"k": "add", "l": {"k": "add", "l": {"k": "num", "v": 1}, "r": {"k": "num", "v": 1}}, "r": null}"#,
        ]
    );
}

#[test]
fn test_sum_field_read_on_narrowed_sub_union() {
    // #223 review: an un-narrowed read through a local narrowed to a sub-union (the `else` of
    // `is Num`) only considers the sub-union's variants; a non-nullable result never gets a Null arm.
    let output = run_rc_strict(r#"import { print } from "std/io"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "w": Int32, "x": Ex }
type Add = { "k": "add", "w": Int32, "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
val wOf = (e: Ex) =>
  return match e
    is Num => 0
    else => e["w"]
val n: Ex = { "k": "num", "v": 1 }
print(wOf({ "k": "add", "w": 5, "l": n, "r": n }))
print(wOf({ "k": "neg", "w": 3, "x": n }))
print(wOf(n))
"#);
    assert_eq!(output, vec!["5", "3", "0"]);
}

#[test]
fn test_sum_of_imported_self_alias_variant_records() {
    // #223 review: `type E = A | B` built from records imported from another module (`B` holds its
    // own `B | Null`), and through a re-alias (`type B2 = B`). The slot's record is resolved as the
    // enclosing variant (no name lookup that may miss an imported alias), so `fromJson`, literals and
    // walks never put a box in the sealed slot. Built twice (cold, then from `.lin-cache`).
    let dir = std::env::temp_dir().join(format!("lin_sum_imported_self_alias_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("lib.lin"), "export type A = { \"k\": \"a\", \"v\": Int64 }\nexport type B = { \"k\": \"b\", \"x\": Int64, \"c\": B | Null }\n").unwrap();
    std::fs::write(dir.join("main.lin"), r#"import { print } from "std/io"
import { fromJson } from "std/json"
import { A, B } from "lib"
type E = A | B
val walk = (b: B | Null, acc: Int64): Int64 => match b
  is B => walk(b["c"], acc + b["x"])
  else => acc
val tot = (e: E): Int64 => match e
  is A => e["v"]
  is B => walk(e["c"], e["x"])
val p = E.fromJson({ "k": "b", "x": 1, "c": { "k": "b", "x": 2, "c": { "k": "b", "x": 3, "c": null } } })
match p
  is Error => print("error")
  else =>
    print(p)
    print(tot(p))
val q: E = { "k": "b", "x": 4, "c": { "k": "b", "x": 5, "c": null } }
print(q)
print(tot(q))
type B2 = B
type E2 = A | B2
val r = E2.fromJson({ "k": "b", "x": 1, "c": { "k": "b", "x": 2, "c": null } })
print(r)
"#).unwrap();
    let bin = dir.join("mainbin");
    for round in 0..2 {
        let b = lin_cmd()
            .env("LIN_VERIFY_RC", "strict")
            .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()])
            .output()
            .expect("failed to invoke lin");
        assert!(b.status.success(), "build {round} failed: {}", String::from_utf8_lossy(&b.stderr));
        let out = std::process::Command::new(&bin).output().expect("run");
        assert!(out.status.success(), "round {round}: {}", String::from_utf8_lossy(&out.stderr));
        let lines: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.to_string()).collect();
        assert_eq!(
            lines,
            vec![
                r#"{"k": "b", "x": 1, "c": {"k": "b", "x": 2, "c": {"k": "b", "x": 3, "c": null}}}"#,
                "6",
                r#"{"k": "b", "x": 4, "c": {"k": "b", "x": 5, "c": null}}"#,
                "9",
                r#"{"k": "b", "x": 1, "c": {"k": "b", "x": 2, "c": null}}"#,
            ],
            "round {round}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_nullable_sumnode_values() {
    // Issue #87 stage 1 (PERFORMANCE.md § Nullable sums): an `S | Null` value (S an eligible sum) is a raw nullable
    // `*SumNode`. Params, returns, `if`/`match` results, `==`, `var`s, arrays, map reads, record
    // fields, AnyVal round trips, tail calls, closures and generics. The `fromJson` line printed `100`
    // before #159 / PERFORMANCE.md § Nullable sums (the narrowed boxed result was read as a node).
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { fromJson } from "std/json"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
val ev = (e: Ex): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
val evN = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
  else => 100
val evN2 = (e: Ex | Null): Int32 => if e == null then 200 else ev(e)
val pick = (b: Boolean, e: Ex): Ex | Null => if b then e else null
val pick2 = (n: Int32, e: Ex): Ex | Null => match n
  is 0 => null
  is 1 => e
  else => { "k": "num", "v": n }
val chain = (e: Ex | Null, acc: Int32): Int32 => match e
  is Neg => chain(e["x"], acc + 1)
  is Num => acc + e["v"]
  else => acc
val t: Ex = { "k": "add", "l": { "k": "num", "v": 3 }, "r": { "k": "neg", "x": { "k": "num", "v": 1 } } }
print(evN(t))
print(evN(null))
print(evN2(t))
print(evN2(null))
val a = pick(true, t)
val b = pick(false, t)
print(a)
print(b)
print(toString(a))
print(a == null)
print(b == null)
print(a != null)
print(a == t)
print(a == b)
print(evN(pick2(0, t)))
print(evN(pick2(1, t)))
print(evN(pick2(7, t)))
print(pick2(7, t))
var v: Ex | Null = null
print(v)
v = t
print(evN(v))
v = { "k": "num", "v": 9 }
print(evN(v))
v = null
print(evN(v))
val xs: (Ex | Null)[] = [t, null, pick(true, t)]
print(xs)
var ys: (Ex | Null)[] = []
ys.push(a)
ys.push(b)
print(ys)
print(length(ys))
print(evN(xs[0]) + evN(xs[1]))
var m: { String: Ex } = {}
m["t"] = t
val got = m["t"]
print(got)
print(evN(got))
print(evN(m["missing"]))
type Box = { "e": Ex | Null, "n": Int32 }
val bx: Box = { "e": a, "n": 1 }
val by: Box = { "e": null, "n": 2 }
print(bx)
print(by)
print(evN(bx["e"]) + evN(by["e"]))
val any: AnyVal = a
print(any)
val back = Ex.fromJson(any)
match back
  is Error => print("err")
  else => print(evN(back))
val deep: Ex = { "k": "neg", "x": { "k": "neg", "x": { "k": "neg", "x": { "k": "num", "v": 5 } } } }
print(chain(deep, 0))
print(chain(null, 0))
val f = (e: Ex | Null): Ex | Null => e
print(evN(f(a)))
print(evN(f(null)))
val g = (x: Int32): Ex | Null =>
  val n: Ex = { "k": "num", "v": x }
  return if x > 0 then n else null
print(evN(g(5)) + evN(g(0)))
var cap: Ex | Null = null
val setCap = (e: Ex) =>
  cap = e
setCap(t)
print(evN(cap))
val id = <T>(x: T): T => x
print(evN(id(a)))
print(evN(id(b)))
"#);
    assert_eq!(
        output,
        vec![
            "2",
            "100",
            "2",
            "200",
            "{\"k\": \"add\", \"l\": {\"k\": \"num\", \"v\": 3}, \"r\": {\"k\": \"neg\", \"x\": {\"k\": \"num\", \"v\": 1}}}",
            "null",
            "{\"k\": \"add\", \"l\": {\"k\": \"num\", \"v\": 3}, \"r\": {\"k\": \"neg\", \"x\": {\"k\": \"num\", \"v\": 1}}}",
            "false",
            "true",
            "true",
            "true",
            "false",
            "100",
            "2",
            "7",
            "{\"k\": \"num\", \"v\": 7}",
            "null",
            "2",
            "9",
            "100",
            "[{\"k\": \"add\", \"l\": {\"k\": \"num\", \"v\": 3}, \"r\": {\"k\": \"neg\", \"x\": {\"k\": \"num\", \"v\": 1}}}, null, {\"k\": \"add\", \"l\": {\"k\": \"num\", \"v\": 3}, \"r\": {\"k\": \"neg\", \"x\": {\"k\": \"num\", \"v\": 1}}}]",
            "[{\"k\": \"add\", \"l\": {\"k\": \"num\", \"v\": 3}, \"r\": {\"k\": \"neg\", \"x\": {\"k\": \"num\", \"v\": 1}}}, null]",
            "2",
            "102",
            "{\"k\": \"add\", \"l\": {\"k\": \"num\", \"v\": 3}, \"r\": {\"k\": \"neg\", \"x\": {\"k\": \"num\", \"v\": 1}}}",
            "2",
            "100",
            "{\"e\": {\"k\": \"add\", \"l\": {\"k\": \"num\", \"v\": 3}, \"r\": {\"k\": \"neg\", \"x\": {\"k\": \"num\", \"v\": 1}}}, \"n\": 1}",
            "{\"e\": null, \"n\": 2}",
            "102",
            "{\"k\": \"add\", \"l\": {\"k\": \"num\", \"v\": 3}, \"r\": {\"k\": \"neg\", \"x\": {\"k\": \"num\", \"v\": 1}}}",
            "2",
            "8",
            "0",
            "2",
            "100",
            "105",
            "2",
            "2",
            "100",
        ]
    );
}

#[test]
fn test_nullable_sumnode_combinators_and_boundaries() {
    // PERFORMANCE.md § Nullable sums: `S | Null` elements through the iterator combinators (boxed closure ABI), a
    // string interpolation, a typed `S | Null` map, a TCO accumulator, a tail-recursive walk over
    // child reads, and a module-level `S | Null` var narrowed inside a closure. `firstK(t)` printed
    // `{}` before.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { for, map, filter, reduce, while } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
val ev = (e: Ex): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
val evN = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
  else => 100
val pick = (b: Boolean, e: Ex): Ex | Null => if b then e else null
val t: Ex = { "k": "add", "l": { "k": "num", "v": 3 }, "r": { "k": "neg", "x": { "k": "num", "v": 1 } } }
val xs: (Ex | Null)[] = [t, null, pick(true, t), { "k": "num", "v": 4 }]
xs.for(x => print(evN(x)))
print(xs.map(x => evN(x)))
print(length(xs.filter(x => x != null)))
print(xs.reduce(0, (acc, x) => acc + evN(x)))
val firstK = (e: Ex | Null): String => match e
  is Null => "none"
  else => toString(e)
print(firstK(null))
print(firstK(t))
val kind = (e: Ex | Null): String => match e
  is Num => "num"
  is Neg => "neg"
  is Add => "add"
  else => "null"
print(kind(t))
print(kind(null))
print(kind(xs[3]))
val m: { String: Ex | Null } = { "a": t, "b": null }
print(evN(m["a"]) + evN(m["b"]) + evN(m["c"]))
val s: String = "value: ${pick(true, t)} / ${pick(false, t)}"
print(s)
val mkNum = (n: Int32): Ex => { "k": "num", "v": n }
val e2: Ex | Null = if length(xs) > 2 then mkNum(42) else null
print(evN(e2))
val loop = (n: Int32, acc: Ex | Null): Int32 => if n == 0 then evN(acc) else loop(n - 1, { "k": "neg", "x": { "k": "num", "v": n } })
print(loop(1000, null))
val walk = (e: Ex | Null, acc: Int32): Int32 => match e
  is Neg => walk(e["x"], acc + 1)
  is Add => walk(e["l"], acc + 10)
  else => acc
print(walk(t, 0))
var cur: Ex | Null = t
var steps = 0
while(() =>
  match cur
    is Add => cur = cur["r"]
    is Neg => cur = cur["x"]
    else => cur = null
  steps = steps + 1
  return cur != null
)
print(steps)
"#);
    assert_eq!(
        output,
        vec![
            "2",
            "100",
            "2",
            "4",
            "[2, 100, 2, 4]",
            "3",
            "108",
            "none",
            "{\"k\": \"add\", \"l\": {\"k\": \"num\", \"v\": 3}, \"r\": {\"k\": \"neg\", \"x\": {\"k\": \"num\", \"v\": 1}}}",
            "add",
            "null",
            "num",
            "202",
            "value: {\"k\": \"add\", \"l\": {\"k\": \"num\", \"v\": 3}, \"r\": {\"k\": \"neg\", \"x\": {\"k\": \"num\", \"v\": 1}}} / null",
            "42",
            "-1",
            "10",
            "3",
        ]
    );
}

#[test]
fn test_nullable_sumnode_sub_union_narrowing() {
    // PERFORMANCE.md § Nullable sums: variant tags are positional, so `S | Null` narrowed to a SUB-union (`A | B` of
    // `A | B | C`) is a real re-projection, not a pointer reinterpretation. (A boxed-union read
    // printed `-1 -1` for the first two before.)
    let output = run_rc_strict(r#"import { print } from "std/io"
import { for } from "std/iter"
type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "w": Int32 }
type C = { "k": "c", "s": String }
type S = A | B | C
type AB = A | B
val ab = (o: AB | Null): Int32 => match o
  is A => o["v"]
  is B => 100 + o["w"]
  else => 0 - 1
val route = (e: S | Null): Int32 => match e
  is C => 7
  is Null => 0
  else => ab(e)
val xs: S[] = [{ "k": "a", "v": 1 }, { "k": "b", "w": 2 }, { "k": "c", "s": "z" }]
xs.for(x => print(route(x)))
print(route(null))
"#);
    assert_eq!(output, vec!["1", "102", "7", "0"]);
}

#[test]
fn test_recursive_sub_union_param_issue_163() {
    // #163: an `Ex` value narrowed to `Neg | Add` and passed to an `Op` param was handed over as the
    // wrong representation ("non-exhaustive match" at runtime); through an `Op | Null` param the
    // projector recursed with `Op`'s layout into `Ex` children. The `Op | Null` match with
    // `is Null` + variant arms also type-checks now (the `Null` member no longer hides the
    // discriminant from the exhaustiveness check).
    let output = run_rc_strict(&format!(r#"import {{ print }} from "std/io"
{SUB_UNION_163_PRELUDE}val opS = (o: Op): Int32 => match o
  is Neg => 1000 + ev(o["x"])
  is Add => 2000 + ev(o["l"])
val opN = (o: Op | Null): Int32 => match o
  is Null => 0
  is Neg => 1000 + ev(o["x"])
  is Add => 2000 + ev(o["l"])
val route = (e: Ex): Int32 => match e
  is Num => e["v"]
  else => opS(e)
val routeN = (e: Ex): Int32 => match e
  is Num => e["v"]
  else => opN(e)
val t: Ex = {{ "k": "add", "l": {{ "k": "num", "v": 3 }}, "r": {{ "k": "neg", "x": {{ "k": "num", "v": 1 }} }} }}
val n: Ex = {{ "k": "neg", "x": t }}
print(route(t))
print(routeN(t))
print(route(n))
print(routeN(n))
print(route({{ "k": "num", "v": 9 }}))
print(opN(null))
"#));
    assert_eq!(output, vec!["2003", "2003", "1002", "1002", "9", "0"]);
}

#[test]
fn test_recursive_sub_union_narrowed_merge_and_nested_match() {
    // #163: a narrowed sub-union value flowing into a match / if MERGE (`else => e` into an
    // `Op | Null` result) kept the raw `Ex` node under the sub-union's static type (no conversion
    // at the merge). The same held for a NON-recursive sum: `B | C` of `A | B | C` read `B` as `C`
    // (tags are positional). A nested match on the narrowed value and a call back into the full
    // sum (`else => 1 + kids(e)`) reuse the `Ex` node directly.
    let output = run_rc_strict(&format!(r#"import {{ print }} from "std/io"
import {{ for }} from "std/iter"
{SUB_UNION_163_PRELUDE}val toOp = (e: Ex): Op | Null => match e
  is Num => null
  else => e
val showPick = (e: Ex): Int32 =>
  val o: Op | Null = match e
    is Num => null
    else => e
  return match o
    is Null => 0 - 1
    else => evOp(o)
val nest = (e: Ex): Int32 => match e
  is Num => e["v"]
  else => match e
    is Neg => 0 - nest(e["x"])
    is Add => nest(e["l"]) + nest(e["r"])
val size = (e: Ex): Int32 => match e
  is Num => 1
  else => 1 + kids(e)
val kids = (e: Ex): Int32 => match e
  is Num => 0
  is Neg => size(e["x"])
  is Add => size(e["l"]) + size(e["r"])
val es: Ex[] = [{{ "k": "num", "v": 4 }}, {{ "k": "neg", "x": {{ "k": "num", "v": 5 }} }}, {{ "k": "add", "l": {{ "k": "num", "v": 6 }}, "r": {{ "k": "num", "v": 7 }} }}]
es.for(e => print(match toOp(e)
  is Null => "null"
  is Neg => "neg"
  is Add => "add"))
es.for(e => print(showPick(e)))
es.for(e => print("${{nest(e)}} ${{size(e)}}"))
type A = {{ "k": "a", "v": Int32 }}
type B = {{ "k": "b", "w": Int32 }}
type C = {{ "k": "c", "s": String }}
type S = A | B | C
type BC = B | C
val toBC = (e: S): BC | Null => match e
  is A => null
  else => e
val xs: S[] = [{{ "k": "a", "v": 1 }}, {{ "k": "b", "w": 2 }}, {{ "k": "c", "s": "z" }}]
xs.for(x => print(match toBC(x)
  is Null => "null"
  is B => "B"
  is C => "C"))
"#));
    assert_eq!(
        output,
        vec!["null", "neg", "add", "-1", "-5", "13", "4 1", "-5 2", "13 3", "null", "B", "C"]
    );
}

#[test]
fn test_recursive_sub_union_in_arrays_and_maps() {
    // #163: sub-union values stored into an `Op[]` / `{ String: Op }` and read back, printed,
    // compared and walked through their `Ex` children.
    let output = run_rc_strict(&format!(r#"import {{ print }} from "std/io"
import {{ for, map }} from "std/iter"
import {{ push }} from "std/array"
{SUB_UNION_163_PRELUDE}val kids = (o: Op): Ex[] => match o
  is Neg => [o["x"]]
  is Add => [o["l"], o["r"]]
val deep: Ex = {{ "k": "add", "l": {{ "k": "neg", "x": {{ "k": "add", "l": {{ "k": "num", "v": 5 }}, "r": {{ "k": "neg", "x": {{ "k": "num", "v": 2 }} }} }} }}, "r": {{ "k": "add", "l": {{ "k": "num", "v": 10 }}, "r": {{ "k": "num", "v": 20 }} }} }}
val ops: Op[] = []
val es: Ex[] = [deep, {{ "k": "num", "v": 1 }}, {{ "k": "neg", "x": {{ "k": "num", "v": 4 }} }}]
es.for(e => match e
  is Num => null
  else => ops.push(e))
print(ops.map(x => evOp(x)))
print(ops[1])
ops.for(x => kids(x).for(k => print(ev(k))))
val m: {{ String: Op }} = {{ "a": {{ "k": "neg", "x": {{ "k": "num", "v": 7 }} }} }}
m["b"] = {{ "k": "add", "l": deep, "r": deep }}
es.for(e => match e
  is Num => null
  else => m["e"] = e)
val ma = m["a"]
print(match ma
  is Null => 0
  else => evOp(ma))
val mb = m["b"]
print(match mb
  is Null => 0
  else => evOp(mb))
val me = m["e"]
print(match me
  is Null => 0
  else => evOp(me))
val lit: Op = {{ "k": "add", "l": {{ "k": "neg", "x": {{ "k": "num", "v": 3 }} }}, "r": {{ "k": "num", "v": 9 }} }}
print(evOp(lit))
print(lit)
print(lit == {{ "k": "add", "l": {{ "k": "neg", "x": {{ "k": "num", "v": 3 }} }}, "r": {{ "k": "num", "v": 9 }} }})
print(lit == ops[0])
"#));
    assert_eq!(
        output,
        vec![
            "[27, -4]",
            r#"{"k": "neg", "x": {"k": "num", "v": 4}}"#,
            "-3",
            "30",
            "4",
            "-7",
            "54",
            "-4",
            "6",
            r#"{"k": "add", "l": {"k": "neg", "x": {"k": "num", "v": 3}}, "r": {"k": "num", "v": 9}}"#,
            "true",
            "false",
        ]
    );
}

#[test]
fn test_recursive_sub_union_from_json() {
    // #163: `Op.fromJson` decodes into the sub-union with `Ex` children (a `num` at the top is
    // not an `Op`).
    let output = run_rc_strict(&format!(r#"import {{ print }} from "std/io"
import {{ fromJson }} from "std/json"
{SUB_UNION_163_PRELUDE}val raw: AnyVal = {{ "k": "add", "l": {{ "k": "neg", "x": {{ "k": "add", "l": {{ "k": "num", "v": 1 }}, "r": {{ "k": "num", "v": 2 }} }} }}, "r": {{ "k": "num", "v": 100 }} }}
val j = Op.fromJson(raw)
print(match j
  is Error => 0 - 1
  else => evOp(j))
val rawNeg: AnyVal = {{ "k": "neg", "x": {{ "k": "neg", "x": {{ "k": "num", "v": 8 }} }} }}
val jn = Op.fromJson(rawNeg)
print(match jn
  is Error => 0 - 1
  else => evOp(jn))
val rawBad: AnyVal = {{ "k": "num", "v": 1 }}
print(match Op.fromJson(rawBad)
  is Error => "err"
  else => "ok")
"#));
    assert_eq!(output, vec!["97", "8", "err"]);
}

#[test]
fn test_recursive_sub_union_deep_trees() {
    // #163 at depth: a 4-level literal through `Op` / `Op | Null`, and a built tree of depth 12
    // (4095 `add` nodes) whose every `add` subtree is routed through the sub-union.
    let output = run_rc_strict_mem_capped(&format!(r#"import {{ print }} from "std/io"
{SUB_UNION_163_PRELUDE}val opN = (o: Op | Null): Int32 => match o
  is Null => 0
  else => evOp(o)
val walk = (e: Ex): Int32 => match e
  is Num => e["v"]
  else => walkOp(e)
val walkOp = (o: Op): Int32 => match o
  is Neg => 0 - walk(o["x"])
  is Add => walk(o["l"]) + walk(o["r"])
val routeN = (e: Ex): Int32 => match e
  is Num => e["v"]
  else => opN(e)
val mkNeg = (x: Ex): Ex => {{ "k": "neg", "x": x }}
val build = (d: Int32): Ex => if d == 0 then {{ "k": "num", "v": 1 }} else {{ "k": "add", "l": build(d - 1), "r": build(d - 1) }}
val d4: Ex = {{ "k": "neg", "x": {{ "k": "add", "l": {{ "k": "neg", "x": {{ "k": "add", "l": {{ "k": "num", "v": 2 }}, "r": {{ "k": "neg", "x": {{ "k": "num", "v": 9 }} }} }} }}, "r": {{ "k": "num", "v": 4 }} }} }}
print(walk(d4))
print(routeN(d4))
print(routeN(mkNeg(d4)))
val big = build(12)
print(walk(big))
print(routeN(big))
print(walk(mkNeg(big)))
"#));
    assert_eq!(output, vec!["-11", "-11", "11", "4096", "4096", "-4096"]);
}

#[test]
fn test_recursive_sub_union_bound_then_forward_call_two_modules() {
    // #215 review: a BOXED narrowed sub-union (`val o = e` in the `else` arm) passed to a forward /
    // mutually recursive callee whose signature still names `Named("Ex")` is converted against the
    // callee's DECLARED `Ex` param, never by the alias name alone: an imported module defines its
    // own, differently laid out `Ex` (and a sum `Val`), so a by-name registry lookup was ambiguous
    // or picked the foreign layout.
    let dir = std::env::temp_dir().join(format!("lin_sub_union_two_mods_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("other.lin"), r#"type Lit = { "k": "lit", "n": Int64 }
type Neg = { "k": "neg", "x": Ex }
type Mul = { "k": "mul", "a": Ex, "b": Ex, "w": Int64 }
type Ex = Lit | Mul | Neg
type VA = { "t": "a", "n": Int32 }
type VB = { "t": "b", "next": Val }
type Val = VA | VB
val evO = (e: Ex): Int64 => match e
  is Lit => e["n"]
  is Neg => 0 - evO(e["x"])
  is Mul => evO(e["a"]) * evO(e["b"]) + e["w"]
val depth = (v: Val): Int32 => match v
  is VA => v["n"]
  is VB => 1 + depth(v["next"])
export val otherTotal = (d: Int32): Int64 =>
  val e: Ex = { "k": "mul", "a": { "k": "lit", "n": 6 }, "b": { "k": "neg", "x": { "k": "lit", "n": 7 } }, "w": d }
  val v: Val = { "t": "b", "next": { "t": "b", "next": { "t": "a", "n": d } } }
  return evO(e) + depth(v)
"#).unwrap();
    std::fs::write(dir.join("main.lin"), r#"import { print } from "std/io"
import { otherTotal } from "other"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
type Leaf = { "t": "leaf", "s": String }
type Wrap = { "t": "wrap", "inner": Val, "f": (Int32) => Int32 }
type Pair = { "t": "pair", "a": Val, "b": Val }
type Val = Leaf | Wrap | Pair
val size = (e: Ex): Int32 => match e
  is Num => 1
  else =>
    val o = e
    1 + kids(o)
val kids = (e: Ex): Int32 => match e
  is Num => 0
  is Neg => size(e["x"])
  is Add => size(e["l"]) + size(e["r"])
val name = (v: Val): String => match v
  is Leaf => v["s"]
  else =>
    val w = v
    "w(${inner(w)})"
val inner = (v: Val): String => match v
  is Wrap => name(v["inner"])
  is Pair => "${name(v["a"])},${name(v["b"])}"
  else => "?"
val t: Ex = { "k": "add", "l": { "k": "num", "v": 3 }, "r": { "k": "neg", "x": { "k": "num", "v": 1 } } }
print(size(t))
val v: Val = { "t": "wrap", "inner": { "t": "pair", "a": { "t": "leaf", "s": "x" }, "b": { "t": "leaf", "s": "y" } }, "f": (n: Int32): Int32 => n }
print(name(v))
print(otherTotal(5))
"#).unwrap();
    let bin = dir.join("mainbin");
    let b = lin_cmd()
        .env("LIN_VERIFY_RC", "strict")
        .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin");
    assert!(b.status.success(), "build failed: {}", String::from_utf8_lossy(&b.stderr));
    let out = std::process::Command::new(&bin).output().expect("run");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "binary failed: {}", String::from_utf8_lossy(&out.stderr));
    let lines: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.to_string()).collect();
    assert_eq!(lines, vec!["4", "w(w(x,y))", "-30"]);
}

#[test]
fn test_nullable_sumnode_layout_mismatch_projects() {
    // #162 review: two sums with the same discriminants but a different variant payload layout are
    // NOT the same node layout — the `W` value is re-projected into `N | Null` (it printed 99).
    let output = run_rc_strict(r#"import { print } from "std/io"
type A1 = { "k": "a", "x": Int64, "v": Int32 }
type A2 = { "k": "a", "v": Int32 }
type B = { "k": "b", "w": Int32 }
type W = A1 | B
type N = A2 | B
val f = (n: N | Null): Int32 => match n
  is A2 => n["v"]
  is B => n["w"]
  else => 0
val w: W = { "k": "a", "x": 99, "v": 7 }
print(f(w))
val wb: W = { "k": "b", "w": 5 }
print(f(wb))
"#);
    assert_eq!(output, vec!["7", "5"]);
}

#[test]
fn test_nullable_sumnode_recursive_sub_union_does_not_crash() {
    // #162 review / #163: a recursive sub-union (`Neg | Add` narrowed out of `Ex`) keeps `Named("Ex")`
    // children, so projecting into it recursed until the stack overflowed. The narrowed value is now
    // a boxed union (PERFORMANCE.md § Nullable sums) and `Op | Null` is the declared alias's own layout, whose
    // children are `Ex` nodes, so the values are right too.
    let output = run_rc_strict(r#"import { print } from "std/io"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
type Op = Neg | Add
val ev = (e: Ex): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
val opN = (o: Op | Null): Int32 => match o
  is Neg => 1000 + ev(o["x"])
  is Add => 2000 + ev(o["l"])
  else => 0
val route = (e: Ex | Null): Int32 => match e
  is Num => e["v"]
  is Null => 0 - 1
  else => opN(e)
val t: Ex = { "k": "add", "l": { "k": "num", "v": 3 }, "r": { "k": "neg", "x": { "k": "num", "v": 1 } } }
val n: Ex = { "k": "neg", "x": { "k": "num", "v": 7 } }
print(route(t))
print(route(n))
print(route(null))
print(route({ "k": "num", "v": 5 }))
"#);
    assert_eq!(output, vec!["2003", "1007", "-1", "5"]);
}

#[test]
fn test_sum_projector_reads_packed_child_of_boxed_literal() {
    // A sum literal built boxed (`{ "k": "two", "l": acc, "r": { … } }` as a tail-call arg) and then
    // projected to a SumNode: its `l` slot holds a still-packed node (TAG_SUMNODE), which the projector
    // unboxed and read as a map (heap-buffer-overflow). It now tag-dispatches.
    let output = run_rc_strict(r#"import { print } from "std/io"
type Num = { "k": "num", "v": Int32 }
type Two = { "k": "two", "l": Ex, "r": Ex }
type Ex = Num | Two
val walk = (e: Ex, left: Boolean, acc: Int32): Int32 => match e
  is Two => 0 + walk(if left then e["l"] else e["r"], !left, acc + 1)
  is Num => acc + e["v"]
val mk = (n: Int32, acc: Ex): Ex => if n == 0 then acc else mk(n - 1, { "k": "two", "l": acc, "r": { "k": "num", "v": n } })
print(walk(mk(6, { "k": "num", "v": 1 }), true, 0))
"#);
    assert_eq!(
        output,
        vec![
            r#"4"#,
        ]
    );
}

#[test]
fn test_array_of_packed_records_in_union_slots_outlives_source() {
    // PR #70 review: the array must own its +1 on a packed record element after the source dies.
    let output = run_rc_strict(r#"import { print } from "std/io"
type P = { "v": Int32, "s": String }
val mk = (): (P | String)[] =>
  val p: P = { "v": 1, "s": "q" }
  val a: (P | String)[] = [p, "x"]
  return a
val a = mk()
print(a)
val mk2 = (n: Int32): (P | Null)[] =>
  val p: P = { "v": n, "s": "q" }
  val pn: P | Null = p
  return [pn, null]
val b = mk2(5)
print(b)
"#);
    assert_eq!(
        output,
        vec![r#"[{"v": 1, "s": "q"}, "x"]"#, r#"[{"v": 5, "s": "q"}, null]"#]
    );
}

#[test]
fn test_int_key_literal_against_map_or_record_union_picks_map() {
    // A non-string-keyed literal against `{ Int32: V } | Record` is checked against the Map
    // variant — never directed at the (all-optional) record variant, which rejects int keys.
    let output = run(r#"import { print } from "std/io"
type Opts = { "name": String | Null }
val o: { Int32: String } | Opts = { 1: "a" }
print(o)
val p: Opts | { Int32: String } = { 2: "b" }
print(p)
val f = (x: { Int32: String } | Opts) => x
print(f({ 3: "c" }))
"#);
    assert_eq!(output, vec![r#"{"1": "a"}"#, r#"{"2": "b"}"#, r#"{"3": "c"}"#]);
}

#[test]
fn test_string_keyed_literal_against_map_or_anyval_union() {
    // The map-variant route applies only when the union's other variants are Null/Never; with an
    // `AnyVal` variant the literal is left to inference + compat (it is a valid AnyVal).
    let output = run(r#"import { print } from "std/io"
val x: { String: Int32 } | AnyVal = { "a": "s" }
print(x)
val y: { String: Int32 } | Null = { "a": 1 }
print(y)
"#);
    assert_eq!(output, vec![r#"{"a": "s"}"#, r#"{"a": 1}"#]);
}

#[test]
fn test_range_for_fusion_no_tagged_array() {
    // `range(a, b).for(f)` must FUSE into a native i32 counter loop (no heap range array, no
    // `lin_array_get_tagged` per element). The 2-arg `range` export from `std/iter` is overloaded
    // (ADR-014), so its import slot carries the mangled symbol `std_iter_range$Int32_Int32_NN` —
    // `range_for_bounds` must strip the `$...` suffix before checking the trailing export name.
    let ir = build_ir(r#"
import { range, for } from "std/iter"
import { toString } from "std/string"
import { print } from "std/io"
val sum_range = (a: Int32, b: Int32): Int32 =>
  val acc = [0]
  range(a, b).for(i =>
    acc[0] = acc[0] + i)
  return acc[0]
print(toString(sum_range(0, 5)))
"#);
    // Scope the check to `sum_range` — the stdlib's own `for$Int32` and `rangeFill` bodies
    // legitimately use `lin_array_get_tagged`; we only care about our fused loop.
    let func = ir_function(&ir, "sum_range");
    assert!(
        !func.contains("@lin_array_get_tagged"),
        "range(a,b).for(f) must fuse to a native i32 counter loop — \
         no lin_array_get_tagged in sum_range:\n{func}"
    );
    assert!(
        !func.contains("std_iter_range$"),
        "range(a,b).for(f) must fuse — no materialized range array call in sum_range:\n{func}"
    );
    // Confirm the fused loop structure IS present.
    assert!(
        func.contains("range_for_header"),
        "expected a fused range_for_header block in sum_range:\n{func}"
    );
}

#[test]
fn test_flat_producer_specs_read_flat_not_tagged() {
    // `is_provably_flat_producer` must recognise overloaded / monomorphized flat producers so a
    // downstream combinator reads their result with flat scalar reads (`lin_flat_array_get_*`), not
    // `lin_array_get_tagged` + unbox. Two distinct resolution paths, both previously missed:
    //  - `range().map()`: the `range` base is an ADR-014 overload whose `import_fn_slots` symbol
    //    carries a `$Int32_Int32_NN` suffix — the trailing-name match must strip `$…` first.
    //  - `arrayAllocateFilled()`: a monomorphized `std/array` generic that resolves via
    //    `global_fn_slots` (rehomed local spec) — tagged as a flat-producer spec at module pre-scan.
    let ir = build_ir(r#"
import { range, map, for } from "std/iter"
import { arrayAllocateFilled } from "std/array"
import { toString } from "std/string"
import { print } from "std/io"
val use_range_map = (n: Int32): Int32 =>
  val acc = [0]
  range(0, n).map(i => i * 2).for(i => acc[0] = acc[0] + i)
  return acc[0]
val use_alloc = (n: Int32): Int32 =>
  val acc = [0]
  arrayAllocateFilled(n, 1).for(i => acc[0] = acc[0] + i)
  return acc[0]
print(toString(use_range_map(5) + use_alloc(5)))
"#);
    for f in ["use_range_map", "use_alloc"] {
        let func = ir_function(&ir, f);
        assert!(
            !func.contains("@lin_array_get_tagged"),
            "{f}: a flat-producer result must read flat, not via lin_array_get_tagged:\n{func}"
        );
    }
}

// ---------------------------------------------------------------------------
// Scalar-scrutinee match dispatch: native integer compares, no tagged boxing.
// ---------------------------------------------------------------------------
// A `match` whose scrutinee is a raw scalar (Int*/UInt*/Float*/Boolean) and whose arms are all
// scalar literals used to box the scrutinee AND every arm literal into heap `TaggedVal*`s and
// dispatch through the opaque `lin_tagged_eq` runtime call — one box + one call per arm. That is
// what made the integer-literal-union enum idiom (`type Weekday = 0 | 1 | … | 6`) cost ~216 ns per
// narrowing match. `lower_match`'s `scrutinee_needs_boxing` now leaves such a scrutinee unboxed and
// the literal-pattern arm emits a native `icmp`. Tag-dispatching patterns (`is T`, object/array
// shapes, `has { … }`) and genuinely-union scrutinees MUST keep the tagged path — pinned below.

#[test]
fn test_scalar_match_literal_union_result_uses_native_compare() {
    // The exact regression shape: the match RESULT type is an integer-literal union, and the
    // scrutinee is a user function call (the case that used to defeat every heuristic). The
    // dispatch must be native integer compares regardless of the result type.
    let ir = build_ir(r#"
import { print } from "std/io"
import { toString } from "std/string"
type W = 0 | 1 | 2
val id = (a: Int64): Int64 => a
export val q1 = (n: Int64): W => match n
  is 0 => 0
  is 1 => 1
  else => 2
export val q2 = (n: Int64): W => match n % 3
  is 0 => 0
  is 1 => 1
  else => 2
export val q3 = (n: Int64): W => match id(n)
  is 0 => 0
  is 1 => 1
  else => 2
export val q4 = (n: Int64): W =>
  val v: Int64 = id(n)
  return match v
    is 0 => 0
    is 1 => 1
    else => 2
print("${q1(1).toString()}${q2(1).toString()}${q3(1).toString()}${q4(1).toString()}")
"#);
    for name in ["q1", "q2", "q3", "q4"] {
        let f = ir_function(&ir, name);
        assert!(
            !f.contains("@lin_tagged_eq"),
            "@{name}: scalar-scrutinee literal match must dispatch on native icmp, not lin_tagged_eq:\n{f}"
        );
        // The scrutinee and each arm literal must not be heap-boxed for the compare. (An
        // `lin_box_int32` for the literal-union RESULT value is a separate, legitimate concern —
        // it is the union return representation — so assert on the i64 scrutinee box specifically
        // plus the total box count staying at the 3 arm results.)
        assert!(
            !f.contains("@lin_box_int64"),
            "@{name}: the Int64 scrutinee must not be boxed for the match dispatch:\n{f}"
        );
        assert!(
            f.matches("@lin_box_int32").count() <= 3,
            "@{name}: expected at most 3 lin_box_int32 (one per arm RESULT, the union return \
             representation) — extra boxes mean the arm literals are being boxed for dispatch:\n{f}"
        );
    }
}

#[test]
fn test_tagged_scrutinee_keeps_tagged_dispatch() {
    // The other side of the gate: a genuinely BOXED scrutinee (a `String | Int32` union) must keep
    // using tag dispatch, while an object pattern over a typed record reads the field slot. Both the
    // emitted IR shape and the observable narrowing are pinned.
    let src = r#"
import { print } from "std/io"
type Shape = { "kind": String, "n": Int32 }
export val tagged = (v: String | Int32): String =>
  return match v
    is "hi" => "str-hi"
    is 7 => "int-7"
    is String => "str"
    else => "int"
export val shape = (s: Shape): String =>
  return match s
    is { "kind": "a" } => "A"
    is { "kind": "b" } => "B"
    else => "?"
print("${tagged("hi")} ${tagged(7)} ${tagged("yo")} ${tagged(9)}")
print("${shape({ "kind": "a", "n": 1 })}${shape({ "kind": "b", "n": 1 })}${shape({ "kind": "z", "n": 1 })}")
"#;
    let ir = build_ir(src);
    let tagged = ir_function(&ir, "tagged");
    assert!(
        tagged.contains("@lin_tagged_eq"),
        "a String|Int32 union scrutinee must still dispatch through lin_tagged_eq:\n{tagged}"
    );
    let shape = ir_function(&ir, "shape");
    assert!(
        !shape.contains("@lin_value_field_is_str") && !shape.contains("@lin_box_") && !shape.contains("@lin_tagged_eq"),
        "a typed record's literal field is compared where it is:\n{shape}"
    );
    let out = run(src);
    assert_eq!(out, vec!["str-hi int-7 str int", "AB?"]);
}

#[test]
fn test_literal_union_narrowing_match_has_no_tagged_dispatch() {
    // `stdlib/datetime.lin`'s `weekday` shape, the real-world motivation: an `Int64` arithmetic
    // result narrowed to a literal-union enum. It used to emit 7x lin_box_int32 + 6x lin_tagged_eq.
    let ir = build_ir(r#"
import { print } from "std/io"
import { toString } from "std/string"
type Weekday = 0 | 1 | 2 | 3 | 4 | 5 | 6
val floorMod = (a: Int64, b: Int64): Int64 => ((a % b) + b) % b
export val weekdayOf = (epochDay: Int64): Weekday =>
  return match floorMod(epochDay + 4i64, 7i64)
    is 0 => 0
    is 1 => 1
    is 2 => 2
    is 3 => 3
    is 4 => 4
    is 5 => 5
    else => 6
print(weekdayOf(0i64).toString())
"#);
    let f = ir_function(&ir, "weekdayOf");
    assert!(
        !f.contains("@lin_tagged_eq"),
        "literal-union narrowing must dispatch on native icmp:\n{f}"
    );
    assert!(
        !f.contains("@lin_box_int64"),
        "the Int64 scrutinee must not be boxed for the match dispatch:\n{f}"
    );
}

#[test]
fn test_scalar_match_cross_family_literal_matches_tagged_semantics() {
    // The native-compare fast path `Coerce`s the arm literal to the scrutinee's type before the
    // `icmp`/`fcmp`. A LOSSY coercion silently turns a non-equal pair into an equal one, so
    // `native_eq_lit` admits a literal only when that coercion is exact FOR THAT VALUE. These are
    // the cases where a type-level-only gate got it wrong; every expected value here is what the
    // boxed `lin_tagged_eq` path (i.e. master, before the fast path existed) produces.
    //
    // Observable OUTPUT is the assertion, deliberately: the IR-shape assertions in the tests above
    // pass whether or not the compare is correct, so they cannot catch a miscompile here.
    let out = run(r#"
import { print } from "std/io"
import { toString } from "std/string"
val id = (a: Int64): Int64 => a
val fid = (a: Float64): Float64 => a
val uid = (a: UInt8): UInt8 => a
val f32id = (a: Float32): Float32 => a

// t1: Int64 scrutinee vs a NON-INTEGRAL float literal. Truncation toward zero would make
// `1 == 1.5` true. Cross-numeric equality compares by value (spec 3.4) so there is no match.
val t1 = (n: Int64): Int64 =>
  return match id(n)
    is 1.5 => 111
    else => 999
// t2: Int64 scrutinee vs an INTEGRAL float literal. `1 == 1.0` IS true by value.
val t2 = (n: Int64): Int64 =>
  return match id(n)
    is 1.0 => 111
    else => 999
// t3/t4: the mirror shape, a Float64 scrutinee against an integer literal.
val t3 = (x: Float64): Int64 =>
  return match fid(x)
    is 1 => 111
    else => 999
// t5: UInt8 scrutinee vs a literal at the top of its range. Exact, stays on the fast path.
val t5 = (n: UInt8): Int64 =>
  return match uid(n)
    is 255 => 111
    else => 999
// t7: UInt8 scrutinee vs an OUT-OF-RANGE literal. Truncating 300 to u8 gives 44, which would
// wrongly match a scrutinee holding 44. The checker accepts this program.
val t7 = (n: UInt8): Int64 =>
  return match uid(n)
    is 300 => 111
    else => 999
// t6: Float32 scrutinee vs a Float64 literal NOT representable in f32. `fptrunc` would round the
// literal to the scrutinee's own value and wrongly match; the tagged path widens the scrutinee.
val t6 = (x: Float32): Int64 =>
  return match f32id(x)
    is 0.1 => 111
    else => 999
// t6b: the same shape with a literal that DOES round-trip through f32, which must still match.
val t6b = (x: Float32): Int64 =>
  return match f32id(x)
    is 0.5 => 111
    else => 999
val tenth: Float32 = 0.1
val half: Float32 = 0.5
print("t1=${t1(1).toString()} t2=${t2(1).toString()} t3=${t3(1.0).toString()} t4=${t3(1.5).toString()} t5=${t5(255).toString()}")
print("t6=${t6(tenth).toString()} t6b=${t6b(half).toString()} t7a=${t7(44).toString()} t7b=${t7(255).toString()}")
"#);
    assert_eq!(
        out,
        vec![
            // t1: 1 != 1.5. t2: 1 == 1.0. t3: 1.0 == 1. t4: 1.5 != 1. t5: 255 == 255.
            "t1=999 t2=111 t3=111 t4=999 t5=111",
            // t6: 0.1f32 != 0.1f64. t6b: 0.5f32 == 0.5f64. t7a: 44 != 300. t7b: 255 != 300.
            "t6=999 t6b=111 t7a=999 t7b=999",
        ]
    );
}

// A discriminated sum read back from a `{ String: Expr }` map is `Expr | Null`; after the
// `is Null` arm the `else` arm passes it to a sum-typed parameter, which must project the boxed
// read rather than treat the box as a node.
#[test]
fn test_sum_type_map_read_narrowed_by_null_arm() {
    let out = run(r#"
import { print } from "std/io"
type Num = { "kind": "num", "value": Int32 }
type Bin = { "kind": "op", "left": Expr, "right": Expr }
type Expr = Num | Bin
val num = (v: Int32): Expr => { "kind": "num", "value": v }
val bin = (l: Expr, r: Expr): Expr => { "kind": "op", "left": l, "right": r }
val ev = (e: Expr): Int32 =>
  return match e
    is Num => e["value"]
    is Bin => ev(e["left"]) + ev(e["right"])
var m: { String: Expr } = {}
m["a"] = bin(num(3), num(4))
val missing = m["b"]
val r1 = match missing
  is Null => -1
  else => ev(missing)
val present = m["a"]
val r2 = match present
  is Null => -1
  else => ev(present)
print(r1)
print(r2)
"#);
    assert_eq!(out, vec!["-1", "7"]);
}

#[test]
fn test_anyval_in_union_alias_fixed_and_record_not_assignable_to_concrete() {
    for src in [
        "val a: (AnyVal | Null)[] = [\"s\"]\nval z: (Int64 | Null)[] = a\n",
        "val a: [AnyVal, AnyVal] = [\"s\", \"t\"]\nval z: Int64[] = a\n",
        "val a: [AnyVal, AnyVal] = [\"s\", \"t\"]\nval z: [Int64, Int64] = a\n",
        "type A = { \"q\": AnyVal }\ntype B = { \"q\": Int64 }\nval a: A = { \"q\": \"s\" }\nval z: B = a\n",
        "type Dyn = AnyVal\nval a: Dyn[] = [\"s\"]\nval z: Int64[] = a\n",
    ] {
        let err = run_expect_err(&format!("import {{ print }} from \"std/io\"\n{src}print(1)\n"));
        assert!(err.contains("Expected type"), "expected rejection for:\n{src}\ngot: {err}");
    }
}

#[test]
fn test_union_with_array_arm_int_key_on_map_value() {
    let output = run_rc_strict(r#"import { print } from "std/io"
val f = (o: Int32[] | { Int32: Int32 }, k: AnyVal): AnyVal => o[k]
val m: { Int32: Int32 } = { 1: 5 }
val a: Int32[] = [7, 8]
print("${ f(a, 1) }")
print("${ f(m, 1) }")
print("${ f(m, 2) }")
"#);
    assert_eq!(output, vec!["8", "5", "null"]);
}

#[test]
fn test_union_array_or_int_map_with_concrete_key() {
    let output = run_rc_strict(r#"import { print } from "std/io"
val f = (o: Int32[] | { Int32: Int32 }, k: Int32): AnyVal => o[k]
val m: { Int32: Int32 } = { 1: 5 }
val a: Int32[] = [7, 8]
print("${ f(m, 1) }")
print("${ f(a, 1) }")
print("${ f(m, 9) }")
"#);
    assert_eq!(output, vec!["5", "8", "null"]);
}

#[test]
fn test_nested_literal_in_recursive_record_array_field() {
    // Issue #104: a record literal nested in a recursive record's array field must be built like
    // the bind-first path, not as `null`.
    let output = run_rc_strict(r#"import { print } from "std/io"
type N = { "v": String, "kids": N[] }
val t: N = { "v": "a", "kids": [{ "v": "b", "kids": [{ "v": "c", "kids": [] }] }] }
print(t)
val k = t["kids"][0]
print(k["v"])
print(k["kids"][0]["v"])
val c: N = { "v": "c", "kids": [] }
val b: N = { "v": "b", "kids": [c] }
print(t == { "v": "a", "kids": [b] })
"#);
    assert_eq!(
        output,
        vec![
            r#"{"v": "a", "kids": [{"v": "b", "kids": [{"v": "c", "kids": []}]}]}"#,
            "b",
            "c",
            "true",
        ]
    );
}

#[test]
fn test_sum_and_recursive_record_values_in_map_literal() {
    // Issue #105: sum-type values in a map literal printed garbage; a recursive record read back
    // from a map lost its child (`"l": {}`) and compared unequal.
    let output = run_rc_strict(r#"import { print } from "std/io"
type Shape = { "kind": "circle", "r": Float64 } | { "kind": "rect", "w": Float64 }
val s: Shape = { "kind": "circle", "r": 1.5 }
val m: { String: Shape } = { "a": s }
print(m)
val m1: { String: Shape } = {}
m1["a"] = s
print(m1 == m)
type T = { "v": Int32, "l": T | Null }
val t: T = { "v": 1, "l": { "v": 2, "l": { "v": 3, "l": null } } }
val m2: { String: T } = { "a": t }
print(m2["a"] == t)
print(m2["a"])
val m3: { String: T } = {}
m3["a"] = t
print(m3["a"] == t)
print(m3["a"])
"#);
    assert_eq!(
        output,
        vec![
            r#"{"a": {"kind": "circle", "r": 1.5}}"#,
            "true",
            "true",
            r#"{"v": 1, "l": {"v": 2, "l": {"v": 3, "l": null}}}"#,
            "true",
            r#"{"v": 1, "l": {"v": 2, "l": {"v": 3, "l": null}}}"#,
        ]
    );
}

#[test]
fn test_has_arms_refutable_variant_only_warns() {
    // Spec §12.6: a `has` arm that names the variant's discriminant but is refutable (so the
    // variant is not provably covered) only warns.
    let (ok, output) = check_source("type R = { \"type\": \"a\", \"v\": Int32 } | { \"type\": \"b\", \"w\": String }\nval f = (r: R): String =>\n  return match r\n    has { \"type\": \"a\", \"v\": 5 } => \"a\"\n    has { \"type\": \"b\", w } => w\n");
    assert!(ok, "should warn only, got: {output}");
}

#[test]
fn test_discriminant_arm_binding_unknown_or_nullable_key_not_covering() {
    for src in [
        // `w` is not a field of variant "a"
        "type R = { \"type\": \"a\", \"v\": Int32 } | { \"type\": \"b\", \"w\": String }\nval f = (r: R): String =>\n  return match r\n    is { \"type\": \"a\", w } => \"a\"\n    is { \"type\": \"b\", w } => w\n",
    ] {
        let (ok, output) = check_source(src);
        assert!(!ok && output.contains("non-exhaustive"), "expected error for:\n{src}\ngot: {output}");
    }
}

#[test]
fn test_recursive_record_projection_outer_reference_and_union_alias() {
    // PR #122 review: a `Named(n) | Null` field must be rebuilt with record `n`'s fields, not the
    // fields of whatever record is being projected (outer reference), and a union-alias nullable
    // field must keep working.
    let output = run_rc_strict(r#"import { print } from "std/io"
type T = { "v": Int32, "c": { "w": Int32, "up": T | Null } }
val inner: T = { "v": 1, "c": { "w": 2, "up": null } }
val t: T = { "v": 5, "c": { "w": 6, "up": inner } }
val m: { String: T } = { "a": t }
print(m["a"] == t)
print(m["a"])
type E = { "kind": "leaf", "n": Int32 } | { "kind": "node", "next": E | Null }
type R = { "v": Int32, "e": E | Null }
val leaf: E = { "kind": "leaf", "n": 4 }
val nd: E = { "kind": "node", "next": leaf }
val r: R = { "v": 1, "e": nd }
val mr: { String: R } = { "k": r }
print(mr["k"] == r)
print(mr["k"])
"#);
    assert_eq!(
        output,
        vec![
            "true",
            r#"{"v": 5, "c": {"w": 6, "up": {"v": 1, "c": {"w": 2, "up": null}}}}"#,
            "true",
            r#"{"v": 1, "e": {"kind": "node", "next": {"kind": "leaf", "n": 4}}}"#,
        ]
    );
}

#[test]
fn test_recursive_record_projection_with_debug_info() {
    // PR #122 review: the generated projection helper must not inherit the caller's DILocation
    // (the LLVM verifier rejects a `!dbg` pointing at another subprogram). Project a recursive
    // record read from a map in two different functions under `--debug`.
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    fs::write(&src_path, r#"import { print } from "std/io"
type T = { "v": Int32, "l": T | Null }
val t: T = { "v": 1, "l": { "v": 2, "l": { "v": 3, "l": null } } }
val m: { String: T } = { "a": t }
val first = (k: String): Int32 =>
  val x = m[k]
  return if x == null then 0 else x["v"]
val second = (k: String): Int32 =>
  val y = m[k]
  print(y)
  return 1
print(first("a"))
print(second("a"))
"#).unwrap();
    let compile = lin_cmd()
        .env("LIN_VERIFY_RC", "strict")
        .args(["build", "--debug", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary — run `cargo build -p lin` first");
    let _ = fs::remove_file(&src_path);
    assert!(compile.status.success(), "debug build failed:\nstderr: {}", String::from_utf8_lossy(&compile.stderr));
    let out = std::process::Command::new(&bin_path).output().expect("failed to run binary");
    let _ = fs::remove_file(&bin_path);
    assert!(out.status.success(), "binary failed: {}", String::from_utf8_lossy(&out.stderr));
    let lines: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.to_string()).collect();
    assert_eq!(
        lines,
        vec![
            "1",
            r#"{"v": 1, "l": {"v": 2, "l": {"v": 3, "l": null}}}"#,
            "1",
        ]
    );
}

#[test]
fn test_mutually_recursive_records_all_operations() {
    // Issue #125: a record field typed `B | Null` (B recursing back to A, or a non-recursive nullable
    // record) was boxed verbatim as a raw struct pointer when a record was materialized into a map
    // (`m[k] = a`). Covers a 2-cycle (A <-> B) and a 3-cycle (P -> Q -> R -> P): literal and
    // bind-first construction, print, `==`, map / array store + read-back, AnyVal round-trip, depth 3+.
    let output = run_rc_strict(r#"import { print } from "std/io"
type A = { "x": Int32, "b": B | Null }
type B = { "y": Int32, "a": A | Null }
val a: A = { "x": 1, "b": { "y": 2, "a": null } }
print(a)
val b0: B = { "y": 4, "a": null }
val a1: A = { "x": 3, "b": b0 }
print(a1)
val m: { String: A } = {}
m["k"] = a
print(m)
print(m["k"])
print(m["k"] == a)
print(m["k"] == a1)
val arr: A[] = [a, a1]
print(arr)
print(arr[1])
print(arr[0] == a)
val deep: A = { "x": 1, "b": { "y": 2, "a": { "x": 3, "b": { "y": 4, "a": null } } } }
print(deep)
val md: { String: A } = { "d": deep }
print(md["d"])
print(md["d"] == deep)
val j: AnyVal = deep
print(j)
match j
  is A =>
    print(j == deep)
    print(j)
  else => print("no match A")
type P = { "p": Int32, "q": Q | Null }
type Q = { "q": Int32, "r": R | Null }
type R = { "r": Int32, "p": P | Null }
val p: P = { "p": 1, "q": { "q": 2, "r": { "r": 3, "p": { "p": 4, "q": null } } } }
print(p)
val mp: { String: P } = {}
mp["k"] = p
print(mp)
print(mp["k"] == p)
val ap: P[] = [p]
print(ap)
print(ap[0] == p)
val jp: AnyVal = p
print(jp)
match jp
  is P =>
    print(jp == p)
    print(jp)
  else => print("no match P")
"#);
    assert_eq!(
        output,
        vec![
            r#"{"x": 1, "b": {"y": 2, "a": null}}"#,
            r#"{"x": 3, "b": {"y": 4, "a": null}}"#,
            r#"{"k": {"x": 1, "b": {"y": 2, "a": null}}}"#,
            r#"{"x": 1, "b": {"y": 2, "a": null}}"#,
            r#"true"#,
            r#"false"#,
            r#"[{"x": 1, "b": {"y": 2, "a": null}}, {"x": 3, "b": {"y": 4, "a": null}}]"#,
            r#"{"x": 3, "b": {"y": 4, "a": null}}"#,
            r#"true"#,
            r#"{"x": 1, "b": {"y": 2, "a": {"x": 3, "b": {"y": 4, "a": null}}}}"#,
            r#"{"x": 1, "b": {"y": 2, "a": {"x": 3, "b": {"y": 4, "a": null}}}}"#,
            r#"true"#,
            r#"{"x": 1, "b": {"y": 2, "a": {"x": 3, "b": {"y": 4, "a": null}}}}"#,
            r#"true"#,
            r#"{"x": 1, "b": {"y": 2, "a": {"x": 3, "b": {"y": 4, "a": null}}}}"#,
            r#"{"p": 1, "q": {"q": 2, "r": {"r": 3, "p": {"p": 4, "q": null}}}}"#,
            r#"{"k": {"p": 1, "q": {"q": 2, "r": {"r": 3, "p": {"p": 4, "q": null}}}}}"#,
            r#"true"#,
            r#"[{"p": 1, "q": {"q": 2, "r": {"r": 3, "p": {"p": 4, "q": null}}}}]"#,
            r#"true"#,
            r#"{"p": 1, "q": {"q": 2, "r": {"r": 3, "p": {"p": 4, "q": null}}}}"#,
            r#"true"#,
            r#"{"p": 1, "q": {"q": 2, "r": {"r": 3, "p": {"p": 4, "q": null}}}}"#,
        ]
    );
}

#[test]
fn test_sumnode_null_suite_passes() {
    // #167: this suite once returned a bare assertion from `test(...)` bodies instead of an
    // `Assertion[]`, so `std/test` indexed a record as if it were an array (heap-buffer-overflow
    // under ASan in `lin_array_get_tagged`). It must pass, and stay ASan-clean.
    let out = lin_cmd()
        .args(["test", workspace_root().join("crates/lin/tests/sumnode_null").to_str().unwrap()])
        .current_dir(workspace_root())
        .output()
        .expect("failed to invoke lin test - run `cargo build -p lin` first");
    assert!(
        out.status.success(),
        "sumnode_null suite failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn test_recursive_map_alias_index() {
    // Issue #97: indexing a directly recursive map alias must not treat `Tree | Null` as a raw
    // nullable sealed-record pointer.
    let output = run_rc_strict(r#"import { print } from "std/io"
type Tree = { String: Tree }
val t: Tree = { "a": { "b": {} }, "c": {} }
print(t["a"])
print(t["a"]["b"])
print(t["a"]["b"]["z"])
print(t["zz"])
type ITree = { Int32: ITree }
val it: ITree = { 1: { 2: {} } }
print(it[1])
print(it[1][2])
print(it[5])
type Node = { "v": Int32, "kids": { Int32: Node } }
val n: Node = { "v": 1, "kids": { 7: { "v": 2, "kids": {} } } }
print(n["kids"][7]["v"])
"#);
    assert_eq!(
        output,
        vec![r#"{"b": {}}"#, "{}", "null", "null", r#"{"2": {}}"#, "{}", "null", "2"]
    );
}

#[test]
fn test_non_recursive_nullable_field_record_in_string_map() {
    // #130: a non-recursive `{ "i": { "z": Int32 } | Null }` stored into `{ String: O }` and read back.
    let output = run_rc_strict(r#"import { print } from "std/io"
type O = { "i": { "z": Int32 } | Null }
val a: O = { "i": { "z": 3 } }
val n: O = { "i": null }
val m: { String: O } = {}
m["a"] = a
m["n"] = n
print(m["a"])
print(m["n"])
print(m["a"]["i"])
print(m["n"]["i"])
"#);
    assert_eq!(
        output,
        vec![
            r#"{"i": {"z": 3}}"#,
            r#"{"i": null}"#,
            r#"{"z": 3}"#,
            "null",
        ]
    );
}

#[test]
fn test_anyval_literal_is_tagged_dynamic_store_works() {
    // #154: a fresh array literal flowing into an AnyVal var/val, return, `AnyVal[]` element or
    // `{ String: AnyVal }` value is built tagged, so a non-number store just works. Block / if /
    // match tails are covered too.
    let output = run_rc_strict(r#"import { print } from "std/io"
val g = (): AnyVal => [1, 2]
val h = (): AnyVal[] => [[1, 2], [3]]
val gb = (b: Boolean): AnyVal => if b then [1, 2] else [3, 4]
val gm = (b: Boolean): AnyVal =>
  return match b
    is true => [1, 2]
    else => [3]
var j: AnyVal = [1, 2]
j[0] = "s"
print(j)
val k: AnyVal = [1, 2]
k[1] = "t"
print(k)
val r = g()
r[1] = "z"
print(r)
val e: AnyVal[] = [[1, 2], [3]]
e[0][0] = "n"
print(e)
val m: { String: AnyVal } = { "a": [1, 2] }
m["a"][1] = "w"
print(m)
val n: AnyVal = [[1, 2], [3]]
n[1][0] = "d"
print(n)
val hh = h()
hh[1][0] = "r"
print(hh)
val b1 = gb(true)
b1[0] = "i"
print(b1)
val b2 = gm(true)
b2[0] = "m"
print(b2)
val bl: AnyVal =
  val q = 1
  [q, 2]
bl[0] = "blk"
print(bl)
"#);
    assert_eq!(output, vec![
        r#"["s", 2]"#,
        r#"[1, "t"]"#,
        r#"[1, "z"]"#,
        r#"[["n", 2], [3]]"#,
        r#"{"a": [1, "w"]}"#,
        r#"[[1, 2], ["d"]]"#,
        r#"[[1, 2], ["r"]]"#,
        r#"["i", 2]"#,
        r#"["m", 2]"#,
        r#"["blk", 2]"#,
    ]);
}

#[test]
fn test_fromjson_sum_narrowed_into_nullable_sum() {
    // Issue #159: `Ex.fromJson(any)` narrowed (`is Error` else-arm) into `Ex | Null` read the boxed
    // value as a SumNode, taking the `else` arm (100) instead of evaluating the tree (2).
    let output = run_rc_strict(r#"import { print } from "std/io"
import { fromJson } from "std/json"
type Num = { "k": "num", "v": Int64 }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Add
val evN = (e: Ex | Null): Int64 => match e
  is Num => e["v"]
  is Add => evN(e["l"]) + evN(e["r"])
  else => 100
val a: AnyVal = { "k": "add", "l": { "k": "num", "v": 1 }, "r": { "k": "num", "v": 1 } }
val back = Ex.fromJson(a)
val opt: Ex | Null = match back
  is Error => null
  else => back
print(evN(opt))
val kind = match opt
  is Num => 1
  is Add => 2
  else => 3
print(kind)
"#);
    assert_eq!(output, vec!["2", "2"]);
}

#[test]
fn test_sum_into_nullable_sum_mixed_phi_and_val() {
    // #161 review item 1: a 3-variant sum built from an `if` over different variant records, then
    // passed to an `Ex | Null` param and bound to an `Ex | Null` val. No double release / misread.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Num = { "k": "num", "v": Int64 }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Mul = { "k": "mul", "l": Ex, "r": Ex }
type Ex = Num | Add | Mul
val ev = (e: Ex | Null): Int64 => match e
  is Num => e["v"]
  is Add => ev(e["l"]) + ev(e["r"])
  is Mul => ev(e["l"]) * ev(e["r"])
  else => 100
val one: Ex = { "k": "num", "v": 2 }
val mk = (b: Boolean, c: Boolean): Int64 =>
  val n: Num = { "k": "num", "v": 3 }
  val a: Add = { "k": "add", "l": one, "r": one }
  val m: Mul = { "k": "mul", "l": one, "r": one }
  val x: Ex = if b then (if c then n else a) else m
  val o: Ex | Null = x
  return ev(x) + ev(o)
var t: Int64 = 0
range(0, 2000).for(i =>
  t = t + mk(i % 2 == 0, i % 3 == 0)
)
print(t)
"#);
    assert_eq!(output, vec!["15332"]);
}

#[test]
fn test_sum_map_read_and_nullable_sum_push_and_global_read() {
    // #161 review items 2-4: a `{ String: Ex }` map read narrowed past Null, `push` of an `Ex` into
    // `(Ex | Null)[]` then read back, and a top-level `var Ex | Null` read inside a closure.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { push } from "std/array"
type Num = { "k": "num", "v": Int64 }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Add
val ev = (e: Ex): Int64 => match e
  is Num => e["v"]
  is Add => ev(e["l"]) + ev(e["r"])
val m: { String: Ex } = { "k": { "k": "add", "l": { "k": "num", "v": 1 }, "r": { "k": "num", "v": 2 } } }
var opt: Ex | Null = { "k": "add", "l": { "k": "num", "v": 1 }, "r": { "k": "num", "v": 2 } }
val get = (): Int64 => match opt
  is Null => 0
  else => ev(opt)
val run = (i: Int32): Int64 =>
  val e = m["k"]
  val r = match e
    is Null => 0
    else => ev(e)
  var xs: (Ex | Null)[] = []
  val z: Ex = { "k": "num", "v": 5 }
  xs.push(z)
  xs.push(null)
  val back = xs[0]
  val q = match back
    is Num => back["v"]
    else => 0
  return r + q + get()
var t: Int64 = 0
range(0, 20000).for(i =>
  t = t + run(i)
)
print(t)
"#);
    assert_eq!(output, vec!["220000"]);
}

#[test]
fn test_recursive_record_next_arg_not_over_released() {
    // Review of #199: passing a narrowed `L | Null` child to an `L` param must not over-release the
    // parent's child (Named -> sealed coerce identity on a NullableRecord-repr value).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"

type L = { "v": Int32, "next": L | Null }
val get = (l: L) => l["v"]
val len = (l: L): Int32 =>
  val n = l["next"]
  return if n == null then get(l) else get(n) + len(n)
val cnt = (l: L, acc: Int32): Int32 =>
  val n = l["next"]
  return if n == null then acc + get(l) else cnt(n, acc + get(n))

var t = 0
range(0, 50).for(i =>
  val l: L = { "v": i, "next": { "v": 2, "next": { "v": 3, "next": null } } }
  val m = l["next"]
  t = t + len(l) + cnt(l, 0)
  if m != null then t = t + get(m) + len(m) else t = t
)
print(t)
"#);
    assert_eq!(output, vec!["1200"]);
}

/// #194: `arr[i] = <sum-typed value>` into a `Sh[]` stored a raw `*SumNode` where the boxed array
/// slot needs a materialized box (printed `true` / a pointer-as-integer, later reads crashed).
#[test]
fn test_index_store_sum_value_into_sum_array_194() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { length } from "std/array"
import { filter } from "std/iter"
type Sh = { "k": "c", "r": Int32 } | { "k": "s", "w": Int32, "h": Int32 }
val mkSh = (i: Int32): Sh => if i % 2 == 0 then { "k": "c", "r": i } else { "k": "s", "w": i, "h": 2 }
var arr: Sh[] = [mkSh(1), mkSh(2)]
arr[0] = mkSh(4)
print(arr)
arr[1] = { "k": "c", "r": 9 }
print(arr)
val x = mkSh(6)
arr[0] = x
print(arr)
arr[1] = mkSh(3)
print(arr)
print(x)
print(arr.filter(s => s["k"] == "c").length())
"#);
    assert_eq!(output, vec![
        r#"[{"k": "c", "r": 4}, {"k": "c", "r": 2}]"#,
        r#"[{"k": "c", "r": 4}, {"k": "c", "r": 9}]"#,
        r#"[{"k": "c", "r": 6}, {"k": "c", "r": 9}]"#,
        r#"[{"k": "c", "r": 6}, {"k": "s", "w": 3, "h": 2}]"#,
        r#"{"k": "c", "r": 6}"#,
        "1",
    ]);
}

/// #177: object-pattern destructuring of a recursive sum's child fields bound an unresolved type
/// variable, so the child was handed on as a boxed value instead of the `*SumNode` it is.
#[test]
fn test_object_pattern_recursive_sum_fields_177() {
    let output = run_rc_strict(r#"import { print } from "std/io"
type Expr = { "k": "num", "n": Int32 } | { "k": "add", "l": Expr, "r": Expr } | { "k": "neg", "e": Expr }
val ev = (e: Expr): Int32 =>
  return match e
    is { "k": "num", "n": n } => n
    is { "k": "add", "l": l, "r": r } => ev(l) + ev(r)
    is { "k": "neg", "e": inner } => 0 - ev(inner)
val show = (e: Expr): String =>
  return match e
    is { "k": "num", "n": n } => "${n}"
    is { "k": "add", "l": l, "r": r } => "(${show(l)} + ${show(r)})"
    is { "k": "neg", "e": inner } => "-${show(inner)}"
val t: Expr = { "k": "add", "l": { "k": "num", "n": 10 }, "r": { "k": "neg", "e": { "k": "add", "l": { "k": "num", "n": 3 }, "r": { "k": "num", "n": 4 } } } }
print(ev(t))
print(show(t))
type Num = { "k": "num", "n": Int32 }
type Add = { "k": "add", "l": E2, "r": E2 }
type E2 = Num | Add
val ev3 = (e: E2): Int32 =>
  return match e
    is { "k": "add", "l": l, "r": r } => ev3(l) + ev3(r)
    else => 1
val x: E2 = { "k": "add", "l": { "k": "num", "n": 1 }, "r": { "k": "num", "n": 2 } }
print(ev3(x))
"#);
    assert_eq!(output, vec!["3", "(10 + -(3 + 4))", "2"]);
}

/// #181: a recursive record with a non-sealable sibling field (`label: String | Null`) was built as
/// a packed literal with a boxed child where the raw sealed child pointer belongs; reading or
/// printing the child (incl. via `fromJson`, with an omitted optional field) crashed.
#[test]
fn test_recursive_record_nullable_sibling_field_181() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { fromJson } from "std/json"
type Node = { "v": Int32, "next": Node | Null, "label": String | Null }
val j: AnyVal = { "v": 1, "label": "a", "next": { "v": 2, "next": null } }
val n = Node.fromJson(j)
match n
  is Error => print("e2")
  is Node =>
    print(n["v"])
    print(n["label"])
    print(n["next"])
val lit: Node = { "v": 1, "label": "a", "next": { "v": 2, "label": "b", "next": null } }
print(lit)
print(lit["next"])
type SN = { "v": Int32, "next": SN | Null }
val sl: SN = { "v": 1, "next": { "v": 2, "next": null } }
print(sl)
print(sl["next"])
"#);
    assert_eq!(output, vec![
        "1",
        "a",
        // A record with a nullable field is a packed struct (stage 7): it prints every declared
        // field, in declaration order, with an omitted nullable field as `null`.
        r#"{"v": 2, "next": null, "label": null}"#,
        r#"{"v": 1, "next": {"v": 2, "next": null, "label": "b"}, "label": "a"}"#,
        r#"{"v": 2, "next": null, "label": "b"}"#,
        r#"{"v": 1, "next": {"v": 2, "next": null}}"#,
        r#"{"v": 2, "next": null}"#,
    ]);
}

/// PR #203 review: a boxed value coerced into a self-recursive `T | Null` slot, tuple / map stores
/// of sum values, and `unique` over a sealed-record array.
#[test]
fn test_recursive_nullable_slot_tuple_map_sum_stores_unique_sealed() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { unique } from "std/array"
import { for, range } from "std/iter"
type SN = { "v": Int32, "next": SN | Null }
val j: AnyVal = { "v": 1, "next": { "v": 2, "next": null } }
val x: SN | Null = if j is SN then j else null
print(x)
val mk = (b: Boolean): AnyVal => if b then { "v": 3, "next": null } else null
range(0, 3).for(i =>
  val made = mk(i % 2 == 0)
  val y: SN | Null = if made is SN then made else null
  print(y)
  val tail = mk(true)
  val o: SN = { "v": i, "next": if tail is SN then tail else null }
  print(o)
)
type Sh = { "k": "c", "r": Int32 } | { "k": "s", "w": Int32, "h": Int32 }
val mkSh = (i: Int32): Sh => if i % 2 == 0 then { "k": "c", "r": i } else { "k": "s", "w": i, "h": 2 }
var m: { String: Sh } = { "a": mkSh(1) }
m["a"] = mkSh(4)
m["b"] = mkSh(3)
print(m["a"])
print(m["b"])
var t: [Sh, Int32] = [mkSh(1), 5]
t[0] = mkSh(2)
print(t)
type P = { "n": String, "a": Int32 }
val ps: P[] = [{ "n": "x", "a": 3 }, { "n": "x", "a": 3 }, { "n": "y", "a": 4 }]
print(ps.unique())
"#);
    assert_eq!(output, vec![
        r#"{"v": 1, "next": {"v": 2, "next": null}}"#,
        r#"{"v": 3, "next": null}"#,
        r#"{"v": 0, "next": {"v": 3, "next": null}}"#,
        "null",
        r#"{"v": 1, "next": {"v": 3, "next": null}}"#,
        r#"{"v": 3, "next": null}"#,
        r#"{"v": 2, "next": {"v": 3, "next": null}}"#,
        r#"{"k": "c", "r": 4}"#,
        r#"{"k": "s", "w": 3, "h": 2}"#,
        r#"[{"k": "c", "r": 2}, 5]"#,
        r#"[{"n": "x", "a": 3}, {"n": "y", "a": 4}]"#,
    ]);
}

/// PR #203 review: an object pattern whose field has a union type in one variant and another type
/// in a second variant must bind a FLATTENED union.
#[test]
fn test_object_pattern_union_field_type_flattened() {
    let output = run_rc_strict(r#"import { print } from "std/io"
type A = { "k": "a", "v": Int32 | Null }
type B = { "k": "b", "v": String }
type AB = A | B
val f = (e: AB): String =>
  return match e
    is { "v": v } => "${v}"
    else => "none"
print(f({ "k": "a", "v": 5 }))
print(f({ "k": "b", "v": "s" }))
print(f({ "k": "a", "v": null }))
"#);
    assert_eq!(output, vec!["5", "s", "null"]);
}

// #208: a `Node | Null` field of a recursive record that is NOT sealable (second nullable scalar
// field) is a boxed value, not a raw nullable sealed pointer.
#[test]
fn test_unsealable_recursive_record_nullable_self_field_issue_208() {
    let out = run_rc_strict(r#"import { print } from "std/io"
type Node = { "v": Int32, "next": Node | Null, "w": Int32 | Null }
val mk = (): Node => { "v": 1, "next": { "v": 2, "next": { "v": 3, "next": null, "w": 9 }, "w": null }, "w": null }
val f = (m: Node | Null): Int32 =>
  return match m
    is Null => 0
    else => m["v"]
val walk = (m: Node | Null): Int32 =>
  return match m
    is Null => 0
    else => m["v"] + walk(m["next"])
val n = mk()
print(f(n))
print(f(null))
print(f(n["next"]))
print(walk(n))
val nx = n["next"]
match nx
  is Null => print("no next")
  else => print(nx["v"])
print(f(n["next"]["next"]["next"]))
"#);
    assert_eq!(out, vec!["1", "0", "2", "6", "2", "0"]);
}

#[test]
fn test_nullable_record_array_element_param_and_recursive_is_issue_187() {
    // Symptom B: a `(P | Null)[]` element read into a `P | Null` parameter.
    // Symptom A: `match is Node` over a recursive `Node | Null` is a null test, not a schema walk
    // (it used to be O(n) per step, so this 8000-node walk took seconds and 100k nodes overflowed).
    let output = run_rc_strict(r#"import { print } from "std/io"
import { push } from "std/array"
import { toString } from "std/string"
type P = { "x": Int64, "y": Int64 }
val items: (P | Null)[] = [null, { "x": 1, "y": 2 }]
val score = (p: P | Null): Int64 =>
  return match p
    is P => p["x"] + p["y"]
    else => 1
print(toString(score(items[1])))
print(toString(score(items[0])))
items.push({ "x": 5, "y": 6 })
print(toString(score(items[2])))
type Node = { "v": Int64, "next": Node | Null }
val build = (n: Int64, acc: Node | Null): Node | Null =>
  return if n == 0 then
    acc
  else
    build(n - 1, { "v": n, "next": acc })
val walk = (l: Node | Null, acc: Int64): Int64 =>
  return match l
    is Node => walk(l["next"], acc + l["v"])
    else => acc
print(toString(walk(build(8000, null), 0)))
val isNode = (l: Node | Null): Boolean => l is Node
print(isNode(build(3, null)))
print(isNode(null))
"#);
    assert_eq!(output, vec!["3", "1", "11", "32004000", "true", "false"]);
}

#[test]
fn test_recursive_nullable_record_stores_into_containers_pr200_review() {
    // Stores of a (resolved or self-recursive `Named | Null`) nullable record into typed array /
    // map slots box the value; boxed-repr `P | Null` values (union-object index) are cloned.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { push } from "std/array"
import { for, range } from "std/iter"
type Node = { "v": Int64, "next": Node | Null }
type Addr = { "city": String }
type NP = { "a": Addr | Null, "n": Int32 }
type E = { "err": String }
val n: Node | Null = { "v": 1, "next": { "v": 2, "next": null } }
var l: (Node | Null)[] = [null, null]
l[0] = n
l[1] = n["next"]
print(l)
var m: { String: Node | Null } = {}
m["a"] = n["next"]
m["b"] = n
print(m)
val lit: { String: Node | Null } = { "x": n, "y": null }
print(lit)
var pushed: (Node | Null)[] = []
pushed.push(n)
pushed.push(n["next"])
print(pushed)
val mk = (b: Boolean): NP | E => if b then { "a": { "city": "NYC" }, "n": 1 } else { "err": "x" }
val v = mk(true)
var arr: (Addr | Null)[] = [null, null]
range(0, 3).for(i =>
  arr[0] = v["a"]
  arr[1] = mk(false)["a"]
)
print(arr)
"#);
    assert_eq!(output, vec![
        r#"[{"v": 1, "next": {"v": 2, "next": null}}, {"v": 2, "next": null}]"#,
        r#"{"a": {"v": 2, "next": null}, "b": {"v": 1, "next": {"v": 2, "next": null}}}"#,
        r#"{"x": {"v": 1, "next": {"v": 2, "next": null}}, "y": null}"#,
        r#"[{"v": 1, "next": {"v": 2, "next": null}}, {"v": 2, "next": null}]"#,
        r#"[{"city": "NYC"}, null]"#,
    ]);
}

#[test]
fn test_recursive_sum_nullable_child_array_is_not_raw_record_pr200_review() {
    // `Tree | Null` where `Tree` is a SUM (not a sealed record) must not take the raw-record paths.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { push } from "std/array"
type Leaf = { "k": "leaf", "v": Int32 }
type Branch = { "k": "branch", "left": Tree | Null, "right": Tree | Null }
type Tree = Leaf | Branch
val t: Branch = { "k": "branch", "left": { "k": "leaf", "v": 1 }, "right": null }
val ls = [t["left"], t["right"]]
print(ls)
print(ls[0])
print(ls[1])
var xs: (Tree | Null)[] = []
xs.push(t["left"])
print(xs[0])
val f = (x: Tree | Null): Int32 =>
  return match x
    is Leaf => x["v"]
    else => 0
print(f(ls[0]))
print("${ls[0]}")
"#);
    assert_eq!(output, vec![
        r#"[{"k": "leaf", "v": 1}, null]"#,
        r#"{"k": "leaf", "v": 1}"#,
        "null",
        r#"{"k": "leaf", "v": 1}"#,
        "1",
        r#"{"k": "leaf", "v": 1}"#,
    ]);
}

/// #175 soundness: an `is <UnionAlias>` arm must NOT paper over a genuinely uncovered variant.
#[test]
fn test_is_union_alias_arm_still_requires_other_variants() {
    let err = run_expect_err(r#"import { print } from "std/io"
type A = { "r": Float64 }
type B = { "w": Float64 }
type S1 = A | B
val f = (x: S1 | Int32 | Null): String =>
  return match x
    is Null => "null"
    is S1 => "shape"
print(f(null))
"#);
    assert!(err.contains("non-exhaustive match: the following types are not covered: Int32"), "{err}");
}

/// #180: a recursive record with a second nullable field must not report its own `is Node` arm
/// as non-covering (the exact repro from the issue must type-check).
#[test]
fn test_recursive_record_two_nullable_fields_exhaustive() {
    let (ok, out) = check_source(r#"import { print } from "std/io"

type Node = { "v": Int32, "next": Node | Null, "w": Int32 | Null }

val mk = (): Node => { "v": 1, "next": { "v": 2, "next": null, "w": null }, "w": null }
val n = mk()
val nx = n["next"]
match nx
  is Null => print("no next")
  is Node => print(nx["v"])
"#);
    assert!(ok, "expected the match to type-check, got:\n{out}");
    assert!(!out.contains("non-exhaustive"), "{out}");
}

/// #180 review: `Named`/`Object` coverage must not match by bare name across modules. An imported
/// recursive `Node` is NOT covered by an `is Node` arm naming a different local `Node`.
#[test]
fn test_same_named_local_type_does_not_cover_imported_recursive_node() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_samename_{}", id));
    let _ = fs::create_dir_all(&dir);
    fs::write(dir.join("a.lin"), r#"type Node = { "v": Int32, "next": Node | Null, "w": Int32 | Null }
export val first = (): Node | Null => { "v": 1, "next": null, "w": null }
"#).unwrap();
    let main = dir.join("main.lin");
    fs::write(&main, r#"import { print } from "std/io"
import { first } from "./a"
type Node = { "s": String }
val nx = first()
match nx
  is Null => print("none")
  is Node => print("node")
"#).unwrap();
    let out = lin_cmd().args(["check", main.to_str().unwrap()]).current_dir(&ws).output().unwrap();
    let _ = fs::remove_dir_all(&dir);
    let text = format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    assert!(!out.status.success(), "expected non-exhaustive error, got:\n{text}");
    assert!(text.contains("non-exhaustive match: the following types are not covered: Node"), "{text}");
}

/// #211: a local RECURSIVE `Node` sharing its name with an imported, different recursive `Node`
/// must not count as covering the imported one (type names carry no module scope).
#[test]
fn test_same_named_recursive_local_type_does_not_cover_imported_node() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_samename_rec_{}", id));
    let _ = fs::create_dir_all(&dir);
    fs::write(dir.join("a.lin"), r#"type Node = { "v": Int32, "next": Node | Null }
export val first = (): Node => { "v": 1, "next": null }
"#).unwrap();
    let main = dir.join("main.lin");
    fs::write(&main, r#"import { print } from "std/io"
import { first } from "./a"
type Node = { "s": String, "next": Node | Null }
val nx = first()["next"]
match nx
  is Null => print("none")
  is Node => print("node")
"#).unwrap();
    let out = lin_cmd().args(["check", main.to_str().unwrap()]).current_dir(&ws).output().unwrap();
    let _ = fs::remove_dir_all(&dir);
    let text = format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    assert!(!out.status.success(), "expected non-exhaustive error, got:\n{text}");
    assert!(text.contains("non-exhaustive match: the following types are not covered: Node"), "{text}");
}

#[test]
fn test_sum_record_constructor_with_projected_child_is_balanced() {
    // Issue #204: a constructor whose recursive sum-typed field is a sealed variant record (`Num`)
    // projected into the sum's child slot. The projected child is a fresh +1 the node must take
    // OVER; the scope also released it, over-releasing the child (use-after-free under ASan /
    // valgrind, and corrupted counts). Many iterations under the cap with correct results.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
type Num = { "kind": "num", "value": Int32 }
type Neg = { "kind": "neg", "inner": Expr }
type Expr = Num | Neg
val ev = (e: Expr): Int32 =>
  return match e
    is Num => e["value"]
    is Neg => 0 - ev(e["inner"])
val mkNeg = (l: Num): Expr => { "kind": "neg", "inner": l }
var t = 0
range(0, 800000).for(i =>
  val x: Num = { "kind": "num", "value": i % 7 }
  t = t + ev(mkNeg(x))
)
print(toString(t))
"#);
    assert_eq!(output, vec!["-2399995"]);
}

/// A `Shape[]` built by literal, `push`, `map`, `filter`, `reverse`, `slice` and `fromJson` stores its sum elements keep-packed; every read-back (match, `==`, toString, JSON, spread) gives the same result as the materialised form (#591).
#[test]
fn test_sum_array_keep_packed_stores_read_back_identically() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map, filter } from "std/iter"
import { push, length, sort, slice, reverse } from "std/array"
import { fromJson, toJson } from "std/json"
type Circle = { "k": "c", "r": Float64 }
type Rect = { "k": "r", "w": Float64, "h": Float64 }
type Shape = Circle | Rect
val mk = (i: Int32): Shape => if i % 2 == 0 then { "k": "c", "r": i * 1.0 } else { "k": "r", "w": i * 1.0, "h": 2.0 }
val area = (s: Shape): Float64 =>
  return match s
    is Circle => s["r"] * s["r"] * 3.0
    is Rect => s["w"] * s["h"]
val lit: Shape[] = [mk(0), mk(1), mk(2)]
print(toString(lit))
val pushed: Shape[] = []
range(0, 4).for(i => push(pushed, mk(i)))
print(toString(pushed))
print(toString(lit == [mk(0), mk(1), mk(2)]))
print(toString(pushed[1] == mk(1)))
val mapped = range(0, 5).map(mk)
print(toString(mapped.map(area)))
val f = pushed.filter(s => area(s) > 3.0)
print(toString(f))
print(toString(reverse(pushed)))
print(toString(slice(pushed, 1, 3)))
print(toJson(pushed))
val js0 = fromJson(Shape[], pushed)
val js: Shape[] = if js0 is Error then [] else js0
print(toString(js.map(area)))
print(toString(js == pushed))
val unf = [mk(7), mk(8)].map(s => s)
print(toString(unf))
val s0 = pushed[0]
print(toString(area(s0)))
val any: AnyVal = pushed[2]
print(toString(any))
"##;
    if let Some(output) = run_rc_insert(src, true) {
        assert_eq!(
            output,
            vec![
            r##"[{"k": "c", "r": 0.0}, {"k": "r", "w": 1.0, "h": 2.0}, {"k": "c", "r": 2.0}]"##,
            r##"[{"k": "c", "r": 0.0}, {"k": "r", "w": 1.0, "h": 2.0}, {"k": "c", "r": 2.0}, {"k": "r", "w": 3.0, "h": 2.0}]"##,
            r##"true"##,
            r##"true"##,
            r##"[0.0, 2.0, 12.0, 6.0, 48.0]"##,
            r##"[{"k": "c", "r": 2.0}, {"k": "r", "w": 3.0, "h": 2.0}]"##,
            r##"[{"k": "r", "w": 3.0, "h": 2.0}, {"k": "c", "r": 2.0}, {"k": "r", "w": 1.0, "h": 2.0}, {"k": "c", "r": 0.0}]"##,
            r##"[{"k": "r", "w": 1.0, "h": 2.0}, {"k": "c", "r": 2.0}]"##,
            r##"[{"k":"c","r":0.0},{"k":"r","w":1.0,"h":2.0},{"k":"c","r":2.0},{"k":"r","w":3.0,"h":2.0}]"##,
            r##"[0.0, 2.0, 12.0, 6.0]"##,
            r##"true"##,
            r##"[{"k": "r", "w": 7.0, "h": 2.0}, {"k": "c", "r": 8.0}]"##,
            r##"0.0"##,
            r##"{"k": "c", "r": 2.0}"##,
            ]
        );
    }
}

/// A keep-packed sum element read through an `AnyVal` view (string index, object pattern, destructuring, `keys`) behaves like a materialised map (#591).
#[test]
fn test_sum_array_elements_read_through_dynamic_views() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map } from "std/iter"
import { push, length } from "std/array"
import { keys } from "std/object"
type Circle = { "k": "c", "r": Float64 }
type Rect = { "k": "r", "w": Float64, "h": Float64 }
type Shape = Circle | Rect
val mk = (i: Int32): Shape => if i % 2 == 0 then { "k": "c", "r": i * 1.0 } else { "k": "r", "w": i * 1.0, "h": 2.0 }
val pushed: Shape[] = []
range(0, 4).for(i => push(pushed, mk(i)))
val f1 = (a: AnyVal): String => toString(a[1]["k"])
print(f1(pushed))
val f2 = (a: AnyVal): String => toString(a[1]["k"])
print(f2(pushed))
val f3 = (a: AnyVal): String => toString(keys(a[1]))
print(f3(pushed))
val f4 = (a: AnyVal): String =>
  return match a[3]
    is { "k": "r", "w": w } => "rect ${toString(w)}"
    else => "other"
print(f4(pushed))
val f5 = (a: AnyVal): String =>
  return match a[3]
    is Rect => "rect"
    else => "other"
print(f5(pushed))
val f6 = (a: AnyVal): String =>
  val { k } = a[2]
  return toString(k)
print(f6(pushed))
val f7 = <T>(a: T[]): T => a[2]
print(toString(f7(pushed)))
print(toString(f7(pushed)["k"]))
val g = pushed.map((s: AnyVal) => s["k"])
print(toString(g))
val h = pushed.map(s => s["k"])
print(toString(h))
val j = { "x": pushed }
print(toString(j["x"][1]["h"]))
"##;
    if let Some(output) = run_rc_insert(src, true) {
        assert_eq!(
            output,
            vec![
            r##"r"##,
            r##"r"##,
            r##"["k", "w", "h"]"##,
            r##"rect 3.0"##,
            r##"rect"##,
            r##"c"##,
            r##"{"k": "c", "r": 2.0}"##,
            r##"c"##,
            r##"["c", "r", "c", "r"]"##,
            r##"["c", "r", "c", "r"]"##,
            r##"2.0"##,
            ]
        );
    }
}

/// Object-literal and `push`ed elements of a sum-typed array read back correctly (#591).
#[test]
fn test_sum_array_object_literal_elements_are_projected_once() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map } from "std/iter"
import { push, length } from "std/array"
type Circle = { "k": "c", "r": Float64 }
type Rect = { "k": "r", "w": Float64, "h": Float64 }
type Shape = Circle | Rect
val shapes: Shape[] = []
push(shapes, { "k": "c", "r": 1.5 })
push(shapes, { "k": "r", "w": 2.0, "h": 3.0 })
val c: Circle = { "k": "c", "r": 4.0 }
push(shapes, c)
val area = (s: Shape): Float64 =>
  return match s
    is Circle => s["r"] * s["r"] * 3.0
    is Rect => s["w"] * s["h"]
print(toString(shapes.map(area)))
print(toString(shapes))
val lit: Shape[] = [{ "k": "c", "r": 1.0 }, c, { "k": "r", "w": 1.0, "h": 5.0 }]
print(toString(lit.map(area)))
val big: Shape[] = []
range(0, 30).for(i =>
  push(big, if i % 3 == 0 then { "k": "c", "r": i * 1.0 } else { "k": "r", "w": i * 1.0, "h": 1.0 })
)
print(toString(big.map(area)))
"##;
    if let Some(output) = run_rc_insert(src, true) {
        assert_eq!(
            output,
            vec![
            r##"[6.75, 6.0, 48.0]"##,
            r##"[{"k": "c", "r": 1.5}, {"k": "r", "w": 2.0, "h": 3.0}, {"k": "c", "r": 4.0}]"##,
            r##"[3.0, 48.0, 5.0]"##,
            r##"[0.0, 1.0, 2.0, 27.0, 4.0, 5.0, 108.0, 7.0, 8.0, 243.0, 10.0, 11.0, 432.0, 13.0, 14.0, 675.0, 16.0, 17.0, 972.0, 19.0, 20.0, 1323.0, 22.0, 23.0, 1728.0, 25.0, 26.0, 2187.0, 28.0, 29.0]"##,
            ]
        );
    }
}

/// Writing a scalar field of a sum-array element through an `AnyVal` view updates the element (#591).
#[test]
fn test_sum_array_element_field_write_through_anyval_view_is_visible() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type Circle = { "k": "c", "r": Float64 }
type Rect = { "k": "r", "w": Float64, "h": Float64 }
type Shape = Circle | Rect
val mk = (i: Int32): Shape => if i % 2 == 0 then { "k": "c", "r": i * 1.0 } else { "k": "r", "w": i * 1.0, "h": 2.0 }
val pushed: Shape[] = []
push(pushed, mk(1))
val a: AnyVal = pushed
a[0]["w"] = 9.0
print(toString(pushed[0]))
print(toString(a[0]))
val area = (s: Shape): Float64 =>
  return match s
    is Circle => s["r"]
    is Rect => s["w"] * s["h"]
print(toString(area(pushed[0])))
"##;
    if let Some(output) = run_rc_insert(src, true) {
        assert_eq!(
            output,
            vec![
            r##"{"k": "r", "w": 9.0, "h": 2.0}"##,
            r##"{"k": "r", "w": 9.0, "h": 2.0}"##,
            r##"18.0"##,
            ]
        );
    }
}

/// String, array, nested-record and scalar field writes through an `AnyVal` view of a sum array are visible to typed reads (#591).
#[test]
fn test_sum_array_element_string_array_record_field_writes() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type Pt = { "x": Int32, "y": Int32 }
type Named = { "k": "n", "name": String, "tags": String[], "at": Pt, "n": Int64 }
type Plain = { "k": "p", "v": Float64 }
type Item = Named | Plain
val a: Item[] = []
val mkn = (s: String): Item => { "k": "n", "name": s, "tags": ["a", "b"], "at": { "x": 1, "y": 2 }, "n": 5i64 }
push(a, mkn("first-${toString(1)}"))
push(a, { "k": "p", "v": 1.5 })
val v: AnyVal = a
v[0]["name"] = "renamed-${toString(2)}"
v[0]["n"] = 77i64
v[0]["at"] = { "x": 10, "y": 20 }
v[0]["tags"] = ["z"]
v[1]["v"] = 2.5
print(toString(a))
val nm = (i: Item): String =>
  return match i
    is Named => "${i["name"]}/${toString(i["at"]["x"])}/${toString(i["n"])}/${toString(i["tags"])}"
    is Plain => toString(i["v"])
print(nm(a[0]))
print(nm(a[1]))
print(toString(v[0]["name"]))
print(toString(v[0]["at"]["y"]))
"##;
    if let Some(output) = run_rc_insert(src, true) {
        assert_eq!(
            output,
            vec![
            r##"[{"k": "n", "name": "renamed-2", "tags": ["z"], "at": {"x": 10, "y": 20}, "n": 77}, {"k": "p", "v": 2.5}]"##,
            r##"renamed-2/10/77/["z"]"##,
            r##"2.5"##,
            r##"renamed-2"##,
            r##"20"##,
            ]
        );
    }
}

/// `push` of a sum value that arrives boxed (read from a typed map, narrowed from `AnyVal`) into a sum array (#591).
#[test]
fn test_push_of_narrowed_sum_values_into_sum_array() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map } from "std/iter"
import { push } from "std/array"
type Circle = { "k": "c", "r": Float64 }
type Rect = { "k": "r", "w": Float64, "h": Float64 }
type Shape = Circle | Rect
val area = (s: Shape): Float64 =>
  return match s
    is Circle => s["r"]
    is Rect => s["w"] * s["h"]
val m: { String: Shape } = { "a": { "k": "c", "r": 2.0 }, "b": { "k": "r", "w": 2.0, "h": 4.0 } }
val out: Shape[] = []
val a = m["a"]
if a is Null then print("none") else push(out, a)
val b = m["b"]
match b
  is Null => print("none")
  else => push(out, b)
val cl = (x: Shape): Null =>
  push(out, x)
  null
if b is Null then print("none") else cl(b)
val any: AnyVal = m
val c = any["a"]
if c is Shape then push(out, c) else print("not")
print(toString(out.map(area)))
print(toString(out))
"##;
    if let Some(output) = run_rc_insert(src, true) {
        assert_eq!(
            output,
            vec![
            r##"[2.0, 8.0, 8.0, 2.0]"##,
            r##"[{"k": "c", "r": 2.0}, {"k": "r", "w": 2.0, "h": 4.0}, {"k": "r", "w": 2.0, "h": 4.0}, {"k": "c", "r": 2.0}]"##,
            ]
        );
    }
}

/// A recursive-child sum variant (`cons` holding a `rest: L`) is written by name through an `AnyVal`
/// view of a sum array and read back typed (#591).
#[test]
fn test_sum_array_recursive_variant_field_write_through_anyval_view() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type L = { "k": "nil" } | { "k": "cons", "v": Int32, "rest": L }
val build = (n: Int32): L => if n == 0 then { "k": "nil" } else { "k": "cons", "v": n, "rest": build(n - 1) }
val xs: L[] = []
push(xs, build(2))
push(xs, build(0))
val a: AnyVal = xs
a[0]["v"] = 42
print(toString(xs))
print(toString(a[0]["v"]))
val sum = (l: L): Int32 =>
  return match l
    is { "k": "cons", "v": v, "rest": r } => v + sum(r)
    else => 0
print(toString(sum(xs[0])))
print(toString(a[0]["rest"]["v"]))
"##;
    if let Some(output) = run_rc_insert(src, true) {
        assert_eq!(
            output,
            vec![
            r##"[{"k": "cons", "v": 42, "rest": {"k": "cons", "v": 1, "rest": {"k": "nil"}}}, {"k": "nil"}]"##,
            r##"42"##,
            r##"43"##,
            r##"1"##,
            ]
        );
    }
}

/// `hash`, `keys`, `merge`, `omit` and `mapValues` over sum-array elements viewed as `AnyVal` objects (#591).
/// The element is narrowed to the map type with `match ... is Obj` before the typed map ops: an `AnyVal` read
/// does not flow into a typed map implicitly (ADR-009/ADR-026). The narrowed value is the same sum-node
/// payload, so every op below runs over exactly the runtime shape #591 covers.
#[test]
fn test_sum_array_elements_through_hash_keys_merge_omit_map_values() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, map } from "std/iter"
import { push, length } from "std/array"
import { merge, omit, mapValues, keys } from "std/object"
import { hash } from "std/encoding"
type Circle = { "k": "c", "r": Float64 }
type Rect = { "k": "r", "w": Float64, "h": Float64 }
type Shape = Circle | Rect
type Obj = { String: AnyVal }
val mk = (i: Int32): Shape => if i % 2 == 0 then { "k": "c", "r": i * 1.0 } else { "k": "r", "w": i * 1.0, "h": 2.0 }
val a: Shape[] = []
val b: Shape[] = []
range(0, 4).for(i =>
  push(a, mk(i))
  push(b, mk(i))
)
print(toString(hash(a) == hash(b)))
print(toString(hash(a[1]) == hash(b[1])))
print(toString(hash(a[1]) == hash(b[2])))
print(toString(hash(a[0]) == hash(a[2])))
print(hash(a[1]))
val v: AnyVal = a
val raw = v[1]
val empty: Obj = {}
val e0 = match raw
  is Obj => raw
  else => empty
print(toString(hash(a[1]) == hash(e0)))
print(toString(keys(e0)))
val m = merge(e0, { "extra": 1 })
print(toString(m))
print(toString(omit(e0, ["k"])))
print(toString(mapValues(e0, x => toString(x))))
"##;
    // A circle and a rectangle hash differently, equal values hash equally whatever the storage, and the
    // key is the value itself (not an address). Run both plain and, when available, under ASan.
    let expected = vec![
        r##"true"##,
        r##"true"##,
        r##"false"##,
        r##"false"##,
        r##"o:{h:F:2,k:s:r,w:F:1}"##,
        r##"true"##,
        r##"["k", "w", "h"]"##,
        r##"{"k": "r", "w": 1.0, "h": 2.0, "extra": 1}"##,
        r##"{"w": 1.0, "h": 2.0}"##,
        r##"{"k": "r", "w": "1.0", "h": "2.0"}"##,
    ];
    assert_eq!(run(src), expected);
    if let Some(output) = run_rc_insert(src, true) {
        assert_eq!(output, expected);
    }
}

/// Nested writes through a sum child reach the shared node; a variant with an undescribable field still writes its other fields; an int-literal-union field does not overlap the next field (#591).
#[test]
fn test_sum_array_nested_writes_nullable_fields_and_int_literal_layout() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type Tree = { "k": "leaf", "n": Int32 } | { "k": "node", "n": Int32, "left": Tree, "right": Tree }
val leaf = (n: Int32): Tree => { "k": "leaf", "n": n }
val ts: Tree[] = []
push(ts, { "k": "node", "n": 1, "left": leaf(2), "right": leaf(3) })
val v: AnyVal = ts
v[0]["left"]["n"] = 9
v[0]["n"] = 7
print(toString(ts))
val total = (t: Tree): Int32 =>
  return match t
    is { "k": "node", "n": n, "left": l, "right": r } => n + total(l) + total(r)
    is { "k": "leaf", "n": n } => n
print(toString(total(ts[0])))
print(toString(v[0]["left"]["n"]))

type B = { "k": "b", "v": Int32 }
type Mid = { "k": "x", "x": Int32, "next": B | Null } | { "k": "y", "y": Int32 }
val ms: Mid[] = []
push(ms, { "k": "x", "x": 1, "next": null })
push(ms, { "k": "y", "y": 2 })
val mv: AnyVal = ms
mv[0]["x"] = 5
print(toString(ms))
val rd = (m: Mid): Int32 =>
  return match m
    is { "k": "x", "x": x } => x
    is { "k": "y", "y": y } => y
print(toString(rd(ms[0])))

type Lv = { "k": "a", "lvl": 1 | 2, "ok": Boolean } | { "k": "z" }
val ls: Lv[] = []
push(ls, { "k": "a", "lvl": 1, "ok": true })
val lv: AnyVal = ls
lv[0]["lvl"] = 2
print(toString(ls))
val rl = (l: Lv): String =>
  return match l
    is { "k": "a", "lvl": n, "ok": ok } => "${toString(n)}/${toString(ok)}"
    else => "z"
print(rl(ls[0]))
"##;
    if let Some(output) = run_rc_insert(src, true) {
        assert_eq!(
            output,
            vec![
            r##"[{"k": "node", "n": 7, "left": {"k": "leaf", "n": 9}, "right": {"k": "leaf", "n": 3}}]"##,
            r##"19"##,
            r##"9"##,
            r##"[{"k": "x", "x": 5, "next": null}, {"k": "y", "y": 2}]"##,
            r##"5"##,
            r##"[{"k": "a", "lvl": 2, "ok": true}]"##,
            r##"2/true"##,
            ]
        );
    }
}

/// AnyVal-view writes (payload field, same-value discriminant, nullable record field, sum child, nested child field) give the same result whether the sum element is packed or decoded from `fromJson` (#591).
#[test]
fn test_sum_element_writes_match_between_packed_and_decoded_storage() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { fromJson } from "std/json"
type B = { "v": Int32, "nxt": B | Null }
type T = { "k": "leaf", "n": Int32 } | { "k": "node", "n": Int32, "next": B | Null, "left": T }
val seed: AnyVal = [{ "k": "node", "n": 1, "next": { "v": 1, "nxt": null }, "left": { "k": "leaf", "n": 2 } }]
val packed: T[] = []
push(packed, { "k": "node", "n": 1, "next": { "v": 1, "nxt": null }, "left": { "k": "leaf", "n": 2 } })
val dec = fromJson(T[], seed)
val decoded: T[] = if dec is Error then [] else dec
val write = (xs: AnyVal): Null =>
  xs[0]["n"] = 5
  xs[0]["k"] = "node"
  xs[0]["next"] = { "v": 7, "nxt": null }
  xs[0]["left"] = { "k": "leaf", "n": 9 }
  xs[0]["left"]["n"] = 10
  null
write(packed)
write(decoded)
print(toString(packed))
print(toString(decoded))
print(toString(packed == decoded))
"##;
    if let Some(output) = run_rc_insert(src, true) {
        assert_eq!(
            output,
            vec![
            r##"[{"k": "node", "n": 5, "next": {"v": 7, "nxt": null}, "left": {"k": "leaf", "n": 10}}]"##,
            r##"[{"k": "node", "n": 5, "next": {"v": 7, "nxt": null}, "left": {"k": "leaf", "n": 10}}]"##,
            r##"true"##,
            ]
        );
    }
}

/// A write through a sum field of a record, and through a sum-array element, reaches the shared child node (#591).
#[test]
fn test_nested_sum_write_through_record_parent_and_array_element() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
type Tree = { "k": "leaf", "n": Int32 } | { "k": "node", "n": Int32, "left": Tree, "right": Tree }
type Holder = { "t": Tree, "id": Int32 }
val h: Holder = { "t": { "k": "node", "n": 1, "left": { "k": "leaf", "n": 2 }, "right": { "k": "leaf", "n": 3 } }, "id": 7 }
val a: AnyVal = h
a["t"]["n"] = 9
a["t"]["left"]["n"] = 20
print(toString(h))
val ts: Tree[] = []
push(ts, { "k": "node", "n": 1, "left": { "k": "leaf", "n": 2 }, "right": { "k": "leaf", "n": 3 } })
val v: AnyVal = ts
v[0]["k"] = "node"
v[0]["left"] = { "k": "leaf", "n": 5 }
print(toString(ts))
"##;
    if let Some(output) = run_rc_insert(src, true) {
        assert_eq!(
            output,
            vec![
            r##"{"t": {"k": "node", "n": 9, "left": {"k": "leaf", "n": 20}, "right": {"k": "leaf", "n": 3}}, "id": 7}"##,
            r##"[{"k": "node", "n": 1, "left": {"k": "leaf", "n": 5}, "right": {"k": "leaf", "n": 3}}]"##,
            ]
        );
    }
}

/// Adding a key to a sum element is refused with a sum-specific message (#591).
#[test]
fn test_sum_element_write_that_leaves_the_sum_type_faults() {
    let err = run_expecting_fault(r##"import { print } from "std/io"
import { push } from "std/array"
type C = { "k": "c", "r": Int32 }
type R = { "k": "r", "w": Int32 }
type S = C | R
val xs: S[] = []
push(xs, { "k": "c", "r": 1 })
val v: AnyVal = xs
v[0]["zzz"] = 5
print("after")
"##);
    assert!(err.contains("of a sum value"), "unexpected fault: {err}");
}

/// The keep-packed read path is taken for a sum whose element is built through a differently spelled
/// (inline) return type: reading 20k elements allocates nothing per read (#591).
#[test]
fn test_sum_array_reads_allocate_nothing_per_element() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { for, range } from "std/iter"
import { push } from "std/array"
type Circle = { "k": "c", "r": Float64 }
type Rect = { "k": "r", "w": Float64, "h": Float64 }
type Shape = Circle | Rect
val mk = (i: Int32): { "k": "c", "r": Float64 } | { "k": "r", "w": Float64, "h": Float64 } =>
  return if i % 2 == 0 then { "k": "c", "r": i * 1.0 } else { "k": "r", "w": i * 1.0, "h": 2.0 }
val shapes: Shape[] = []
range(0, 1000).for(i => push(shapes, mk(i)))
val area = (s: Shape): Float64 =>
  return match s
    is Circle => s["r"] * s["r"]
    is Rect => s["w"] * s["h"]
var total = 0.0
range(0, 20).for(r =>
  range(0, 1000).for(i => total = total + area(shapes[i]))
)
print(toString(total))
"##;
    let ws = workspace_root();
    let rt = leak_runtime::fresh_default_runtime().unwrap_or_else(|| ws.join("target/leakcount-runtime/debug/liblin_runtime.a"));
    if !rt.exists() {
        eprintln!("skipped: leak-count runtime not built");
        return;
    }
    let srcp = scratch("lin_leak_sumread.lin");
    let bin = scratch("lin_leak_sumread");
    fs::write(&srcp, src).unwrap();
    let compile = lin_cmd()
        .args(["build", srcp.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_RUNTIME_LIB", &rt)
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    let _ = fs::remove_file(&srcp);
    assert!(compile.status.success(), "compile failed: {}", String::from_utf8_lossy(&compile.stderr));
    let out = Command::new(&bin).output().unwrap();
    let _ = fs::remove_file(&bin);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let total: u64 = err
        .lines()
        .find_map(|l| l.split("total_allocs=").nth(1))
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or_else(|| panic!("no LEAK_COUNT line: {err}"));
    assert!(total < 5000, "20k sum-array reads allocated {total} times");
}

/// #217 review: a sum-variant literal whose discriminant is not a string literal falls back to the
/// generic path; its field expressions must be evaluated exactly once.
#[test]
fn test_sum_literal_fallback_evaluates_fields_once() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type Leaf = { "k": "leaf", "v": Int64 }
type Cons = { "k": "cons", "v": Int64, "rest": List }
type List = Leaf | Cons
var calls: Int64 = 0
val tick = (): Int64 =>
  calls = calls + 1
  return calls
val k: "leaf" = "leaf"
val f = (e: List): Int64 =>
  return match e
    is Leaf => e["v"]
    is Cons => e["v"]
print(toString(f({ "k": k, "v": tick() })))
print(toString(calls))
"#);
    assert_eq!(output, vec!["1", "1"]);
}

/// #217 review: `reduce` over a sum accumulator with a borrowed-param seed, for an empty iteration
/// and an identity reducer, neither over- nor under-releases (checked under LIN_VERIFY_RC / ASan).
#[test]
fn test_reduce_sum_accumulator_empty_and_identity() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, reduce } from "std/iter"
type Leaf = { "k": "leaf", "v": Int64 }
type Cons = { "k": "cons", "v": Int64, "rest": List }
type List = Leaf | Cons
val mk = (n: Int64): List => { "k": "cons", "v": n, "rest": { "k": "leaf", "v": 0 } }
val f = (e: List): Int64 =>
  return match e
    is Leaf => e["v"]
    is Cons => e["v"]
val seedFn = (seed: List): List => range(0, 0).reduce(seed, (acc: List, i: Int64): List => acc)
val idFn = (seed: List): List => range(0, 3).reduce(seed, (acc: List, i: Int64): List => acc)
val s = mk(7)
print(toString(f(seedFn(s))))
print(toString(f(idFn(s))))
print(toString(f(s)))
"#);
    assert_eq!(output, vec!["7", "7", "7"]);
}

#[test]
fn test_nested_sum_literal_with_call_child_does_not_crash() {
    // Issue #216: a nested variant literal of a recursive sum whose child is a CALL
    // (`"r": { "k": "neg", "x": build(d - 1) }`) emitted an identity Coerce (variant record -> sum)
    // that aliased the freshly built node without moving or retaining it, so the scope released the
    // child the parent still referenced (use-after-free, segfault from depth 5).
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
val build = (d: Int32): Ex => if d == 0 then { "k": "num", "v": 1 } else { "k": "add", "l": { "k": "num", "v": d }, "r": { "k": "neg", "x": build(d - 1) } }
val ev = (e: Ex): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - ev(e["x"])
  is Add => ev(e["l"]) + ev(e["r"])
print(ev(build(3)))
print(ev(build(5)))
print(ev(build(8)))
var t = 0
range(0, 20000).for(i => t = t + ev(build(6)))
print(t)
"#);
    assert_eq!(output, vec!["1", "2", "5", "80000"]);
}

#[test]
fn test_sum_record_field_pointing_back_to_sum_reads_correctly() {
    // Issue #224 (1): `Meta = { "parent": Expr | Null }` names the SUM `Expr`; `Named(sum) | Null` was
    // taken for a nullable sealed-record pointer, so `parent` read as `{}` / `m is Meta` failed.
    let output = run_rc_strict(r#"import { print } from "std/io"
type Meta = { "file": String, "parent": Expr | Null }
type Num = { "k": "num", "v": Int64, "meta": Meta | Null }
type Add = { "k": "add", "l": Expr, "r": Expr }
type Expr = Num | Add
val a: Expr = { "k": "num", "v": 7, "meta": null }
val b: Expr = { "k": "num", "v": 9, "meta": { "file": "f.lin", "parent": a } }
match b
  is Num =>
    val m = b["meta"]
    match m
      is Meta =>
        print(m["file"])
        val p = m["parent"]
        match p
          is Num => print(p["v"])
          else => print("other")
      else => print("nometa")
  else => print("add")
print(b)
"#);
    assert_eq!(output, vec![
        "f.lin",
        "7",
        r#"{"k": "num", "v": 9, "meta": {"file": "f.lin", "parent": {"k": "num", "v": 7, "meta": null}}}"#,
    ]);
}

#[test]
fn test_sum_variant_with_self_alias_and_sum_child() {
    // Issue #224 (2): `B = { "c": B | Null, "e": E | Null }` has BOTH a self-alias child and a sum child;
    // the `E | Null` slot was taken for a sealed-record pointer (wrong values / segfault).
    let output = run_rc_strict(r#"import { print } from "std/io"
type A = { "k": "a", "n": Int32 }
type B = { "k": "b", "c": B | Null, "e": E | Null }
type E = A | B
val mk = (d: Int32): E =>
  return if d == 0 then { "k": "a", "n": 1 } else { "k": "b", "c": null, "e": mk(d - 1) }
val sumE = (x: E | Null): Int32 => match x
  is A => x["n"]
  is B => sumE(x["e"]) + sumE(x["c"]) + 10
  else => 0
print(sumE(mk(4)))
val b: B = { "k": "b", "c": { "k": "b", "c": null, "e": { "k": "a", "n": 2 } }, "e": { "k": "a", "n": 3 } }
print(b)
val c = b["c"]
match c
  is B => print(c["e"])
  else => print("none")
val x: E = { "k": "b", "c": { "k": "b", "c": null, "e": { "k": "a", "n": 5 } }, "e": { "k": "a", "n": 3 } }
match x
  is B =>
    val e = x["e"]
    match e
      is A => print(e["n"])
      else => print("no")
  else => print("a")
"#);
    assert_eq!(output, vec![
        "41",
        r#"{"k": "b", "c": {"k": "b", "c": null, "e": {"k": "a", "n": 2}}, "e": {"k": "a", "n": 3}}"#,
        r#"{"k": "a", "n": 2}"#,
        "3",
    ]);
}

#[test]
fn test_union_alias_slot_is_not_confused_with_same_named_stdlib_record() {
    // Issue #224 review: the union-alias registry is structural, not keyed by bare name. A user
    // `type Duration = Num | Add` used as `"parent": Duration | Null` works while `std/datetime`
    // (which exports a record also called `Duration`) is imported.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { Duration as StdDuration } from "std/datetime"
type Meta = { "file": String, "parent": Duration | Null }
type Num = { "k": "num", "v": Int64, "meta": Meta | Null }
type Add = { "k": "add", "l": Duration, "r": Duration }
type Duration = Num | Add
val a: Duration = { "k": "num", "v": 7, "meta": null }
val b: Duration = { "k": "num", "v": 9, "meta": { "file": "f.lin", "parent": a } }
val s: StdDuration = { "millis": 5 }
match b
  is Num =>
    val m = b["meta"]
    match m
      is Meta =>
        print(m["file"])
        val p = m["parent"]
        match p
          is Num => print(p["v"])
          else => print("other")
      else => print("nometa")
  else => print("add")
print(b)
print(s)
"#);
    assert_eq!(output, vec![
        "f.lin",
        "7",
        r#"{"k": "num", "v": 9, "meta": {"file": "f.lin", "parent": {"k": "num", "v": 7, "meta": null}}}"#,
        r#"{"millis": 5}"#,
    ]);
}

/// #241: a fresh array literal checked against a union with an array member adopts that element type.
#[test]
fn test_array_literal_against_union_adopts_member_element_type() {
    let out = run(r#"import { print } from "std/io"
val a: Int64[] | Null = [1, 2]
val g = (): Float64[] | Null => [1, 2]
type R = { "xs": Int64[] | Null, "m": { String: Int64 } | Null }
val r: R = { "xs": [1], "m": { "a": 1 } }
val m: { String: Int64[] | Null } = { "a": [1], "b": null }
val u: Int64[] | String = [1]
val w: Float64[] | Int32 = [1, 2]
print(r)
print(a)
print(g())
print(m)
print(u)
print(w)
"#);
    assert_eq!(out, vec![r#"{"xs": [1], "m": {"a": 1}}"#, "[1, 2]", "[1.0, 2.0]", r#"{"a": [1], "b": null}"#, "[1]", "[1.0, 2.0]"]);
}

/// #235 follow-ups: `_` on a nullable declared field covers like a variable (the `else` is never
/// reached for an absent key); a string-map `is { "a": a }` still requires the key; reading a
/// field (numeric and heap) declared by every variant of a recursive / untagged union is concrete.
#[test]
fn test_nullable_wildcard_pattern_map_pattern_and_union_field_reads() {
    let out = run(r#"import { print } from "std/io"
type U = { "k": "a" } | { "k": "b", "x": Int32 | Null }
val h = (u: U): Int32 =>
  return match u
    is { "k": "a" } => 1
    is { "k": "b", "x": _ } => 2
    else => 3
val absent: U = { "k": "b" }
print(h(absent))
print(h({ "k": "b", "x": null }))
val g = (q: { String: Int32 | Null }): Int32 =>
  return match q
    is { "a": a } => 1
    else => 2
val z: { String: Int32 | Null } = { "b": 1 }
print(g(z))
type S = { "k": "leaf", "n": Int32, "s": String } | { "k": "br", "n": Int32, "s": String, "l": S | Null }
val f = (x: S): Int32 => x["n"] + 1
val fs = (x: S): String => x["s"]
val s: S = { "k": "br", "n": 5, "s": "q", "l": null }
print(f(s))
print(fs(s))
type T = { "k": "a", "s": String, "l": Int32[] } | { "k": "b", "s": String, "l": Int32[], "z": Int32 }
val ht = (x: T): String => x["s"]
val hl = (x: T): Int32[] => x["l"]
val t: T = { "k": "b", "s": "hey", "l": [7], "z": 1 }
print(ht(t))
print(hl(t))
"#);
    assert_eq!(out, vec!["2", "2", "2", "6", "q", "hey", "[7]"]);
}

/// #252: an error literal is accepted against `T | Error` where `T` is a union of tagged records.
#[test]
fn test_error_literal_against_tagged_union_or_error() {
    let out = run(r#"import { print } from "std/io"
type U = { "k": "leaf", "v": Int32 } | { "k": "br", "l": U | Null }
val d2: U | Error = { "type": "error", "message": "one" }
type Res = U | Error | Null
val c = (i: Int32): Res =>
  return if i == 1 then { "k": "leaf", "v": 1 }
  else { "type": "error", "message": "one" }
print(d2)
print(c(1))
print(c(2))
"#);
    assert_eq!(out, vec![r#"{"type": "error", "message": "one"}"#, r#"{"k": "leaf", "v": 1}"#, r#"{"type": "error", "message": "one"}"#]);
}

/// #248: a field declared by every variant of a union is not nullable when read.
#[test]
fn test_field_in_every_union_variant_is_not_nullable() {
    let out = run(r#"import { print } from "std/io"
import { groupBy } from "std/array"
type S = { "k": "leaf", "v": Int32 } | { "k": "br", "l": S | Null }
val k2 = (x: S): String => x["k"]
val arr: S[] = [{ "k": "leaf", "v": 1 }]
print(k2({ "k": "br", "l": null }))
print(groupBy(arr, x => x["k"]))
"#);
    assert_eq!(out, vec!["br", r#"{"leaf": [{"k": "leaf", "v": 1}]}"#]);
    // a field missing from some variant still reads `T | Null`
    let err = run_expect_err(r#"type S = { "k": "leaf", "v": Int32 } | { "k": "br", "l": Int32 }
val f = (x: S): Int32 => x["v"]
"#);
    assert!(err.contains("Null"), "{err}");
}

// #236: `sort` over an array of a self-recursive nullable record (`L[]` with `next: L | Null`)
// built its merge buffers with a pointer-backed (0xFD) sealed array while `L[]` is read as a
// boxed array, so the comparator received null elements and panicked.
#[test]
fn test_sort_recursive_nullable_record_array() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { sort } from "std/array"
type L = { "v": Int32, "next": L | Null }
val l1: L = { "v": 1, "next": null }
val l2: L = { "v": 2, "next": l1 }
val l3: L = { "v": 3, "next": l2 }
val ls: L[] = [l3, l1, l2]
val s = sort(ls, (x: L, y: L) => x["v"] - y["v"])
print(s)
print(s[0]["v"])
print(sort([l2, l1], (x: L, y: L) => y["v"] - x["v"]))
"#);
    assert_eq!(output, vec![
        r#"[{"v": 1, "next": null}, {"v": 2, "next": {"v": 1, "next": null}}, {"v": 3, "next": {"v": 2, "next": {"v": 1, "next": null}}}]"#,
        "1",
        r#"[{"v": 2, "next": {"v": 1, "next": null}}, {"v": 1, "next": null}]"#,
    ]);
}

// #249: `chunk`/`zip`/`partition` on an array of a recursive sum released the nested result twice
// (the element-wise nested-sealed coerce was applied to an eligible sum, whose arrays are boxed).
#[test]
fn test_chunk_zip_partition_recursive_sum_array() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { chunk, zip, partition } from "std/array"
type S = { "k": "leaf", "v": Int32 } | { "k": "br", "l": S | Null }
val arr: S[] = [{ "k": "leaf", "v": 1 }, { "k": "leaf", "v": 2 }]
print(chunk(arr, 1))
print(zip(arr, arr))
print(partition(arr, (s: S) => true))
"#);
    assert_eq!(output, vec![
        r#"[[{"k": "leaf", "v": 1}], [{"k": "leaf", "v": 2}]]"#,
        r#"[[{"k": "leaf", "v": 1}, {"k": "leaf", "v": 1}], [{"k": "leaf", "v": 2}, {"k": "leaf", "v": 2}]]"#,
        r#"[[{"k": "leaf", "v": 1}, {"k": "leaf", "v": 2}], []]"#,
    ]);
}

// #249 (review): an `AnyVal` source into `S[][]` still round-trips element-wise.
#[test]
fn test_anyval_nested_array_into_sum_array() {
    let output = run_rc_strict(r#"import { print } from "std/io"
type S = { "k": "leaf", "v": Int32 } | { "k": "br", "l": S | Null }
val raw: AnyVal = [[{ "k": "leaf", "v": 1 }], [{ "k": "leaf", "v": 2 }]]
val x: S[][] = raw
print(x)
print(x[1][0])
"#);
    assert_eq!(output, vec![
        r#"[[{"k": "leaf", "v": 1}], [{"k": "leaf", "v": 2}]]"#,
        r#"{"k": "leaf", "v": 2}"#,
    ]);
}

#[test]
fn test_literal_discriminant_patterns_match_without_boxing_the_literal() {
    // #677: `is Error` / `is { "type": "lit" }` compare the field against the literal inline.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { toString } from "std/string"
type Ok = { "type": "ok", "value": Int64 }
type Fail = { "type": "fail", "code": Int64 }
val mk = (x: Int64): Int64 | Error =>
  return if x % 7 == 0 then { "type": "error", "message": "bad" } else x
val addOne = (v: Int64 | Error): Int64 | Error =>
  return match v
    is Error => v
    else => v + 1
val kind = (r: Ok | Fail): String =>
  return match r
    is { "type": "ok" } => "ok"
    is { "type": "fail" } => "fail"
val any = (v: AnyVal): String =>
  return match v
    is { "type": "error" } => "error"
    is { "type": "ok" } => "ok"
    else => "other"
var n = 0i64
var k = 0
range(0, 300000).for(i =>
  val r = addOne(mk(i))
  match r
    is Error => n = n + 1
    else => n = n + 2
  val o: Ok | Fail = if i % 2 == 0 then { "type": "ok", "value": i } else { "type": "fail", "code": i }
  if kind(o) == "ok" then k = k + 1
)
print(n)
print(k)
print(any({ "type": "error", "message": "m" }))
print(any({ "type": "ok" }))
print(any({ "type": "okay" }))
print(any({ "type": 5 }))
print(any({ "kind": "error" }))
print(any({ "type": null }))
print(any(null))
print(any("error"))
print(any(7))
print(any([1, 2]))
"#);
    assert_eq!(output, vec!["557142", "150000", "error", "ok", "other", "other", "other", "other", "other", "other", "other", "other"]);
}

#[test]
fn test_inline_tagged_slot_stores_balance_and_overwrite() {
    // Inline tagged-slot stores (#600): heap over scalar, scalar over heap, heap over heap,
    // self-assignment and an immortal literal, repeated under a memory cap.
    let output = run_rc_strict_mem_capped(r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { length } from "std/array"
import { toString } from "std/string"
type Row = { "id": Int64, "name": String | Null, "w": Float64 | Null, "xs": Int32[] | Null }
val ss: String[] = ["alpha", "be"]
val row: Row = { "id": 1, "name": null, "w": null, "xs": null }
var t = 0
range(0, 600000).for(i =>
  row["w"] = i * 0.5
  row["name"] = ss[i % 2]
  row["name"] = row["name"]
  if row["name"] is String then row["name"] = row["name"]
  if i % 3 == 0 then row["name"] = "lit"
  if i % 5 == 0 then row["w"] = null
  if i % 7 == 0 then row["name"] = null
  row["xs"] = [i, i + 1]
  t = t + (row["name"] ?? "").length + (row["xs"] ?? [0]).length
)
print(t)
print(row["w"] ?? -1.0)
print(row["name"])
"#);
    assert_eq!(output, vec!["2914282", "299999.5", "be"]);
}

// #257: an int-literal-union key is sugar for a fixed record (spec 5.1.1), via an alias.
#[test]
fn test_int_literal_union_key_alias_is_record() {
    let output = run_rc_strict(r#"import { print } from "std/io"
type K = 1 | 3
type R = { K: String }
val r: R = { "1": "a", "3": "b" }
print(r)
"#);
    assert_eq!(output, vec![r#"{"1": "a", "3": "b"}"#]);
}

// #257: the inline `{ 1 | 3: V }` form is a clear error.
#[test]
fn test_int_literal_union_key_inline_errors() {
    let err = run_expect_err(r#"type R = { 1 | 3: String }
"#);
    assert!(err.contains("index-signature key must be a type name"), "{err}");
}

// Self tail call with a nullable-sum argument must not box into the raw `*SumNode` slot.
#[test]
fn test_self_tail_call_nullable_sum_arg() {
    let output = run_rc_strict(r#"import { print } from "std/io"
type A = { "k": "a", "n": Int32 }
type B = { "k": "b", "l": E | Null }
type E = A | B
val walk = (e: E | Null, acc: Int32): Int32 =>
  return match e
    is A => acc + e["n"]
    is B => walk(e["l"], acc + 1)
    else => acc
val t: E = { "k": "b", "l": { "k": "b", "l": { "k": "a", "n": 10 } } }
print(walk(t, 0))
"#);
    assert_eq!(output, vec!["12"]);
}

/// #268: an aliased import of a recursive sum (`Node as LNode`) next to a same-named local
/// recursive `type Node`. Declarations carry module-qualified identity (stage 3), so the two
/// `Node`s never conflate: exhaustiveness is exact (`is LNode` + `is Node` covers `LNode | Node`;
/// either alone does not) and the runtime `is LNode` test is true for exactly the imported values.
#[test]
fn test_aliased_import_of_recursive_sum_colliding_with_local_type() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let dir = ws.join(format!("target/lin_alias_rec_{}", id));
    let _ = fs::create_dir_all(&dir);
    fs::write(dir.join("lib.lin"), r#"export type Node = { "kind": "leaf", "v": Int32 } | { "kind": "pair", "l": Node, "r": Node }
export val leaf = (v: Int32): Node => { "kind": "leaf", "v": v }
export val pair = (l: Node, r: Node): Node => { "kind": "pair", "l": l, "r": r }
export val sumNode = (n: Node): Int32 =>
  return match n
    is { "kind": "leaf", "v": v } => v
    is { "kind": "pair", "l": l, "r": r } => sumNode(l) + sumNode(r)
"#).unwrap();
    let main = dir.join("main.lin");
    fs::write(&main, r#"import { print } from "std/io"
import { Node as LNode, leaf, pair, sumNode } from "./lib"
type Node = { "name": String, "kids": Node[] }

val d1 = (x: LNode | Node): String =>
  return match x
    is LNode => "ln"
    is Node => "n"
val d4 = (x: LNode | Node): Int32 =>
  return match x
    is LNode => sumNode(x)
    else => 0
val local: Node = { "name": "a", "kids": [] }
print(d1(pair(leaf(5), leaf(6))))
print(d1(local))
print(d4(pair(leaf(5), leaf(6))))
print(d4(local))
"#).unwrap();
    let bin = dir.join("main_bin");
    let out = lin_cmd()
        .args(["build", main.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    let run_out = Command::new(&bin).output().unwrap();
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    assert_eq!(stdout.lines().collect::<Vec<_>>(), vec!["ln", "n", "11", "0"]);

    // Covering only ONE of the two same-named types is still an error, naming the uncovered one.
    fs::write(&main, r#"import { print } from "std/io"
import { Node as LNode, leaf } from "./lib"
type Node = { "name": String, "kids": Node[] }

val d1 = (x: LNode | Node): String =>
  return match x
    is LNode => "ln"
print(d1(leaf(1)))
"#).unwrap();
    let out = lin_cmd().args(["check", main.to_str().unwrap()]).current_dir(&ws).output().unwrap();
    let _ = fs::remove_dir_all(&dir);
    let text = format!("{}{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    assert!(!out.status.success(), "{text}");
    assert!(text.contains("non-exhaustive match: the following types are not covered"), "{text}");
    assert!(!text.contains("type names carry no module identity"), "{text}");
}

/// #274: a union of anonymous record variants (no literal discriminant) is covered by structural
/// `is { .. }` arms; a genuine gap is still an error.
#[test]
fn test_structural_is_arms_cover_anonymous_record_union() {
    let output = run(r#"import { print } from "std/io"
type U = { "n": Int32 } | { "s": String }
val f = (w: U): String =>
  return match w
    is { "n": Int32 } => "n"
    is { "s": String } => "s"
val g = (w: U): String =>
  return match w
    is { "n": n } => "n${n}"
    is { "s": s } => s
print(f({ "n": 3 }))
print(f({ "s": "x" }))
print(g({ "n": 3 }))
print(g({ "s": "x" }))
"#);
    assert_eq!(output, vec!["n", "s", "n3", "x"]);
    let err = run_expect_err(r#"import { print } from "std/io"
type U = { "n": Int32 } | { "s": String }
val f = (w: U): String =>
  return match w
    is { "n": Int32 } => "n"
    is { "s": "lit" } => "s"
print(f({ "n": 3 }))
"#);
    assert!(err.contains("non-exhaustive match: the following types are not covered: { \"s\": String }"), "{err}");
}

// ── Simplification stage 7 (ADR-025): total sealing — every named record is a packed struct ─────

#[test]
fn test_s7_record_with_nullable_function_and_anyval_fields_is_packed_and_correct() {
    // A record with `String | Null`, `Int32 | Null`, `T[] | Null`, function and `AnyVal` fields used to
    // be a `LinMap`; every field is now a constant-offset slot (a tagged slot for the non-pointer ones).
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { range, for, map, filter } from "std/iter"
type Row = {
  "id": Int64,
  "nick": String | Null,
  "age": Int32 | Null,
  "tags": String[] | Null,
  "bump": (Int64) => Int64,
  "extra": AnyVal
}
val bump = (x: Int64): Int64 => x + 1
val mk = (i: Int64): Row =>
  return { "id": i, "nick": if i % 2 == 0 then "n${i}" else null, "age": if i % 3 == 0 then null else 7, "tags": if i % 5 == 0 then ["a", "b"] else null, "bump": bump, "extra": i }
val r0 = mk(0)
val r1 = mk(1)
print("nick ${r0["nick"] ?? "-"} ${r1["nick"] ?? "-"}")
print("age ${toString(r0["age"])} ${toString(r1["age"])}")
print("tags ${toString(r0["tags"])} ${toString(r1["tags"])}")
print("bump ${toString(r0["bump"](41))} extra ${toString(r1["extra"])}")
var m = mk(2)
m["nick"] = null
m["age"] = 99
m["extra"] = "hello"
m["tags"] = ["x"]
print(m["nick"] == null)
print("m ${toString(m["age"])} ${toString(m["extra"])} ${toString(m["tags"])}")
val a: Int32 | Null = null
val flat: Row = { "id": 1, "nick": null, "age": a, "tags": null, "bump": bump, "extra": null }
print("flat ${toString(flat["age"])} ${toString(flat["extra"])}")
var rows: Row[] = []
range(0, 6).for(i => push(rows, mk(i)))
rows[1]["nick"] = "changed"
val first = rows[1]
first["age"] = 1234
print("alias ${toString(rows[1]["age"])} ${rows[1]["nick"] ?? "-"}")
print("kept ${rows.filter(r => r["nick"] != null).map(r => r["id"])}")
val { id, ...rest } = mk(5)
print("rest ${toString(id)} ${toString(rest["tags"])}")
print("done")
"#);
    assert_eq!(
        output,
        vec![
            "nick n0 -",
            "age null 7",
            r#"tags ["a", "b"] null"#,
            "bump 42 extra 1",
            "true",
            r#"m 99 hello ["x"]"#,
            "flat null null",
            "alias 1234 changed",
            "kept [0, 1, 2, 4]",
            r#"rest 5 ["a", "b"]"#,
            "done",
        ]
    );
}

#[test]
fn test_s7_omitted_nullable_fields_read_null_and_project() {
    // A literal that omits nullable fields is projected into the full layout; the omitted fields read
    // `null`. (`std/csv` passes `{ "delimiter": ";" }` for a record of three nullable options.)
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
type Opts = { "delim": String | Null, "trim": Boolean | Null, "cols": String[] | Null }
val describe = (o: Opts | Null): String =>
  return if o == null then "none"
  else "${toString(o["delim"])} ${toString(o["trim"])} ${toString(o["cols"])}"
print(describe({ "delim": ";" }))
print(describe({ "trim": true }))
print(describe({}))
print(describe(null))
"#);
    assert_eq!(output, vec!["; null null", "null true null", "null null null", "none"]);
}

#[test]
fn test_s7_widening_a_record_copies_it() {
    // Decision 3: a value with a different layout (an extra field) is projected into a COPY at the
    // boundary to a narrower named type; a value with exactly the target layout is not.
    let output = run_rc_strict(r#"import { print } from "std/io"
type Named = { "name": String }
type Wide = { "name": String, "age": Int32 }
val w: Wide = { "name": "a", "age": 1 }
val n: Named = w
n["name"] = "changed"
print(w["name"])
val same: Wide = w
same["name"] = "alias"
print(w["name"])
"#);
    assert_eq!(output, vec!["a", "alias"]);
}

// ── #314 review fixes ───────────────────────────────────────────────────────────────────────────

#[test]
fn test_s7_wider_or_reordered_record_in_typed_map_is_materialized_not_aliased() {
    // A record whose layout is not EXACTLY the map's value record is converted, not stored by pointer:
    // the read projects at the value record's offsets.
    let output = run_rc_strict(r#"import { print } from "std/io"
type P = { "x": Int32, "y": String }
type Q = { "y": String, "x": Int32 }
type R = { "x": Int32, "y": String, "z": Int32 }
val q: Q = { "y": "yy", "x": 7 }
val r: R = { "x": 8, "y": "rr", "z": 1 }
val m: { String: P } = { "a": q, "b": r }
print(m["a"]["x"] ?? 0)
print(m["b"]["x"] ?? 0)
val m2: { String: P } = {}
m2["c"] = q
print(m2["c"]["y"])
"#);
    assert_eq!(output, vec!["7", "8", "yy"]);
}

#[test]
fn test_s7_reordered_record_into_nullable_record_param_is_reprojected() {
    // Field ORDER is part of the layout (`IndexMap ==` ignores it).
    let output = run_rc_strict(r#"import { print } from "std/io"
type P = { "x": Int32, "y": String }
type Q = { "y": String, "x": Int32 }
val f = (p: P | Null): String => if p == null then "none" else "${p["x"]} ${p["y"]}"
val q: Q = { "y": "yy", "x": 7 }
print(f(q))
print(f(null))
"#);
    assert_eq!(output, vec!["7 yy", "none"]);
}

#[test]
fn test_s7_boxed_record_narrowed_to_a_layout_that_differs_reads_by_name() {
    // `j is R` over a wider record boxed in an `AnyVal`: the projection reads by field NAME (a
    // function field and a map field go through the tagged / pointer paths), never at the narrower
    // type's offsets.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
type A = { "extra": Int32, "x": Int32, "f": Float64, "m": { String: Int32 } }
type R = { "x": Int32, "f": Float64, "m": { String: Int32 } }
val a: A = { "extra": 5, "x": 3, "f": 2.5, "m": { "k": 9 } }
val j: AnyVal = a
match j
  is R =>
    print(j["f"])
    print(toString(j["m"]))
    print(j["x"])
  else => print("no")
"#);
    assert_eq!(output, vec!["2.5", r#"{"k": 9}"#, "3"]);
}

#[test]
fn test_s7_array_literal_tails_adopt_a_declared_anyval_array_return() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"
val a = (flag: Boolean): AnyVal[] => if flag then [1, 2] else [3]
val b = (): AnyVal[] | Null => [1]
val cc = (n: Int32): AnyVal[] =>
  return match n
    is 1 => [1]
    else => ["x", 2]
val d = (flag: Boolean): { String: AnyVal } | Null => if flag then { "k": 1 } else null
val e = (flag: Boolean): AnyVal[] =>
  val z = 5
  return if flag then [z] else []
print(toString(a(true)))
print(toString(b()))
print(toString(cc(2)))
print(toString(d(true)))
print(toString(e(true)))
"#);
    assert_eq!(output, vec!["[1, 2]", "[1]", r#"["x", 2]"#, r#"{"k": 1}"#, "[5]"]);
}

#[test]
fn test_anyval_tagged_array_to_flat_param_is_a_converted_copy() {
    // #313 (ADR-009): an `AnyVal` holding a TAGGED array (a parsed `[1, 2, 3]`) passed to a flat-array
    // parameter is narrowed to a converted COPY, so the callee's `push` and element stores do NOT
    // propagate to the caller. (Converting in place was rejected as unsound: statically `AnyVal[]` /
    // tuple holders read the 16-byte tagged stride, and a read-only callee would permanently narrow the
    // caller's values.) To mutate a shared array, type it at the source or use an `AnyVal[]`/generic
    // parameter, which alias.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { push, length } from "std/array"
import { parse } from "std/yaml"
val add = (xs: Int32[]): Null => push(xs, 4)
val fill = (buf: UInt8[]): Null =>
  buf[0] = 9
  buf[1] = 8
val a: AnyVal = parse("[1, 2, 3]")
add(a)
print(length(a))
print(a)
val b: AnyVal = parse("[0, 0, 0]")
fill(b)
print(b)
add(a)
print(a)
"#);
    assert_eq!(output, vec!["3", "[1, 2, 3]", "[0, 0, 0]", "[1, 2, 3]"]);
}

// ── #314 second review ──────────────────────────────────────────────────────────────────────────

#[test]
fn test_s7_by_name_projection_reads_tagged_source_fields() {
    // A tagged source field (`String | Null`, `Int32 | Null`) narrowed (`is B`) to a record whose
    // fields are a plain pointer / scalar: the by-name readers must decode the tagged slot (they
    // returned null / 0, so `length(name)` crashed).
    let output = run_rc_strict(r#"import { print } from "std/io"
import { length } from "std/array"
type A = { "name": String | Null, "x": Int32 | Null }
type B = { "name": String, "x": Int32 }
val a: A = { "name": "hello", "x": 7 }
val j: AnyVal = a
match j
  is B =>
    print(length(j["name"]))
    print(j["x"] + 1)
  else => print("no")
"#);
    assert_eq!(output, vec!["5", "8"]);
}

#[test]
fn test_s7_records_differing_only_in_a_tagged_field_type_are_not_aliased() {
    // `AnyVal` and `Int32 | Null` fields share one descriptor kind; the descriptor is keyed by the
    // static type so the two records are different layouts and `is VB` copies instead of aliasing.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
type VA = { "v": AnyVal }
type VB = { "v": Int32 | Null }
val va: VA = { "v": 5 }
val jv: AnyVal = va
match jv
  is VB => print(toString(jv["v"]))
  else => print("no")
va["v"] = "str"
print(toString(va["v"]))
"#);
    assert_eq!(output, vec!["5", "str"]);
}

#[test]
fn test_s7_nested_record_narrowed_through_anyval_into_an_anonymous_object_slot() {
    // `j is T` where `T`'s field is an anonymous object and the boxed source holds a `TAG_RECORD`: the
    // slot must hold a map (it is read back as one).
    let output = run_rc_strict(r#"import { print } from "std/io"
type In = { "a": Int32 }
type S = { "extra": Int32, "o": In, "k": Int32 }
type T = { "o": { "a": Int32 }, "k": Int32 }
val s: S = { "extra": 1, "o": { "a": 9 }, "k": 2 }
val j: AnyVal = s
match j
  is T =>
    print(j["o"]["a"])
    print(j["k"])
  else => print("no")
"#);
    assert_eq!(output, vec!["9", "2"]);
}

#[test]
fn test_s7_yaml_stringify_all_accepts_a_typed_array() {
    let output = run(r#"import { print } from "std/io"
import { stringifyAll } from "std/yaml"
val docs: Int32[] = [1, 2]
print(stringifyAll(docs))
"#);
    assert!(output.join("\n").contains("1"), "{output:?}");
}

// ── Stage 7 step 2 (decision 2): anonymous and un-annotated record types are packed ────────────

#[test]
fn test_s7b_unannotated_record_literal_keeps_identity_through_crossings_issue_291() {
    let output = run_rc_strict(r#"import { print } from "std/io"
val orig = { "x": 1, "name": "p" }
val f = () => orig
val c = f()
c["x"] = 99
print(orig["x"])
val w: { "f": { "x": Int32, "name": String } } = { "f": orig }
val back = w["f"]
back["x"] = 7
print(orig["x"])
val m: { String: { "x": Int32, "name": String } } = { "k": orig }
val got = m["k"] ?? orig
got["x"] = 8
print(orig["x"])
"#);
    assert_eq!(output, vec!["99", "7", "8"]);
}

#[test]
fn test_s7b_nullable_record_in_anonymous_record_field_round_trips_issue_289() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
type P = { "x": Int32, "name": String }
val c0 = (): Null =>
  val v0: P | Null = { "x": 2, "name": "q" }
  val w1: { "f": P | Null } = { "f": v0 }
  val v1: P | Null = w1["f"]
  print("c0 ${toString(v1)}")
  val n0: P | Null = null
  val w2: { "f": P | Null } = { "f": n0 }
  print("c1 ${toString(w2["f"])}")
  null
c0()
"#);
    assert_eq!(output, vec![r#"c0 {"x": 2, "name": "q"}"#, "c1 null"]);
}

#[test]
fn test_s7b_if_join_of_records_with_different_layouts_keeps_every_field() {
    // Collapsing `{ a, b }` into the structurally compatible `{ a }` narrowed it by copy and dropped
    // `b` for any later dynamic use.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
val mk = (c: Boolean): AnyVal =>
  return if c then
    { "type": "no-path" }
  else
    { "type": "ok", "path": ["A"], "distance": 42 }
print(toString(mk(false)))
print(toString(mk(true)))
"#);
    assert_eq!(output, vec![r#"{"type": "ok", "path": ["A"], "distance": 42}"#, r#"{"type": "no-path"}"#]);
}

#[test]
fn test_s7b_anyval_expected_literal_stays_a_dynamic_map() {
    // A literal handed to an `AnyVal` slot is wire-shaped data: decoding it converts integral numbers.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { fromJson } from "std/json"
type Item = { "id": Int32, "price": Float64 }
val q = Item.fromJson({ "id": 1, "price": 3 })
match q
  is Error => print("ERR")
  is Item => print(q["price"])
val raw: AnyVal = { "id": 2, "price": 5 }
val q2 = Item.fromJson(raw)
match q2
  is Error => print("ERR2")
  is Item => print(q2["price"])
"#);
    assert_eq!(output, vec!["3.0", "5.0"]);
}

#[test]
fn test_s7b_boxed_record_narrows_to_an_open_object_and_a_sum() {
    let output = run_rc_strict(r#"import { print } from "std/io"
type RF = { "type": "ok", "path": String[], "distance": Int32 }
type RN = { "type": "no-path" }
type SR = RF | RN
val mk = (to: String): AnyVal =>
  return if to == "Z" then
    { "type": "no-path" }
  else
    { "type": "ok", "path": [to], "distance": 42 }
val solve = (to: String): SR => mk(to)
match solve("A")
  is RF => print("found")
  is RN => print("none")
val err = (c: Boolean): AnyVal =>
  return if c then { "type": "error", "message": "template missing" } else "plain"
val h: String | Error = err(true)
match h
  is Error => print("template error: ${h["message"]}")
  else => print("ok")
"#);
    assert_eq!(output, vec!["found", "template error: template missing"]);
}

#[test]
fn test_s7b_length_and_spread_of_a_boxed_record() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { length } from "std/array"
type P = { "x": Int32 }
type Q = { "y": Int32 }
val k = "a"
val f = (b: Boolean): P | Q => if b then { "x": 1 } else { "y": 2 }
val j: AnyVal = { "a": 1 }
val r = { "u": 1, "v": 2 }
val boxed: AnyVal = r
print(length(boxed))
print({ ...f(true), [k]: 1 })
print({ ...f(false), [k]: 1 })
"#);
    assert_eq!(output, vec!["2", r#"{"x": 1, "a": 1}"#, r#"{"y": 2, "a": 1}"#]);
}

#[test]
fn test_s7b_unannotated_record_or_null_merge_is_a_nullable_record() {
    let output = run_rc_strict(r#"import { print } from "std/io"
type P = { "x": Int32, "y": Int32 }
val f = (i: Int32): Int32 =>
  val r: P | Null = if i % 2 == 0 then { "x": i, "y": i } else null
  return match r
    is P => 1
    else => 0
print(f(2))
print(f(3))
"#);
    assert_eq!(output, vec!["1", "0"]);
}

#[test]
fn test_s7b_push_a_record_literal_into_an_array_held_as_anyval() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { length, push } from "std/array"
val main = () =>
  var results: AnyVal = {}
  results["A"] = []
  val bA = results["A"]
  push(bA, { "label": "A" })
  print("A=${length(bA)}")
main()
"#);
    assert_eq!(output, vec!["A=1"]);
}

#[test]
fn test_s7b_anonymous_param_still_shares_a_wider_record() {
    // D3a: an anonymous PARAMETER type stays structural (specialised per layout), so a wider
    // un-annotated record is shared with the callee, not copied.
    let output = run_rc_strict(r#"import { print } from "std/io"
val setX = (r: { "x": Int32 }) =>
  r["x"] = 99
val w = { "x": 1, "y": 2 }
setX(w)
print("x=${w["x"]} y=${w["y"]}")
"#);
    assert_eq!(output, vec!["x=99 y=2"]);
}

#[test]
fn test_s7b_yaml_stringify_all_accepts_an_array_of_unannotated_records() {
    let output = run(r#"import { print } from "std/io"
import { stringifyAll } from "std/yaml"
print(stringifyAll([{ "a": 1 }, { "b": 2 }]))
"#);
    assert!(output.join("\n").contains("a: 1"), "{output:?}");
}

// ── #320 review ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_s7b_same_field_set_in_a_different_order_is_repacked_not_reused() {
    let output = run_rc_strict(r#"import { print } from "std/io"
val f = (c: Boolean): Int32 =>
  val r = if c then { "a": 1, "b": 10 } else { "b": 20, "a": 2 }
  return r["a"] * 100 + r["b"]
print(f(true))
print(f(false))
type T = { "a": Int32, "b": Int32 }
val one = { "b": 3, "a": 4 }
val two: T = one
print(two["a"] * 100 + two["b"])
val arr: T[] = [{ "a": 1, "b": 11 }, { "b": 22, "a": 2 }]
print(arr[1]["a"] * 100 + arr[1]["b"])
val xs = [{ "a": 1, "b": 11 }, { "b": 22, "a": 2 }]
print(xs[1]["a"] * 100 + xs[1]["b"])
val g = (): T =>
  val x = { "b": 7, "a": 5 }
  return x
print(g()["a"] * 100 + g()["b"])
"#);
    assert_eq!(output, vec!["110", "220", "403", "222", "222", "507"]);
}

#[test]
fn test_s7b_record_join_with_a_numeric_field_of_a_different_width_widens() {
    let output = run_rc_strict(r#"import { print } from "std/io"
val f = (c: Boolean) =>
  val p = if c then { "x": 1 } else { "x": 1.5 }
  return p["x"] * 2
print(f(true))
print(f(false))
val g = (c: Boolean) =>
  val p = if c then { "x": 1, "y": "s" } else { "y": "t", "x": 2.5 }
  return p["x"] * 2
print(g(true))
print(g(false))
val h = (c: Boolean) =>
  val p = if c then { "x": 1 } else { "x": 5i64 }
  return p["x"] * 2
print(h(false))
"#);
    assert_eq!(output, vec!["2.0", "3.0", "2.0", "5.0", "10"]);
}

#[test]
fn test_s7b_adding_a_field_or_writing_through_a_runtime_key_is_a_compile_error() {
    let err = run_expect_err(r#"val counts = { "a": 0 }
val w = "b"
counts[w] = 1
"#);
    assert!(err.contains("runtime key") && err.contains("{ String: Int32 }"), "got: {err}");
    let err = run_expect_err(r#"val p = { "a": 0 }
p["zzz"] = 1
"#);
    assert!(err.contains("cannot add the field `zzz`") && err.contains("{ String:"), "got: {err}");
    // The dictionary pattern works when annotated as a map.
    let output = run_rc_strict(r#"import { print } from "std/io"
val counts: { String: Int32 } = { "a": 0 }
val w = "b"
counts[w] = 1
print(counts["b"])
"#);
    assert_eq!(output, vec!["1"]);
}

#[test]
fn test_s7b_runtime_key_write_boxes_by_repr_and_aliases_a_packed_record() {
    // Reached through a generic body (the checker rejects a direct runtime-key write to a record).
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
type P = { "x": Int32, "name": String }
type H = { "n": Int32, "p": P, "q": P | Null, "s": String }
val setk = <T, V>(o: T, k: String, v: V): Null =>
  o[k] = v
val h: H = { "n": 1, "p": { "x": 1, "name": "a" }, "q": null, "s": "s" }
val np: P = { "x": 9, "name": "z" }
setk(h, "p", np)
np["x"] = 10
print(h["p"]["x"])
val other: P | Null = { "x": 5, "name": "o" }
setk(h, "q", other)
print(toString(h["q"]))
setk(h, "n", 42)
print(h["n"])
setk(h, "s", "t")
print(h["s"])
"#);
    assert_eq!(output, vec!["10", r#"{"x": 5, "name": "o"}"#, "42", "t"]);
}

#[test]
fn test_s7b_runtime_key_write_of_the_wrong_kind_or_an_absent_key_faults() {
    let prelude = "import { print } from \"std/io\"\nval setk = <T, V>(o: T, k: String, v: V): Null =>\n  o[k] = v\nval rec = { \"a\": \"x\", \"n\": 1 }\n";
    let e = run_failing_binary(&format!("{prelude}setk(rec, \"a\", 5)\nprint(rec[\"a\"])\n"));
    assert!(e.contains("not of the field's type"), "{e}");
    let e = run_failing_binary(&format!("{prelude}setk(rec, \"zzz\", 5)\nprint(rec[\"a\"])\n"));
    assert!(e.contains("cannot add the field `zzz`"), "{e}");
}

#[test]
fn test_s7b_from_json_decodes_packed_records_at_every_level() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { fromJson } from "std/json"
type Item = { "id": Int32, "price": Float64 }
type Box = { "items": Item[], "best": Item }
val raw = { "items": [{ "id": 1, "price": 3 }, { "id": 2, "price": 4 }], "best": { "id": 3, "price": 5 } }
val r = Box.fromJson(raw)
match r
  is Error => print("ERR")
  is Box =>
    print(r["items"][1]["price"])
    print(r["best"]["price"] + 0.5)
"#);
    assert_eq!(output, vec!["4.0", "5.5"]);
}

#[test]
fn test_s7b_cse_does_not_cache_a_read_across_a_stored_alias() {
    let output = run_rc_strict(r#"import { print } from "std/io"
val orig = { "x": 1, "name": "p" }
print(orig["x"])
val w: { "f": { "x": Int32, "name": String } } = { "f": orig }
val back = w["f"]
back["x"] = 7
print(orig["x"])
val arr: { "x": Int32, "name": String }[] = [{ "x": 0, "name": "z" }]
val o2 = { "x": 1, "name": "q" }
print(o2["x"])
arr[0] = o2
val b2 = arr[0]
b2["x"] = 8
print(o2["x"])
"#);
    assert_eq!(output, vec!["1", "7", "1", "8"]);
}

#[test]
fn test_s7b_record_returned_as_anyval_through_an_if_merge_is_not_stack_allocated() {
    // An un-annotated `{ "k": i }` boxed into the `AnyVal` merge of an `if` chain escapes the frame: it
    // must be heap allocated (ASan: stack-use-after-return on `is-type.test.lin`).
    let output = run_rc_strict(r#"import { print } from "std/io"
val any = (i: Int32): AnyVal =>
  return if i == 0 then
    null
  else if i == 1 then
    [1, 2]
  else
    { "k": i }
val m = any(7)
print(m is Int32)
print(m["k"])
"#);
    assert_eq!(output, vec!["false", "7"]);
}

#[test]
fn test_s7b_nested_record_of_a_different_field_order_is_projected_not_aliased() {
    // `{ "in": { "y", "x" } }` and `{ "in": { "x", "y" } }` used to share one named descriptor (the nested
    // layout was not part of its key), so a push through `AnyVal` kept the source's nested layout.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { push } from "std/array"
type T = { "in": { "x": Int32, "y": String } }
val src = { "in": { "y": "s", "x": 2 } }
val a: AnyVal = src
val ts: T[] = [{ "in": { "x": 1, "y": "q" } }]
val d: AnyVal = ts
push(d, a)
print(ts[1]["in"]["x"])
print(ts[1]["in"]["y"])
"#);
    assert_eq!(output, vec!["2", "s"]);
}

#[test]
fn test_s7b_closed_key_sets_may_be_written_through_a_variable_key() {
    let output = run_rc_strict(r#"import { print } from "std/io"
type K = "a" | "b"
type I = { K: Int32 }
val o: I = { "a": 1, "b": 2 }
val k: K = "b"
o[k] = 5
print(o["a"])
print(o["b"])
type N = 1 | 2
type M = { N: String }
val m: M = { "1": "p", "2": "q" }
m[2] = "x"
print(m["1"])
print(m["2"])
"#);
    assert_eq!(output, vec!["1", "5", "p", "x"]);
    // A key set that names an absent field is still an error.
    let err = run_expect_err(r#"type K = "a" | "z"
type I = { "a": Int32, "b": Int32 }
val o: I = { "a": 1, "b": 2 }
val k: K = "a"
o[k] = 5
"#);
    assert!(err.contains("cannot add the field `z`"), "got: {err}");
}

#[test]
fn test_s7b_an_anonymous_record_parameter_cannot_gain_a_field_either() {
    let err = run_expect_err(r#"val f = (o: { "x": Int32 }) =>
  o["y"] = 1
val w = { "x": 1, "y": 0 }
f(w)
"#);
    assert!(err.contains("cannot add the field `y`") && err.contains("{ String:"), "got: {err}");
    let err = run_expect_err(r#"val f = (o: { "x": Int32 }, k: String) =>
  o[k] = 1
"#);
    assert!(err.contains("runtime key"), "got: {err}");
}

#[test]
fn test_s7b_cse_does_not_cache_a_read_across_a_record_boxed_to_anyval() {
    let output = run_rc_strict(r#"import { print } from "std/io"
val main = () =>
  var r = { "x": 1 }
  val a: AnyVal = r
  val before = r["x"]
  a["x"] = 5
  print(before)
  print(r["x"])
main()
"#);
    assert_eq!(output, vec!["1", "5"]);
}

#[test]
fn test_s7b_runtime_key_write_accepts_null_for_a_nullable_record_field() {
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
type P = { "x": Int32 }
type H = { "n": Int32, "q": P | Null }
val setk = <T, V>(o: T, k: String, v: V): Null =>
  o[k] = v
val h: H = { "n": 1, "q": { "x": 4 } }
setk(h, "q", null)
print(toString(h["q"]))
val p: P = { "x": 6 }
setk(h, "q", p)
print(toString(h["q"]))
"#);
    assert_eq!(output, vec!["null", r#"{"x": 6}"#]);
}

#[test]
fn test_sum_field_record_array_ops_and_element_aliasing_326() {
    // #326: a record with a sum-typed field is array-packable: map/filter/sort/concat/reverse/slice/partition/groupBy/chunk work, and an element is aliased (a write through `acc[0]` is seen through `bs[0]`).
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length, sort, slice, reverse } from "std/array"
import { map, filter, reduce, for, range, concat } from "std/iter"
import { groupBy, partition, chunk } from "std/array"

type Shape = { "kind": "c", "r": Int32 } | { "kind": "s", "w": Int32, "h": Int32 }
type B = { "id": Int32, "shape": Shape, "n": Int32 | Null }

val mk = (n: Int32): B => { "id": n, "shape": if n % 2 == 0 then { "kind": "c", "r": n } else { "kind": "s", "w": n, "h": 2 }, "n": if n % 3 == 0 then null else n }
val bs: B[] = range(0, 6).map(i => mk(i))
val area = (b: B): Int32 => if b["shape"]["kind"] == "c" then 1 else 2
print(toString(bs.map(area)))
print(toString(bs.filter(b => b["id"] > 2).map(b => b["id"])))
val sorted = sort(bs, (a, b) => b["id"] - a["id"])
print(toString(sorted.map(b => b["id"])))
print(toString(concat(bs, [mk(9)]).map(b => b["id"])))
print(toString(reverse(bs).map(b => b["id"])))
print(toString(slice(bs, 1, 3).map(b => toString(b["shape"]))))
val parts = partition(bs, b => b["id"] % 2 == 0)
print(toString(parts.map(p => length(p))))
val g = groupBy(bs, b => if b["id"] % 2 == 0 then "e" else "o")
print(toString(length(g["e"])))
val ch = chunk(bs, 4)
print(toString(ch.map(c => length(c))))
var acc: B[] = []
bs.for(b => push(acc, b))
acc[0]["shape"] = { "kind": "s", "w": 9, "h": 9 }
print(toString(bs[0]["shape"]))
print(toString(acc[0]["shape"]))
"#);
    assert_eq!(
        output,
        vec![
            r#"[1, 2, 1, 2, 1, 2]"#,
            r#"[3, 4, 5]"#,
            r#"[5, 4, 3, 2, 1, 0]"#,
            r#"[0, 1, 2, 3, 4, 5, 9]"#,
            r#"[5, 4, 3, 2, 1, 0]"#,
            r#"["{"kind": "s", "w": 1, "h": 2}", "{"kind": "c", "r": 2}"]"#,
            r#"[3, 3]"#,
            r#"3"#,
            r#"[4, 2]"#,
            r#"{"kind": "s", "w": 9, "h": 9}"#,
            r#"{"kind": "s", "w": 9, "h": 9}"#,
        ]
    );
}

#[test]
fn test_sum_field_array_dynamic_sinks_pack_sum_fields_326() {
    // #329 review: a packed array of records with a sum-typed field (also one level down) accepts a record through every dynamic sink: an AnyVal set of a typed record, flatMap (a monomorphised push), a map literal and a record of a different layout.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length } from "std/array"
import { flatMap, map, for, range } from "std/iter"

type Shape = { "kind": "c", "r": Int32 } | { "kind": "s", "w": Int32, "h": Int32 }
type B = { "id": Int32, "shape": Shape }
type Inner = { "s": Shape, "k": Int32 }
type Outer = { "inner": Inner, "n": Int32 }

val mk = (n: Int32): B => { "id": n, "shape": if n % 2 == 0 then { "kind": "c", "r": n } else { "kind": "s", "w": n, "h": 2 } }
var bs: B[] = range(0, 4).map(i => mk(i))

// 1. AnyVal set of a typed record
var j: AnyVal = bs
j[0] = bs[1]
print(toString(j))

// 2. flatMap through a monomorphised push
val fm = bs.flatMap(b => [b])
print(toString(fm.map(b => b["id"])))

// 3. nested sum field one level down, via an AnyVal set
val mo = (n: Int32): Outer => { "inner": { "s": { "kind": "c", "r": n }, "k": n }, "n": n }
var os: Outer[] = [mo(0), mo(1)]
var oj: AnyVal = os
oj[0] = os[1]
print(toString(oj))
val ofm = os.flatMap(o => [o])
print(toString(ofm.map(o => o["inner"]["k"])))

// 4. a boxed (map) record into the packed array through AnyVal
var mj: AnyVal = bs
mj[2] = { "id": 77, "shape": { "kind": "s", "w": 3, "h": 4 } }
print(toString(mj))

// 5. a record declared with reordered fields set through AnyVal: the array holds that record, which keeps
// its own field order
type BR = { "shape": Shape, "id": Int32 }
val br: BR = { "shape": { "kind": "c", "r": 9 }, "id": 9 }
var rj: AnyVal = bs
rj[3] = br
print(toString(rj))
"#);
    assert_eq!(
        output,
        vec![
            r#"[{"id": 1, "shape": {"kind": "s", "w": 1, "h": 2}}, {"id": 1, "shape": {"kind": "s", "w": 1, "h": 2}}, {"id": 2, "shape": {"kind": "c", "r": 2}}, {"id": 3, "shape": {"kind": "s", "w": 3, "h": 2}}]"#,
            r#"[1, 1, 2, 3]"#,
            r#"[{"inner": {"s": {"kind": "c", "r": 1}, "k": 1}, "n": 1}, {"inner": {"s": {"kind": "c", "r": 1}, "k": 1}, "n": 1}]"#,
            r#"[1, 1]"#,
            r#"[{"id": 1, "shape": {"kind": "s", "w": 1, "h": 2}}, {"id": 1, "shape": {"kind": "s", "w": 1, "h": 2}}, {"id": 77, "shape": {"kind": "s", "w": 3, "h": 4}}, {"id": 3, "shape": {"kind": "s", "w": 3, "h": 2}}]"#,
            r#"[{"id": 1, "shape": {"kind": "s", "w": 1, "h": 2}}, {"id": 1, "shape": {"kind": "s", "w": 1, "h": 2}}, {"id": 77, "shape": {"kind": "s", "w": 3, "h": 4}}, {"shape": {"kind": "c", "r": 9}, "id": 9}]"#,
        ]
    );
}

#[test]
fn test_boxed_array_of_mutually_recursive_records_reads_every_field_class_330() {
    // #330: reading a nullable-record field (and every other field class) from an element of a boxed
    // array of mutually recursive records crashed; an element stored as a TAG_RECORD (a typed record
    // pushed or written through an AnyVal alias) read back as Null/0. Also covers writes and
    // map / filter / sort / flatMap over such an array.
    let output = run_rc_strict(r#"import { print } from "std/io"
import { toString } from "std/string"
import { push, length, sort } from "std/array"
import { for, range, map, filter, flatMap } from "std/iter"

type Pt = { "x": Int32, "y": Int32 }
type Shape = { "kind": "c", "r": Int32 } | { "kind": "s", "w": Int32 }
type A = { "v": Int32, "f": Float64, "ok": Boolean, "name": String, "tags": String[], "pt": Pt, "sh": Shape, "any": AnyVal, "b": Bb | Null }
type Bb = { "w": Int32, "a": A | Null }

val mk = (i: Int32): A =>
  return { "v": i, "f": 1.5, "ok": i % 2 == 0, "name": "a${i}", "tags": ["t${i}"], "pt": { "x": i, "y": i + 1 }, "sh": if i % 2 == 0 then { "kind": "c", "r": i } else { "kind": "s", "w": i }, "any": i, "b": if i == 1 then { "w": 5, "a": null } else null }

var xs: A[] = []
range(0, 4).for(i => push(xs, mk(i)))
var j: AnyVal = xs
j[3] = mk(30)
val show = (k: Int32): String =>
  return "${xs[k]["v"]} ${xs[k]["f"]} ${xs[k]["ok"]} ${xs[k]["name"]} ${toString(xs[k]["tags"])} ${toString(xs[k]["pt"])} ${toString(xs[k]["sh"])} ${toString(xs[k]["any"])} ${toString(xs[k]["b"])}"
range(0, 4).for(k => print(show(k)))
val b1 = xs[1]["b"]
print(toString(b1))
xs[0]["v"] = 100
xs[0]["name"] = "renamed"
xs[0]["pt"]["x"] = 9
xs[0]["b"] = { "w": 7, "a": null }
xs[1]["b"] = null
xs[2]["sh"] = { "kind": "s", "w": 77 }
print(show(0))
print(show(1))
print(show(2))
print(toString(xs.map(a => a["v"])))
print(toString(xs.filter(a => a["v"] > 1).map(a => a["name"])))
print(toString(xs.map(a => a["b"])))
print(toString(xs.sort((p, q) => q["v"] - p["v"]).map(a => a["v"])))
print(toString(xs.flatMap(a => [a["v"], a["pt"]["y"]])))
"#);
    assert_eq!(
        output,
        vec![
            r#"0 1.5 true a0 ["t0"] {"x": 0, "y": 1} {"kind": "c", "r": 0} 0 null"#,
            r#"1 1.5 false a1 ["t1"] {"x": 1, "y": 2} {"kind": "s", "w": 1} 1 {"w": 5, "a": null}"#,
            r#"2 1.5 true a2 ["t2"] {"x": 2, "y": 3} {"kind": "c", "r": 2} 2 null"#,
            r#"30 1.5 true a30 ["t30"] {"x": 30, "y": 31} {"kind": "c", "r": 30} 30 null"#,
            r#"{"w": 5, "a": null}"#,
            r#"100 1.5 true renamed ["t0"] {"x": 9, "y": 1} {"kind": "c", "r": 0} 0 {"w": 7, "a": null}"#,
            r#"1 1.5 false a1 ["t1"] {"x": 1, "y": 2} {"kind": "s", "w": 1} 1 null"#,
            r#"2 1.5 true a2 ["t2"] {"x": 2, "y": 3} {"kind": "s", "w": 77} 2 null"#,
            r#"[100, 1, 2, 30]"#,
            r#"["renamed", "a2", "a30"]"#,
            r#"[{"w": 7, "a": null}, null, null, null]"#,
            r#"[100, 30, 2, 1]"#,
            r#"[100, 1, 1, 2, 2, 3, 30, 31]"#,
        ]
    );
}

/// Review of #346: a closure / lambda whose body ends in a call that forwards its union argument (`frozen(x)`), called
/// directly, through a function-typed parameter (`apply(f, x)`) and as a `map` callback. The indirect-call guard must
/// not be stripped where a function of the program may hand back its argument's shell (a double free under ASan). `frozen`
/// seals its graph immortal, so the leak detector is off; every other error is fatal. Default path and insertion pass.
#[test]
fn test_union_forwarding_callee_through_indirect_calls_is_not_double_freed() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { frozen } from "std/async"
import { map } from "std/iter"

type V = Int32 | String

val apply = (f: (V) => V, x: V): V => f(x)
val viaApply = (n: Int32): V => apply((x: V): V => frozen(x), "ap${n}")

val run = (n: Int32): Int32 =>
  val g: (V) => V = (x: V): V => frozen(x)
  print(toString(g("a${length([1])}")))
  val vs: V[] = ["p${n}", 2, "q${n}"]
  val ws = vs.map((x: V): V => frozen(x))
  print(toString(viaApply(n)))
  return length(ws)

print(toString(run(1)))
"#;
    let want: Vec<String> = vec!["a1", "ap1", "3"].iter().map(|s| s.to_string()).collect();
    assert_eq!(run_asan_case(src, false, false).expect("build"), want, "plain build");
    if let Some(out) = run_asan_case(src, true, false) {
        assert_eq!(out, want, "ASan");
    }
}

/// #393 review: codegen's union-arm projection and the IR share one predicate (`union_nullable_record_read`). A nested map
/// union (`{ String: P | Null } | Null`) is projected raw by codegen, so the IR must seed, register and chain it the same
/// way (a use-after-free before). Literal-union / `AnyVal` keys are covered by the predicate too, but the checker types
/// those reads `T | Null`, so no source program reaches the projection with them today.
#[test]
fn test_union_nullable_record_read_agrees_across_map_unions() {
    let src = r#"import { print } from "std/io"
type Addr = { "street": String }
val nested = (o: { String: { String: Addr | Null } | Null }): Null =>
  val x = o["a"]["b"]
  match x
    is Null => print("null")
    else => print(x["street"])
  print(o["a"]["b"]["street"])
  null
val m: { String: { String: Addr | Null } | Null } = { "a": { "b": { "street": "s1" } } }
nested(m)
"#;
    let want: Vec<String> = ["s1", "s1"].iter().map(|s| s.to_string()).collect();
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

// Diagnostics print an array of a union with parentheses: `(Int32 | Null)[]`, not `Int32 | Null[]`.
#[test]
fn test_diagnostic_parenthesises_array_of_union() {
    let err = run_expect_err("val src: (Int32 | Null)[] = [1, null]\nval b: Int32[] = src\n");
    assert!(err.contains("got (Int32 | Null)[]"), "{err}");
    assert!(!err.contains("Int32 | Null[]"), "{err}");
}

/// #453 review: a sum value returned through a variant-narrowed (object-typed) temp is already a `SumNode`, so the
/// return coercion aliases it; only a PROVABLY boxed spread literal may be released after its projection.
#[test]
fn test_returning_a_sum_through_an_object_typed_temp_is_not_released_early() {
    let src = r#"import { range, for } from "std/iter"
import { print } from "std/io"

type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Ex = Num | Neg
val t: Ex = { "k": "num", "v": 3 }
val base: Neg = { "k": "neg", "x": t }
val mk = (e: Ex): Ex => { ...base, "x": e }
val narrowed = (e: Ex): Ex =>
  return match e
    is Neg => e
    else => e
var total = 0
range(0, 50).for(i =>
  val r = narrowed(mk(t))
  match r
    is Num => total = total + 0
    else => total = total + 1
)
print("${total}")
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, vec!["50"]);
        }
    }
}

/// #470: a nullable sum matched `is Null => p / else => p` read the Null-narrowed `p` through a `Coerce` that codegen lowers
/// to the raw null pointer, but the repr pass declared it a boxed `Null`, so the merge phi (a `NullableSumNode`) tripped the
/// declared-vs-resolved check and the compiler panicked.
#[test]
fn test_nullable_sum_null_narrowed_arm_merges_with_the_sum_arm() {
    let src = r#"import { print } from "std/io"
type T2 = { "kind": "a", "v": Int32 } | { "kind": "b", "s": String } | Null
val keepT = (p: T2): T2 =>
  return match p
    is Null => p
    else => p
val label = (p: T2): String =>
  return match keepT(p)
    is Null => "null"
    else => "value"
val a: T2 = { "kind": "a", "v": 1 }
val b: T2 = { "kind": "b", "s": "x" }
print(label(a))
print(label(b))
print(label(null))
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(src, asan, asan) {
            assert_eq!(output, vec!["value", "value", "null"]);
        }
    }
}

/// #470 (review): a `Null`-typed arm value that is PRODUCED (a call returning `Null`, a generic identity narrowed to `Null`)
/// rather than a `null` literal or a `Null`-narrowed read, merging into a nullable sum / nullable record result, took the same
/// declared-Boxed-vs-NullableSumNode panic. The lowerer now widens it explicitly at the merge.
#[test]
fn test_a_null_producing_call_merges_into_a_nullable_sum_and_record() {
    let sum = r#"import { print } from "std/io"
type T2 = { "kind": "a", "v": Int32 } | { "kind": "b", "s": String } | Null
val mkNull = (): Null => null
val viaCall = (p: T2): T2 =>
  return match p
    is Null => mkNull()
    else => p
val idG = <X>(x: X): X => x
val viaGen = (p: T2): T2 =>
  return match p
    is Null => idG(p)
    else => p
val a: T2 = { "kind": "a", "v": 1 }
print(if viaCall(a) == null then "null" else "val")
print(if viaCall(null) == null then "null" else "val")
print(if viaGen(a) == null then "null" else "val")
print(if viaGen(null) == null then "null" else "val")
"#;
    let rec = r#"import { print } from "std/io"
type R = { "kind": "a", "v": Int32 } | Null
val mkNull = (): Null => null
val viaCall = (p: R): R =>
  return match p
    is Null => mkNull()
    else => p
val viaIf = (p: R, c: Boolean): R => if c then mkNull() else p
val a: R = { "kind": "a", "v": 1 }
print(if viaCall(a) == null then "null" else "val")
print(if viaCall(null) == null then "null" else "val")
print(if viaIf(a, true) == null then "null" else "val")
print(if viaIf(a, false) == null then "null" else "val")
"#;
    for asan in [false, true] {
        if let Some(output) = run_asan_case(sum, asan, asan) {
            assert_eq!(output, vec!["val", "null", "val", "null"]);
        }
        if let Some(output) = run_asan_case(rec, asan, asan) {
            assert_eq!(output, vec!["val", "null", "null", "val"]);
        }
    }
}

/// #488: the expression form `x is R` and the `match is R` arm share one runtime test. A sum
/// variant with `AnyVal[]` / `AnyVal` fields (so the `is` goes through the schema walk, not a bare
/// discriminator) used to read the raw `SumNode` as a boxed value in the expression form and
/// answer `false`.
#[test]
fn test_is_expression_agrees_with_match_arm_for_sum_variants() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
import { filter, map } from "std/iter"
type Pass = { "type": "pass" }
type Fail = { "type": "fail", "message": String, "expected": AnyVal, "actual": AnyVal }
type Assertion = Pass | Fail
type TestPass = { "type": "pass", "name": String, "ms": Int64 }
type TestFail = { "type": "fail", "name": String, "failures": Assertion[], "ms": Int64 }
type TestSkip = { "type": "skip", "name": String }
type TestResult = TestPass | TestFail | TestSkip
val mk = (n: String, fs: Assertion[]): TestResult =>
  return if length(fs) == 0 then { "type": "pass", "name": n, "ms": 1 } else { "type": "fail", "name": n, "failures": fs, "ms": 1 }
val f: Fail = { "type": "fail", "message": "m", "expected": 1, "actual": null }
val r1 = mk("a", [f])
val r3 = mk("c", [])
val viaMatch = (r: TestResult): Boolean =>
  return match r
    is TestFail => true
    else => false
val viaIs = (r: TestResult): Boolean => r is TestFail
print("${toString(viaMatch(r1))} ${toString(viaIs(r1))} ${toString(viaMatch(r3))} ${toString(viaIs(r3))}")
print("${toString(r1 is TestFail)} ${toString(r3 is TestPass)} ${toString(r3 is TestSkip)}")
val all: TestResult[] = [r1, r3]
print(toString(length(all.filter(r => r is TestFail))))
print(toString(all.map(r => r is TestPass)))
"#);
    assert_eq!(out, vec!["true true false false", "true true false", "1", "[false, true]"]);
}

/// #491 review: a map-typed target (`is SM`, `SM = { String: String }`) on a raw sum goes through the
/// schema walk, which needs a boxed value (it read the raw node's refcount as a tag and answered
/// `false`), in the expression form and in a match arm. A test no record can pass (`is Null`,
/// `is String`) is answered without a box.
#[test]
fn test_is_map_target_and_non_record_tests_over_a_raw_sum() {
    let src = format!(
        "{SUM_491_TYPES}{}",
        r#"val isSM = (r: TestResult): Boolean => r is SM
val isSMm = (r: TestResult): Boolean =>
  return match r
    is SM => true
    else => false
val isNullP = (r: TestResult): Boolean => r is Null
val isStrP = (r: TestResult): Boolean => r is String
val s = mk("s", [])
val a = mk("a", [f])
print("${toString(isSM(s))} ${toString(isSM(a))} ${toString(isSMm(s))} ${toString(isSMm(a))}")
print("${toString(isNullP(s))} ${toString(isStrP(a))}")
"#
    );
    let expected = vec!["true false true false", "false false"];
    assert_eq!(run(&src), expected);
    if let Some(output) = run_asan_case(&src, true, true) {
        assert_eq!(output, expected);
    }
}

// #481: a packed record whose layout is narrower than a self-recursive alias (`{ v, next: Null }`
// into `L = { v, next: L | Null }`, and the same one level down in a field) was passed through
// with its own field offsets, so the callee read garbage / segfaulted. It is now re-projected.
#[test]
fn test_narrower_record_into_recursive_alias_is_reprojected() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"

type L = { "v": Int32, "next": L | Null }
type W = { "w": L, "tag": String }

val show = (a: L): String => toString(a)
val mk = () => { "v": 9, "next": null }
val retL = (): L =>
  val r = { "v": 5, "next": null }
  return r
val len = (a: L): Int32 =>
  val n = a["next"]
  return match n
    is Null => 1
    else => 1 + len(n)

val main = (): Null =>
  val r = { "v": 1, "next": null }
  print(show(r))
  val a: L = r
  print(toString(a))
  print(show(mk()))
  print(toString(retL()))
  val inner = { "v": 2, "next": null }
  val outer = { "v": 1, "next": inner }
  print(show(outer))
  print(toString(len(outer)))
  val wide = { "v": 7, "next": null, "extra": "x" }
  print(show(wide))
  val arr: L[] = [r]
  print(toString(arr))
  val w: W = { "w": r, "tag": "t" }
  print(toString(w))
  var cur: L = a
  cur = outer
  print(toString(len(cur)))
  null
main()
"#;
    let expected = vec![
        "{\"v\": 1, \"next\": null}",
        "{\"v\": 1, \"next\": null}",
        "{\"v\": 9, \"next\": null}",
        "{\"v\": 5, \"next\": null}",
        "{\"v\": 1, \"next\": {\"v\": 2, \"next\": null}}",
        "2",
        "{\"v\": 7, \"next\": null}",
        "[{\"v\": 1, \"next\": null}]",
        "{\"w\": {\"v\": 1, \"next\": null}, \"tag\": \"t\"}",
        "2",
    ];
    assert_eq!(run(src), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

/// #495: a reordered nullable record (`PR | Null`) passed to a `P | Null` parameter, or stored into a
/// self-recursive `Node | Null` slot (a literal field, a field set, a nested literal, a recursive call's
/// `Named | Null` parameter), is re-projected into the destination layout instead of being reinterpreted.
#[test]
fn test_reordered_nullable_record_into_param_and_recursive_slot_is_reprojected() {
    let src = r#"import { print } from "std/io"
type P = { "name": String, "n": Int32 }
type PR = { "n": Int32, "name": String }
type Node = { "v": Int32, "name": String, "next": Node | Null }
type NodeR = { "name": String, "next": Node | Null, "v": Int32 }
val mkP = (i: Int32): PR | Null => if i > 0 then { "n": i, "name": "nm${i}" } else null
val takeP = (p: P | Null): String => if p == null then "none" else p["name"]
val mk = (i: Int32): NodeR => { "name": "n${i}", "next": null, "v": i }
val mkN = (i: Int32): NodeR | Null => if i > 0 then mk(i) else null
val wrap = (i: Int32): Node => { "v": 0, "name": "head", "next": mkN(i) }
val show = (n: Node): String =>
  val nx = n["next"]
  return if nx == null then "${n["name"]}:end" else "${n["name"]}->${nx["name"]}/${nx["v"]}"
val len = (n: Node | Null, acc: Int32): Int32 => if n == null then acc else len(n["next"], acc + n["v"])
val chain = (i: Int32): Node => { "v": 100, "name": "c", "next": { "v": 10, "name": "m", "next": mkN(i) } }
val asField = (i: Int32): String =>
  var h: Node = { "v": 1, "name": "h", "next": null }
  h["next"] = mkN(i)
  val nx = h["next"]
  return if nx == null then "nil" else nx["name"]
val viaVar = (i: Int32): String =>
  var x: Node | Null = null
  x = mkN(i)
  return if x == null then "nil" else "${x["name"]}:${x["v"]}"
print(takeP(mkP(5)))
print(takeP(mkP(0)))
print(show(wrap(6)))
print(show(wrap(0)))
print(len(mkN(3), 0))
print(len(chain(4), 0))
print(asField(2))
print(asField(0))
print(viaVar(6))
print(viaVar(0))
"#;
    let expected = vec!["nm5", "none", "head->n6/6", "head:end", "3", "114", "n2", "nil", "n6:6", "nil"];
    assert_eq!(run(src), expected);
    assert_eq!(run_env(src, &[("LIN_VERIFY_RC", "exact")]), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

/// #529 review: a union target with a dynamic member (`{ "x": Int32 } | AnyVal`) takes the literal as is.
#[test]
fn test_literal_into_a_union_with_anyval_is_not_converted() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
val run = (j: AnyVal) =>
  val p: { "x": Int32 } | AnyVal = { "x": j["a"] }
  print(toString(p))
run({ "a": 21 })
run({ "a": "str" })
"#;
    assert_eq!(run(src), vec![r#"{"x": 21}"#, r#"{"x": "str"}"#]);
}

/// #493: non-record match arms over a raw record sum (`Shape = Circle | Square`, a `*SumNode`) never
/// match and are not lowered. An array arm (`is [_]`, `is [[_]]`, `is [x, ...rest]`, `has [_]`) used to
/// fail in codegen (`lin_map_get` on the node), and `is Boolean` matched every value. Literal, type-check
/// and `Null` arms, and the nullable `Shape | Null` form, agree with `x is P` (#491).
#[test]
fn test_non_record_match_arms_over_a_raw_sum_never_match() {
    let raw = r#"import { print } from "std/io"
type Circle = { "kind": "circle", "r": Int32 }
type Square = { "kind": "square", "s": Int32 }
type Shape = Circle | Square
val f = (c: Shape): String =>
  return match c
    is [_] => "arr"
    is [[_]] => "nested"
    is [x, ...rest] => "rest"
    has [_] => "has"
    is "circle" => "lit"
    is 1 => "int-lit"
    is true => "true"
    is String => "str"
    is Int32 => "int"
    is Boolean => "bool"
    is Float64 => "float"
    is Null => "null"
    is Circle => "circle"
    else => "other"
print(f({ "kind": "circle", "r": 1 }))
print(f({ "kind": "square", "s": 2 }))
"#;
    let expected = vec!["circle", "other"];
    assert_eq!(run(raw), expected);
    assert_eq!(run_env(raw, &[("LIN_VERIFY_RC", "exact")]), expected);
    if let Some(output) = run_asan_case(raw, true, true) {
        assert_eq!(output, expected);
    }
    let nullable = r#"import { print } from "std/io"
type Circle = { "kind": "circle", "r": Int32 }
type Square = { "kind": "square", "s": Int32 }
type Shape = Circle | Square
val f = (c: Shape | Null): String =>
  return match c
    is [x, ...rest] => "rest"
    is "circle" => "lit"
    is Boolean => "bool"
    is String => "str"
    is null => "null"
    is Circle => "circle"
    else => "other"
print(f({ "kind": "circle", "r": 1 }))
print(f({ "kind": "square", "s": 2 }))
print(f(null))
"#;
    assert_eq!(run(nullable), vec!["circle", "other", "null"]);
}

/// #501: converting a reordered RECURSIVE nullable record (`NodeR | Null` -> `Node | Null`) re-projects the
/// whole structure, not just the top record: `next` used to keep pointing at a `NodeR` struct, so walking the
/// list read garbage and segfaulted. Covers a list (call argument, `if` result, record field), a binary
/// tree, mutually recursive records, and a long list.
#[test]
fn test_reordered_recursive_nullable_record_is_reprojected_deeply() {
    let src = r#"import { print } from "std/io"
type Node = { "next": Node | Null, "name": String, "v": Int32 }
type NodeR = { "name": String, "next": NodeR | Null, "v": Int32 }
type T = { "l": T | Null, "r": T | Null, "k": Int32 }
type TR = { "k": Int32, "r": TR | Null, "l": TR | Null }
type A = { "b": B | Null, "a": Int32 }
type B = { "a2": A | Null, "s": String }
type AR = { "a": Int32, "b": BR | Null }
type BR = { "s": String, "a2": AR | Null }
type Holder = { "head": Node | Null, "tag": String }
val mk = (i: Int32, rest: NodeR | Null): NodeR => { "name": "n${i}", "next": rest, "v": i }
val walk = (n: Node | Null, acc: String): String => if n == null then acc else walk(n["next"], "${acc}${n["name"]}/${n["v"]};")
val conv = (r: NodeR | Null): Node | Null => r
val pick = (c: Boolean, r: NodeR | Null): Node | Null => if c then r else null
val hold = (r: NodeR | Null): Holder => { "head": r, "tag": "h" }
val sumT = (t: T | Null): Int32 => if t == null then 0 else t["k"] + sumT(t["l"]) * 10 + sumT(t["r"]) * 100
val convT = (t: TR | Null): T | Null => t
val convA = (x: AR | Null): A | Null => x
val showA = (x: A | Null): String =>
  return if x == null then "." else
    val b = x["b"]
    if b == null then "${x["a"]}" else "${x["a"]}(${b["s"]}:${showA(b["a2"])})"
val big = (n: Int32, acc: NodeR | Null): NodeR | Null => if n == 0 then acc else big(n - 1, mk(n, acc))
val count = (n: Node | Null, c: Int32): Int32 => if n == null then c else count(n["next"], c + n["v"] - n["v"] + 1)
val l = mk(1, mk(2, mk(3, null)))
val second = (n: Node | Null): String =>
  return if n == null then "nil" else
    val nx = n["next"]
    if nx == null then "nil" else nx["name"]
val q = conv(l)
print(second(q))
print(walk(q, ""))
print(walk(pick(true, l), ""))
print(walk(hold(l)["head"], ""))
val t: TR = { "k": 1, "l": { "k": 2, "l": null, "r": null }, "r": { "k": 3, "l": { "k": 4, "l": null, "r": null }, "r": null } }
print(sumT(convT(t)))
val ar: AR = { "a": 1, "b": { "s": "x", "a2": { "a": 2, "b": { "s": "y", "a2": null } } } }
print(showA(convA(ar)))
print(count(big(20000, null), 0))
print(walk(l, ""))
"#;
    let expected = vec![
        "n2", "n1/1;n2/2;n3/3;", "n1/1;n2/2;n3/3;", "n1/1;n2/2;n3/3;", "4321", "1(x:2(y:.))", "20000",
        "n1/1;n2/2;n3/3;",
    ];
    assert_eq!(run(src), expected);
    assert_eq!(run_env(src, &[("LIN_VERIFY_RC", "exact")]), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

/// #501: a recursive record that differs from the target only by NAME (same fields, same order all the
/// way down) keeps its nested pointers: at most the head node is copied, never a walk of the list.
#[test]
fn test_identically_laid_out_recursive_record_is_not_deep_reprojected() {
    let src = r#"import { print } from "std/io"
type Node = { "next": Node | Null, "name": String, "v": Int32 }
type Node2 = { "next": Node2 | Null, "name": String, "v": Int32 }
val mk = (i: Int32, rest: Node2 | Null): Node2 => { "next": rest, "name": "n${i}", "v": i }
val conv = (r: Node2 | Null): Node | Null => r
val walk = (n: Node | Null, acc: String): String => if n == null then acc else walk(n["next"], "${acc}${n["name"]};")
print(walk(conv(mk(1, mk(2, null))), ""))
"#;
    assert_eq!(run(src), vec!["n1;n2;"]);
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    fs::write(&src_path, src).unwrap();
    let out = lin_cmd()
        .env("LIN_EMIT_IR", "1")
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ll = fs::read_to_string(bin_path.with_extension("ll")).unwrap_or_default();
    let _ = fs::remove_file(&src_path);
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(bin_path.with_extension("ll"));
    // The top-level crossing may copy the head node (the names differ), but the nested `next` keeps its
    // pointer: no re-projection helper calls another (the deep walk would).
    let mut rest = ll.as_str();
    while let Some(start) = rest.find("define ptr @__lin_nrrp_") {
        let body = &rest[start..];
        let end = body.find("\n}\n").unwrap_or(body.len());
        let body = &body[..end];
        let calls = body.matches("@__lin_nrrp_").count();
        assert_eq!(calls, 1, "a deep re-projection walk was emitted for an identical layout:\n{body}");
        rest = &rest[start + end..];
    }
    assert!(!ll.contains("@__lin_nrrpw_"), "a cycle-safe walk worker was emitted for an identical layout");
}

/// #501 review: a `var`-built cyclic list (`a["next"] = b; b["next"] = a`, and a self-loop) converted
/// to another layout keeps its cycle in the copy instead of copying forever. A converted `Node2` (same
/// layout, other name) copies only the head and SHARES the chain: a write through the copy's `next`
/// is visible through the original (spec §5.9.1, ADR-025).
#[test]
fn test_cyclic_recursive_record_reprojection_preserves_the_cycle() {
    let src = r#"import { print } from "std/io"
type Node = { "next": Node | Null, "name": String, "v": Int32 }
type NodeR = { "name": String, "next": NodeR | Null, "v": Int32 }
type Node2 = { "next": Node2 | Null, "name": String, "v": Int32 }
type T = { "l": T | Null, "r": T | Null, "k": Int32 }
type TR = { "k": Int32, "r": TR | Null, "l": TR | Null }
val conv = (r: NodeR | Null): Node | Null => r
val conv2 = (r: Node2 | Null): Node | Null => r
val convT = (t: TR | Null): T | Null => t
val walk = (n: Node | Null, k: Int32, acc: String): String =>
  return if n == null || k == 0 then acc else walk(n["next"], k - 1, "${acc}${n["name"]}${n["v"]};")
val same = (n: Node | Null): Boolean =>
  return if n == null then false else
    val nx = n["next"]
    if nx == null then false else
      val nn = nx["next"]
      nn == n
val leftOfRight = (t: T | Null): Int32 =>
  return if t == null then -1 else
    val r = t["r"]
    if r == null then -2 else
      val l = r["l"]
      if l == null then -3 else l["k"]
val cut = (n: Node | Null): Null =>
  if n == null then null else
    n["next"] = null
    null
val cutT = (t: T | Null): Null =>
  if t == null then null else
    t["r"] = null
    null
val bump = (n: Node | Null): Null =>
  if n == null then null else
    val nx = n["next"]
    if nx == null then null else
      nx["v"] = 9
      null
val main = (): Null =>
  var a: NodeR = { "name": "a", "next": null, "v": 1 }
  val b: NodeR = { "name": "b", "next": a, "v": 2 }
  a["next"] = b
  val ca = conv(a)
  print(walk(ca, 5, ""))
  cut(ca)
  a["next"] = null
  var s: NodeR = { "name": "s", "next": null, "v": 1 }
  s["next"] = s
  val cs = conv(s)
  print(walk(cs, 3, ""))
  cut(cs)
  s["next"] = null
  var t: TR = { "k": 1, "r": null, "l": null }
  val u: TR = { "k": 2, "r": null, "l": t }
  t["r"] = u
  val ct = convT(t)
  print(leftOfRight(ct))
  cutT(ct)
  t["r"] = null
  val tail: Node2 = { "next": null, "name": "y", "v": 2 }
  val h: Node2 = { "next": tail, "name": "x", "v": 1 }
  bump(conv2(h))
  print(tail["v"])
  null
main()
"#;
    let expected = vec!["a1;b2;a1;b2;a1;", "s1;s1;s1;", "1", "9"];
    assert_eq!(run(src), expected);
    assert_eq!(run_env(src, &[("LIN_VERIFY_RC", "exact")]), expected);
}

/// #547: a record literal's recursive `Named | Null` field built from an `if` over two differently ordered
/// record aliases (`Node | Null` and `NodeR | Null`, merged into a boxed `Node | Null | NodeR`) is projected
/// into the field's `Node` layout. The boxed merge value was stored as the raw struct pointer: garbage
/// output and a heap-buffer-overflow. Both arms, under ASan with leak detection.
#[test]
fn test_record_field_from_if_of_reordered_recursive_aliases() {
    let src = r#"import { print } from "std/io"
import { range, for } from "std/iter"
type Node = { "next": Node | Null, "name": String, "v": Int32 }
type NodeR = { "v": Int32, "name": String, "next": NodeR | Null }
val ga: Node = { "name": "a", "next": { "name": "a2", "next": null, "v": 2 }, "v": 1 }
val gb: NodeR = { "v": 3, "name": "b", "next": { "v": 4, "name": "b2", "next": null } }
val wrap2 = (a: Node, b: NodeR, c: Boolean): Node => { "name": "w", "next": if c then a["next"] else b["next"], "v": 0 }
val show = (w: Node): String =>
  val n = w["next"]
  return if n == null then "nil" else "${w["name"]}:${n["name"]}/${n["v"]}"
range(0, 2).for(i =>
  print(show(wrap2(ga, gb, true)))
  print(show(wrap2(ga, gb, false))))
"#;
    let expected = vec!["w:a2/2", "w:b2/4", "w:a2/2", "w:b2/4"];
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
    assert_eq!(run(src), expected);
}

/// #538: a recursive record's `Named | Null` field bound by destructuring or by a match pattern, then
/// merged through an `if` with a fresh `Node | Null`, is unrolled at the binding like `n["next"]`. The
/// destructured binding was carried as a borrowed pointer the merge called fresh (a use-after-free); the
/// match binding read off the boxed scrutinee was a `TaggedVal` box read as a record (a heap overflow).
#[test]
fn test_destructured_and_matched_recursive_field_through_if_merge() {
    let prog = |body: &str| format!(r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ toString }} from "std/string"
type Node = {{ "v": Int32, "next": Node | Null, "s": String }}
val mk = (i: Int32): Node | Null => if i < 0 then null else {{ "v": i, "next": null, "s": "m${{toString(i)}}" }}
val head: Node = {{ "v": 0, "s": "h", "next": {{ "v": 1, "s": "a", "next": {{ "v": 2, "s": "b", "next": null }} }} }}
val f = (n: Node, i: Int32) =>
{body}
var acc = 0
range(0, 8).for(i =>
  val a = f(head, i)
  acc = acc + (if a == null then 0 else a["v"]))
print(acc)
"#);
    let destructure = prog("  val { next } = n\n  return if i % 2 == 0 then next else mk(i)");
    let matched = prog("  return match n\n    is { \"next\": nx } => if i % 2 == 0 then nx else mk(i)");
    for src in [&destructure, &matched] {
        if let Some(output) = run_asan_case(src, true, true) {
            assert_eq!(output, vec!["20"]);
        }
        assert_eq!(run(src), vec!["20"]);
    }
}

// #612: a function returning `Tree | Null` out of `tr["children"][0]` (the same bare-`Named`
// recursive array element as #569, now flowing into a nullable-record return) handed the element's
// box back as the raw nullable sealed pointer — ASan reported a heap-buffer-overflow reading past
// the 16-byte box. Checked under ASan and for leak growth, since the projection is a fresh
// allocation the caller owns.
#[test]
fn test_recursive_array_element_returned_as_nullable_record() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
type Tree = { "value": Int32, "children": Tree[] }
val firstChild = (tr: Tree): Tree | Null => if length(tr["children"]) == 0 then null else tr["children"][0]
val childAt = (tr: Tree, i: Int32): Tree | Null => tr["children"][i]
val t: Tree = { "value": 1, "children": [{ "value": 2, "children": [] }, { "value": 3, "children": [{ "value": 4, "children": [] }] }] }
val c = firstChild(t)
print(if c is Null then "none" else c["value"].toString())
val c2 = childAt(t, 1)
print(if c2 is Null then "none" else c2["value"].toString())
val leaf: Tree = { "value": 9, "children": [] }
print(if firstChild(leaf) is Null then "none" else "some")
val g = childAt(t, 1)
print(if g is Null then "none" else toString(length(g["children"])))
val gc = if g is Null then null else firstChild(g)
print(if gc is Null then "none" else gc["value"].toString())
"#;
    let expected = vec!["2", "3", "none", "1", "4"];
    assert_eq!(run(src), expected);

    // The issue's exact shape: the tree comes from `fromJson`, and the unguarded
    // `tr["children"][0]` is returned as `Tree | Null`. Also under the exact ownership verifier
    // (a main-module recursive `Tree` literal trips it independently of this fix).
    let src = r#"import { print } from "std/io"
type Tree = { "value": Int32, "children": Tree[] }
val firstChild = (tr: Tree): Tree | Null => tr["children"][0]
val r = Tree.fromJson({ "value": 1, "children": [{ "value": 2, "children": [{ "value": 7, "children": [] }] }] })
if r is Tree then
  val c = firstChild(r)
  print(if c is Null then -1 else c["value"])
  val g = if c is Null then null else firstChild(c)
  print(if g is Null then -1 else g["value"])
"#;
    let expected = vec!["2", "7"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);

    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for }} from "std/iter"
import {{ length }} from "std/array"
type Tree = {{ "value": Int32, "children": Tree[] }}
val firstChild = (tr: Tree): Tree | Null => if length(tr["children"]) == 0 then null else tr["children"][0]
val kid = (tr: Tree): Tree => tr["children"][0]
var t = 0
range(0, {n}).for(i =>
  val tr: Tree = {{ "value": i, "children": [{{ "value": i + 1, "children": [{{ "value": i + 2, "children": [] }}] }}] }}
  val c = firstChild(tr)
  t = t + (if c is Null then 0 else c["value"]) + kid(tr)["value"]
)
print(t + 1000000)
"#
        )
    };
    // (prints a value past the runtime's small-int string cache, so both legs have the same baseline)
    for (mode, env) in [("default", &[] as &[(&str, &str)])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("rec_elem_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(300), &format!("rec_elem_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

// #705 review: a recursive record's `Tree[]` field holding an array built by `map`/`filter` keeps the
// combinator's pointer-backed (0xFD) sealed-array storage; only a literal / `fromJson` array is the
// tagged (0xFF) form. The #569 unroll made `t["kids"][i]` a sealed-record read, and codegen read the
// element with the raw tagged-slot accessor, treating a 0xFD struct pointer as a box (a segfault). The
// read now goes through the elem_tag-dispatching accessor and projects whatever storage it finds.
#[test]
fn test_recursive_array_field_built_by_map_or_filter_reads_elements() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, map, filter, reduce } from "std/iter"
type Tree = { "v": Int32, "kids": Tree[] }
val mk = (i: Int32): Tree => { "v": i, "kids": [] }
val sum = (x: Tree): Int32 => x["v"] + x["kids"].reduce(0, (acc, k) => acc + sum(k))
val firstKid = (x: Tree): Tree => x["kids"][0]
val kidOrNull = (x: Tree, i: Int32): Tree | Null => x["kids"][i]
val t: Tree = { "v": 1, "kids": range(0, 3).map(i => mk(i)) }
print(t["kids"][1]["v"])
val t2: Tree = { "v": 1, "kids": t["kids"].map(k => k) }
print(t2["kids"][2]["v"])
val t3: Tree = { "v": 1, "kids": t["kids"].filter(k => k["v"] > 0) }
print(t3["kids"][1]["v"])
val ks = range(0, 4).map(i => mk(i * 10))
val t4: Tree = { "v": 1, "kids": ks }
print(t4["kids"][3]["v"])
val inner = (n: Int32): Int32 =>
  val tt: Tree = { "v": 1, "kids": range(0, n).map(i => mk(i + 100)) }
  return tt["kids"][1]["v"]
print(inner(3))
print(toString(t["kids"][1]))
val k = t["kids"][2]
print(k["v"])
print(firstKid(t3)["v"])
val q = kidOrNull(t4, 2)
print(if q is Null then -1 else q["v"])
val deep: Tree = { "v": 1, "kids": range(0, 2).map(i => { "v": i, "kids": range(0, 2).map(j => mk(j + 7)) }) }
print(sum(deep))
print(deep["kids"][1]["kids"][1]["v"])
print(sum(firstKid(firstKid(deep))))
"#;
    let expected = vec!["1", "2", "2", "30", "101", r#"{"v": 1, "kids": []}"#, "2", "1", "20", "32", "8", "7"];
    assert_eq!(run(src), expected);

    let prog = |n: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ range, for, map }} from "std/iter"
type Tree = {{ "v": Int32, "kids": Tree[] }}
val mk = (i: Int32): Tree => {{ "v": i, "kids": [] }}
var s = 0
range(0, {n}).for(i =>
  val t: Tree = {{ "v": i, "kids": range(0, 3).map(j => mk(i + j)) }}
  val k = t["kids"][1]
  s = s + k["v"] + t["kids"][2]["v"]
)
print(s + 1000000)
"#
        )
    };
    for (mode, env) in [("default", &[] as &[(&str, &str)])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("rec_map_kids_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(300), &format!("rec_map_kids_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

// #705 review: an ARRAY destructure of a recursive `Tree[]` field binds the element the way `xs[i]`
// reads it (unrolled to the record body, #569), so a destructured element returned as `: Tree` is
// projected rather than handing back the array's box. And the `Named | Null` type-argument unroll
// (#566) routes `reverse`/`sortBy` over a `(N | Null)[]` self-reference field to the boxed fallback.
#[test]
fn test_recursive_record_array_destructure_and_nullable_elem_combinators() {
    let src = r#"import { print } from "std/io"
import { reduce } from "std/iter"
type Tree = { "v": Int32, "kids": Tree[] }
val sum = (x: Tree): Int32 => x["v"] + x["kids"].reduce(0, (acc, k) => acc + sum(k))
val firstDes = (x: Tree): Tree =>
  val [k, ..._r] = x["kids"]
  return k
val firstM = (x: Tree): Tree =>
  return match x["kids"]
    has [k, ..._r] => k
    else => x
val secondM = (x: Tree): Tree =>
  return match x["kids"]
    is [_, k] => k
    else => x
val t: Tree = { "v": 1, "kids": [{ "v": 2, "kids": [] }, { "v": 3, "kids": [{ "v": 4, "kids": [] }, { "v": 5, "kids": [] }] }] }
val [a, b] = t["kids"]
print(a["v"])
print(sum(b))
print(sum(firstDes(b)))
print(firstDes(t)["v"])
print(sum(firstM(t)))
print(sum(secondM(t)))
print(sum(firstM(secondM(t))))
"#;
    let expected = vec!["2", "12", "4", "2", "2", "12", "4"];
    assert_eq!(run(src), expected);

    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { map } from "std/iter"
import { reverse, sortBy, length } from "std/array"
type N = { "v": Int32, "ks": (N | Null)[] }
val leaf = (i: Int32): N => { "v": i, "ks": [] }
val n: N = { "v": 0, "ks": [leaf(3), null, leaf(1), leaf(2)] }
val vOf = (x: N | Null): Int32 => if x is Null then -1 else x["v"]
print(n["ks"].reverse().map(vOf))
print(n["ks"].sortBy(vOf).map(vOf))
val r = n["ks"].reverse()
val r0 = r[0]
print(if r0 is Null then "null" else toString(r0))
print(length(n["ks"]))
"#;
    let expected = vec!["[2, 1, -1, 3]", "[-1, 1, 2, 3]", r#"{"v": 2, "ks": []}"#, "4"];
    assert_eq!(run(src), expected);
}

/// #563: an array-pattern element over a recursive nullable record (`(T | Null)[]`) is unrolled one
/// level (PERFORMANCE.md § Nullable records) like `xs[0]` is, in a match, a `val`, a parameter and a parameter array pattern.
/// The match bound a box as a raw record pointer (heap-buffer-overflow).
#[test]
fn test_array_pattern_elements_over_recursive_nullable_record_are_unrolled() {
    let src = r#"import { print } from "std/io"
import { for, range } from "std/iter"
import { length } from "std/array"
type T = { "v": Int32, "kids": (T | Null)[] }
val f = (n: T) =>
  return match n
    is { "kids": [k0, _] } => k0
    else => null
val g = (n: T) =>
  val [a, _] = n["kids"]
  return a
val h = ({ "kids": [b, _] }: T) => b
val q = ([c, ...rest]: (T | Null)[]) => if rest.length() > 0 then c else null
val show = (x: T | Null): String => if x == null then "nil" else "${x["v"]}"
range(0, 2).for(i =>
  val leaf: T = { "v": i, "kids": [] }
  val n: T = { "v": 100, "kids": [leaf, null] }
  print(show(f(n)))
  print(show(g(n)))
  print(show(h(n)))
  print(show(q(n["kids"])))
  print(show(if i % 2 == 0 then f(n) else leaf)))
"#;
    let expected = vec!["0", "0", "0", "0", "0", "1", "1", "1", "1", "1"];
    assert_eq!(run(src), expected);
    if let Some(output) = run_asan_case_full(src, None, true, true, false) {
        assert_eq!(output, expected);
    }
}

/// #567: object patterns over a nullable sum (`Expr | Null`) bind their recursive children as raw
/// sum nodes, as over a plain sum; the scrutinee was boxed and each child bound as a box read as a
/// node (a non-exhaustive trap, a heap-buffer-overflow under ASan).
#[test]
fn test_object_patterns_over_nullable_sum_bind_raw_children() {
    let src = r#"import { print } from "std/io"
type Num = { "k": "num", "n": Int32 }
type Add = { "k": "add", "l": Expr, "r": Expr }
type Expr = Num | Add
type H = { "e": Expr | Null, "tag": Int32 }
val ev = (e: Expr | Null): Int32 => match e
  is Null => 0
  is { "k": "num", "n": n } => n
  is { "k": "add", "l": l, "r": r } => ev(l) + ev(r)
val e: Expr | Null = { "k": "add", "l": { "k": "num", "n": 2 }, "r": { "k": "add", "l": { "k": "num", "n": 3 }, "r": { "k": "num", "n": 4 } } }
print(ev(e))
print(ev(null))
val h: H = { "e": { "k": "add", "l": { "k": "num", "n": 5 }, "r": { "k": "num", "n": 1 } }, "tag": 0 }
print(ev(h["e"]))
"#;
    let expected = vec!["9", "0", "6"];
    assert_eq!(run(src), expected);
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output, expected);
    }
}

/// PR #615 review (1): destructuring a SUM-typed value (`val { .. } = e`, and the parameter form) reads each
/// field as `e["k"]`, which dispatches on the node's variant. A fixed-offset `FieldGet` read garbage for the
/// other variant (`null 2162784`) and leaked the node.
#[test]
fn test_pattern_destructure_sum_value_reads_by_variant() {
    let src = format!(r#"import {{ print }} from "std/io"
{PR615_EXPR}val show = (e: Expr) =>
  val {{ "n": n, "k": k }} = e
  return print("${{k}} ${{n}}")
val show2 = ({{ "k": k2, "n": n2 }}: Expr) => print("${{k2}} ${{n2}}")
show(mk(1))
show(mk(0))
show2(mk(1))
show2(mk(0))
"#);
    assert_pattern_review_both_modes(&src, &["add null", "num 7", "add null", "num 7"], true);
}

/// PR #615 review (2): a `...rest` arm in a match over a raw nullable sum (`Expr | Null`) materialises the node
/// before `ObjectRest`, which otherwise read the raw `*SumNode` as a box (a misaligned-pointer panic).
#[test]
fn test_pattern_match_nullable_sum_object_rest_arm() {
    let src = format!(r#"import {{ print }} from "std/io"
import {{ keys }} from "std/object"
import {{ length }} from "std/array"
{PR615_EXPR}val f = (x: Expr | Null): Int32 => match x
  is Null => 0
  is {{ "k": "add", ...rest }} => rest.keys().length()
  else => 1
val g = (x: Expr | Null): Int32 => match x
  is Null => 0
  is {{ "k": "add", "l": {{ "k": "num", ...inner }} }} => inner.keys().length()
  else => 1
print(f(mk(1)))
print(f(mk(0)))
print(f(null))
val h = (x: Expr): Int32 => match x
  is {{ "k": "add", ...rest }} => rest.keys().length()
  else => 1
print(g(mk(1)))
print(g(mk(0)))
print(h(mk(1)))
print(h(mk(0)))
"#);
    assert_pattern_review_both_modes(&src, &["2", "1", "0", "1", "1", "2", "1"], true);
}

/// PR #615 review (4): `has {}` / `is {}` matches any object, a kept-packed sum node (`TAG_SUMNODE`) included,
/// as `lin_value_has_field` treats it.
#[test]
fn test_pattern_has_empty_object_matches_sum_node() {
    let src = format!(r#"import {{ print }} from "std/io"
{PR615_EXPR}val e: Expr = {{ "k": "num", "n": 3 }}
val m: AnyVal = {{ "x": e, "s": "str" }}
val a = match m["x"]
  has {{}} => "obj"
  else => "other"
val b = match m["x"]
  is {{}} => "obj"
  else => "other"
val c = match m["s"]
  has {{}} => "obj"
  else => "other"
print(a)
print(b)
print(c)
"#);
    assert_pattern_review_both_modes(&src, &["obj", "obj", "other"], true);
}

#[test]
fn test_field_write_through_sum_typed_var_needs_a_narrowed_variant() {
    let prelude = r#"type Nil = { "k": "nil" }
type Cons = { "k": "cons", "v": Int64, "rest": L }
type L = Nil | Cons
var a: L = { "k": "cons", "v": 1, "rest": { "k": "nil" } }
"#;
    let msg = "cannot assign to a field of a sum-typed value";
    for body in [
        "a[\"v\"] = 99\n",
        "if a is Cons then\n  a[\"rest\"][\"k\"] = \"nil\"\n",
        "if a is Cons then\n  a[\"k\"] = \"nil\"\n",
        "if a is Cons then\n  a[\"nope\"] = 1\n",
        "if a is Nil then\n  a[\"v\"] = 1\n",
    ] {
        let err = run_expect_err(&format!("{prelude}{body}"));
        assert!(err.contains(msg), "{body}: got: {err}");
    }
    let err = run_expect_err(&format!("{prelude}if a is Cons then\n  a[\"v\"] = \"x\"\n"));
    assert!(!err.contains(msg) && err.contains("Int64"), "wrong value type: {err}");
}

#[test]
fn test_rebuilding_a_sum_typed_var_still_works() {
    let output = run(r#"import { print } from "std/io"
type Nil = { "k": "nil" }
type Cons = { "k": "cons", "v": Int64, "rest": L }
type L = Nil | Cons
var a: L = { "k": "cons", "v": 1, "rest": { "k": "nil" } }
if a is Cons then
  a = { "k": "cons", "v": 99, "rest": { "k": "nil" } }
print(a["k"])
"#);
    assert_eq!(output, vec!["cons"]);
}

/// Typed equality over record arrays (live, frozen, scalar-only), `String | Null` against a
/// literal, mixed-type unions, and sum values read out of an array.
#[test]
fn test_typed_equality_arrays_and_union_literals() {
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { push } from "std/array"
import { range, for, reduce } from "std/iter"
import { frozen } from "std/async"

type P = { "name": String, "x": Int64 }
type Q = { "x": Int64, "y": Int64 }
val show = (label: String, b: Boolean) => print("${label}: ${toString(b)}")
val mkArr = (n: Int64, last: Int64): P[] =>
  return range(0, n).reduce([], (acc: P[], i: Int64): P[] =>
    push(acc, { "name": "n${i}", "x": if i == n - 1 then last else i })
    return acc
  )
val a1 = mkArr(5, 4)
val a2 = mkArr(5, 4)
val a3 = mkArr(5, 9)
val a4 = mkArr(4, 3)
show("arr eq", a1 == a2)
show("arr ne", a1 != a2)
show("arr last differs", a1 == a3)
show("arr len differs", a1 == a4)
show("arr self", a1 == a1)
show("arr empty", mkArr(0, 0) == mkArr(0, 0))
val f1 = frozen(mkArr(5, 4))
show("frozen vs live", f1 == a1)
show("live vs frozen", a1 == f1)
show("frozen vs frozen", f1 == frozen(mkArr(5, 4)))
show("frozen vs differs", f1 == a3)
val qa: Q[] = [{ "x": 1, "y": 2 }, { "x": 3, "y": 4 }]
val qb: Q[] = [{ "x": 1, "y": 2 }, { "x": 3, "y": 4 }]
val qc: Q[] = [{ "x": 1, "y": 2 }, { "x": 3, "y": 5 }]
show("scalar rec arr eq", qa == qb)
show("scalar rec arr ne", qa == qc)

val names: (String | Null)[] = [null, "a", "lit", "lit!", ""]
range(0, 5).for(i =>
  val s = names[i]
  print("${toString(i)} ${toString(s == "lit")} ${toString(s != "lit")} ${toString("lit" == s)} ${toString(s == "")}")
)
val mixed: (String | Int32 | Null)[] = [null, "lit", 5, "x"]
range(0, 4).for(i =>
  val s = mixed[i]
  print("m${toString(i)} ${toString(s == "lit")} ${toString(s == "x")}")
)
type R = { "kind": "r", "n": Int32 }
type T = { "kind": "t", "s": String }
type U = R | T
val us: U[] = [{ "kind": "r", "n": 1 }, { "kind": "t", "s": "a" }, { "kind": "r", "n": 1 }, { "kind": "t", "s": "b" }]
range(0, 4).for(i =>
  print("u${toString(i)} ${toString(us[i] == us[0])} ${toString(us[i] == us[1])}")
)
"#;
    assert_eq!(run(src), vec![
        "arr eq: true",
        "arr ne: false",
        "arr last differs: false",
        "arr len differs: false",
        "arr self: true",
        "arr empty: true",
        "frozen vs live: true",
        "live vs frozen: true",
        "frozen vs frozen: true",
        "frozen vs differs: false",
        "scalar rec arr eq: true",
        "scalar rec arr ne: false",
        "0 false true false false",
        "1 false true false false",
        "2 true false true false",
        "3 false true false false",
        "4 false true false true",
        "m0 false false",
        "m1 true false",
        "m2 false false",
        "m3 false true",
        "u0 true false",
        "u1 false true",
        "u2 true false",
        "u3 false false",
    ]);
}

/// A 200k-node linear sum chain compares equal in constant stack (the last self-child of a variant
/// is compared by a jump to the function entry), under a 1 MiB stack limit, optimised or not.
#[cfg(target_os = "linux")]
#[test]
fn test_typed_equality_deep_sum_chain_constant_stack() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_{}.lin", id));
    let bin_path = ws.join(format!("target/lin_test_{}", id));
    let src = r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, reduce } from "std/iter"
type L = { "k": "leaf" } | { "k": "node", "next": L }
val chain = (n: Int64): L =>
  return range(0, n).reduce({ "k": "leaf" }, (acc: L, i: Int64): L => { "k": "node", "next": acc })
val a = chain(200000)
print(toString(a == chain(200000)))
print(toString(a == chain(199999)))
"#;
    fs::write(&src_path, src).unwrap();
    for no_opt in [false, true] {
        let mut cmd = lin_cmd();
        cmd.args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()]);
        if no_opt { cmd.env("LIN_NO_OPT", "1"); } else { cmd.env_remove("LIN_NO_OPT"); }
        let compile = cmd.current_dir(&ws).output().expect("failed to invoke lin binary — run `cargo build -p lin` first");
        assert!(compile.status.success(), "compilation failed: {}", String::from_utf8_lossy(&compile.stderr));
        let out = Command::new("sh")
            .arg("-c")
            .arg("ulimit -s 1024; exec \"$0\"")
            .arg(&bin_path)
            .output()
            .expect("failed to run compiled binary");
        assert!(
            out.status.success(),
            "runtime error (no_opt={no_opt}): {}\nstdout: {}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "true\nfalse");
    }
    let _ = fs::remove_file(&src_path);
    let _ = fs::remove_file(&bin_path);
}

#[test]
fn test_sum_chain_through_var_and_reduce_is_linear() {
    let src = sum_chain_program(50000, "print(toString(viaVar(N)))\nprint(toString(viaReduce(N)))");
    assert_eq!(run(&src), vec!["1249975000", "1249975000"]);
}

/// #692 review: the chain's sum child is kept packed only into the sum's own recursive slot. A sum-typed
/// value stored into an `AnyVal`-typed field of another sum's variant is materialized, so it
/// prints, compares and narrows like any object.
#[test]
fn test_sealed_variant_into_sum_non_recursive_sum_field_is_materialized() {
    let out = run(r##"import { print } from "std/io"
import { toString } from "std/string"
type Nil = { "k": "nil" }
type Cons = { "k": "cons", "v": Int64, "rest": L }
type L = Nil | Cons
type B = { "t": "x" }
type AA = { "t": "w", "inner": AnyVal }
type WW = AA | B
val run = (): Null =>
  val l: L = { "k": "cons", "v": 1, "rest": { "k": "nil" } }
  var x: WW = { "t": "x" }
  x = { "t": "w", "inner": l }
  print(toString(x))
  match x
    is AA =>
      print(toString(x["inner"]))
      print(toString(x["inner"] == x["inner"]))
    else => print("no")
  null
run()
"##);
    assert_eq!(
        out,
        vec![
            r##"{"t": "w", "inner": {"k": "cons", "v": 1, "rest": {"k": "nil"}}}"##,
            r##"{"k": "cons", "v": 1, "rest": {"k": "nil"}}"##,
            "true",
        ]
    );
}

#[test]
fn test_recursive_record_array_field_crosses_into_packed_array_slots() {
    let body = r#"range(0, 2).for(i =>
  val t: Tree = { "v": 1, "kids": [{ "v": 2, "kids": [leaf(5)] }, leaf(3)] }
  print(fi(t["kids"]))
  print(sumAll(t["kids"]))
  val ks: Tree[] = t["kids"]
  print(ks[1]["v"])
  print(fi(kidsOf(t)))
  print(countT(t))
  val m: Tree = { "v": 7, "kids": range(0, 3).map(j => leaf(j + 10)) }
  print(fi(m["kids"]))
  print(sumAll(m["kids"]))
  val f: Tree = { "v": 8, "kids": m["kids"].filter(k => k["v"] > 10) }
  print(fi(f["kids"]))
  print(fi(t["kids"][0]["kids"]))
  val p: Pair = { "name": "a", "items": [{ "name": "b", "items": [], "w": 1.5 }], "w": 0.5 }
  print(firstName(p["items"]))
  return print(firstName(p["items"][0]["items"]))
)
"#;
    let src = format!("{RECURSIVE_ARRAY_BOUNDARY_DECLS}{body}");
    let once = ["2", "10", "3", "2", "4", "10", "33", "11", "5", "b", "-"];
    let expected: Vec<&str> = once.iter().chain(once.iter()).copied().collect();
    assert_eq!(run(&src), expected);

    // Exact ownership verifier: the tree comes from `fromJson` (a nested recursive literal trips
    // the verifier independently, #704).
    let src = format!(
        "{RECURSIVE_ARRAY_BOUNDARY_DECLS}{}",
        r#"val r = Tree.fromJson({ "v": 1, "kids": [{ "v": 2, "kids": [{ "v": 5, "kids": [] }] }, { "v": 3, "kids": [] }] })
if r is Tree then
  print(fi(r["kids"]))
  print(sumAll(r["kids"]))
  val ks: Tree[] = r["kids"]
  print(ks[1]["v"])
  print(fi(kidsOf(r)))
  print(countT(r))
"#
    );
    assert_eq!(run_rc_exact(&src), vec!["2", "10", "3", "2", "4"]);

    let prog = |n: u32| {
        format!(
            "{RECURSIVE_ARRAY_BOUNDARY_DECLS}var tot = 0\nrange(0, {n}).for(i =>\n  val t: Tree = {{ \"v\": i, \"kids\": [{{ \"v\": 2, \"kids\": [leaf(5)] }}, leaf(3)] }}\n  val m: Tree = {{ \"v\": 7, \"kids\": range(0, 3).map(j => leaf(j + 10)) }}\n  val ks: Tree[] = t[\"kids\"]\n  tot = tot + fi(t[\"kids\"]) + sumAll(t[\"kids\"]) + ks[1][\"v\"] + fi(kidsOf(t)) + countT(t) + sumAll(m[\"kids\"])\n)\nprint(tot + 1000000)\n"
        )
    };
    for (mode, env) in [("default", &[][..])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("rec_arr_bnd_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(300), &format!("rec_arr_bnd_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

#[test]
fn test_recursive_record_array_field_push_and_nullable_elem_reads() {
    let body = r#"range(0, 2).for(i =>
  val n: N = { "s": "root", "ks": [ln("k0"), null, ln("k2"), ln("k3")] }
  print(name(n["ks"].filter(x => x is Null || x["s"] != "k2")[2]))
  n["ks"].for(x => print(if x is Null then "N" else x["s"]))
  val m: N = { "s": "m", "ks": range(0, 4).map(j => if j == 1 then null else ln("m${j}")) }
  print(name(m["ks"].filter(x => x is Null || x["s"] != "m2")[2]))
  print(m["ks"].map(x => name(x)))
  print(m["ks"].reduce(0, (a, x) => a + (if x is Null then 1 else 10)))
  push(n["ks"], ln("k4"))
  push(n["ks"], null)
  print(length(n["ks"]))
  print(name(n["ks"][4]))
  print(name(n["ks"][5]))
  val t: Tree = { "v": 1, "kids": [leaf(2), leaf(3)] }
  push(t["kids"], leaf(4))
  addKid(t, 5)
  print(t["kids"][2]["v"])
  print(t["kids"][3]["v"])
  print(length(t["kids"]))
  val mt: Tree = { "v": 1, "kids": range(0, 2).map(j => leaf(j)) }
  push(mt["kids"], leaf(9))
  print(mt["kids"][2]["v"])
  push(t["kids"][0]["kids"], leaf(7))
  return print(t["kids"][0]["kids"][0]["v"])
)
"#;
    let src = format!("{RECURSIVE_ARRAY_PUSH_NULLABLE_DECLS}{body}");
    let once = [
        "k3", "k0", "N", "k2", "k3", "m3", r#"["m0", "N", "m2", "m3"]"#, "31", "6", "k4", "N", "4", "5", "4", "9", "7",
    ];
    let expected: Vec<&str> = once.iter().chain(once.iter()).copied().collect();
    assert_eq!(run(&src), expected);

    // Exact ownership verifier over `fromJson`-built trees (#704: nested recursive literals trip it).
    let src = format!(
        "{RECURSIVE_ARRAY_PUSH_NULLABLE_DECLS}{}",
        r#"val n = N.fromJson({ "s": "root", "ks": [{ "s": "k0", "ks": [] }, null, { "s": "k2", "ks": [] }, { "s": "k3", "ks": [] }] })
val t = Tree.fromJson({ "v": 1, "kids": [{ "v": 2, "kids": [] }, { "v": 3, "kids": [] }] })
if n is N then
  print(name(n["ks"].filter(x => x is Null || x["s"] != "k2")[2]))
  n["ks"].for(x => print(if x is Null then "N" else x["s"]))
if t is Tree then
  push(t["kids"], leaf(4))
  print(t["kids"][2]["v"])
"#
    );
    assert_eq!(run_rc_exact(&src), vec!["k3", "k0", "N", "k2", "k3", "4"]);

    let prog = |k: u32| {
        format!(
            "{RECURSIVE_ARRAY_PUSH_NULLABLE_DECLS}var tot = 0\nrange(0, {k}).for(i =>\n  val n: N = {{ \"s\": \"root\", \"ks\": [ln(\"k0\"), null, ln(\"k2\"), ln(\"k3\")] }}\n  val f = n[\"ks\"].filter(x => x is Null || x[\"s\"] != \"k2\")\n  push(n[\"ks\"], ln(\"k4\"))\n  val t: Tree = {{ \"v\": 1, \"kids\": [leaf(2), leaf(3)] }}\n  push(t[\"kids\"], leaf(4))\n  addKid(t, 5)\n  tot = tot + length(f) + length(n[\"ks\"]) + t[\"kids\"][3][\"v\"]\n)\nprint(tot + 1000000)\n"
        )
    };
    for (mode, env) in [("default", &[][..])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("rec_arr_push_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(300), &format!("rec_arr_push_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

#[test]
fn test_recursive_elem_read_off_union_array_projects_nullable_record() {
    let prog = |n: u32| {
        format!(
            r#"{UNION_ARRAY_NR_DECLS}var tot = 0
range(0, {n}).for(i =>
  val tr = Tree.fromJson({{ "value": i, "children": [{{ "value": i + 1, "children": [{{ "value": 50, "children": [] }}] }}, {{ "value": 100, "children": [] }}] }})
  val c = if tr is Error then null else tr["children"][0]
  val d = if tr is Error then null else tr["children"][1]
  val p = pick(c, d)
  val q = apply(pick, null, d)
  val r = apply((a, b) => if b is Null then a else b, c, null)
  val s = second(tr)
  val g = first(tr)
  val gg = if g is Null then null else g["children"][0]
  tot = tot + (if g is Null then 0 else g["value"]) + (if p is Null then 0 else p["value"]) + (if q is Null then 0 else q["value"])
  tot = tot + (if r is Null then 0 else r["value"]) + (if s is Null then 0 else s["value"]) + (if gg is Null then 0 else gg["value"])
  tot = tot + (if first(bad) is Null then 0 else 1000)
)
print(tot + 1000000)
"#
        )
    };
    // Each iteration adds 3 * (i + 1) + 100 + 100 + 50.
    let src = prog(5);
    let expected = vec!["1001295"];
    assert_eq!(run(&src), expected);
    assert_eq!(run_rc_exact(&src), expected);
    let (Some(a), Some(b)) = (
        live_allocs_with_leak_runtime(&prog(10), "union_arr_nr_a"),
        live_allocs_with_leak_runtime(&prog(300), "union_arr_nr_b"),
    ) else {
        return;
    };
    assert_eq!(a, b, "live allocations grew with the iteration count ({a} -> {b})");
}

#[test]
fn test_recursive_record_array_field_writes_through_packed_params_and_aliases_are_visible() {
    let prog = |k: u32| {
        format!("{RECURSIVE_ARRAY_ALIAS_DECLS}range(0, {k}).for(i =>\n{RECURSIVE_ARRAY_ALIAS_LITERAL_BODY}{RECURSIVE_ARRAY_ALIAS_JSON_BODY})\n")
    };
    let lit = ["3", "4", "4", "5", "5", "77", "42", "42", "55", "127", "3", "2", "20"];
    let json = ["2", "77", "43", "120"];
    let once: Vec<&str> = lit.iter().chain(json.iter()).copied().collect();
    let expected: Vec<&str> = once.iter().chain(once.iter()).copied().collect();
    let src = prog(2);
    assert_eq!(run(&src), expected);
    // ASan with the leak detector (not the exact verifier: nested recursive literals trip it, #704).
    if let Some(out) = run_asan_case_full(&src, None, true, true, false) {
        assert_eq!(out, expected);
    }

    // The exact ownership verifier over the `fromJson`-built tree.
    let src = format!("{RECURSIVE_ARRAY_ALIAS_DECLS}range(0, 2).for(i =>\n{RECURSIVE_ARRAY_ALIAS_JSON_BODY})\n");
    let json2: Vec<&str> = json.iter().chain(json.iter()).copied().collect();
    assert_eq!(run_rc_exact(&src), json2);

    for (mode, env) in [("default", &[][..])] {
        let (Some(a), Some(b)) = (
            live_allocs_with_leak_runtime_env(&prog(10), &format!("rec_arr_alias_a_{mode}"), env),
            live_allocs_with_leak_runtime_env(&prog(300), &format!("rec_arr_alias_b_{mode}"), env),
        ) else {
            return;
        };
        assert_eq!(a, b, "{mode}: live allocations grew with the iteration count ({a} -> {b})");
    }
}

#[test]
fn test_nested_sum_literal_inside_sum_array_literal_736() {
    let prog = |k: u32| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ join }} from "std/string"
import {{ map, for, range }} from "std/iter"
type Circle = {{ "kind": "circle", "r": Float64 }}
type Group = {{ "kind": "group", "items": Shape[], "name": String }}
type Shape = Circle | Group
val describe = (s: Shape): String =>
  return match s
    is Circle => "C"
    is Group => "G(${{s["name"]}}:[${{join(s["items"].map(describe), ",")}}])"
val mkC = (i: Int32): Shape => {{ "kind": "circle", "r": 1.0 }}
range(0, {k}).for(i =>
  val g: Shape = {{ "kind": "group", "name": "g${{i}}", "items": [mkC(1), {{ "kind": "group", "name": "inner", "items": [mkC(3), {{ "kind": "circle", "r": 2.0 }}] }}] }}
  return print(describe(g))
)
"#
        )
    };
    assert_looped_program_sound(&prog, &["G(g0:[C,G(inner:[C,C])])", "G(g1:[C,G(inner:[C,C])])"], "nested_sum_lit_736");
}

/// #692: a sum literal assigned to a sum-typed `var`, or returned from an un-annotated `reduce`
/// callback whose accumulator is a sum, is built straight into a packed node. Each step costs about one
/// allocation (the node), not a sealed record plus a materialized and re-projected chain.
#[test]
fn test_sum_literal_through_var_and_reduce_allocates_one_node_per_step() {
    let program = |n: u32| {
        format!(
            r##"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ for, range, reduce }} from "std/iter"
type Nil = {{ "k": "nil" }}
type Cons = {{ "k": "cons", "v": Int64, "rest": L }}
type L = Nil | Cons
val viaVar = (n: Int32): Int64 =>
  var acc: L = {{ "k": "nil" }}
  range(0, n).for(i => acc = {{ "k": "cons", "v": i, "rest": acc }})
  return match acc
    is Cons => acc["v"]
    else => 0
val viaReduce = (n: Int32): Int64 =>
  val nil: L = {{ "k": "nil" }}
  val r: L = range(0, n).reduce(nil, (a, i) => {{ "k": "cons", "v": i, "rest": a }})
  return match r
    is Cons => r["v"]
    else => 0
print(toString(viaVar({n}) + viaReduce({n})))
"##
        )
    };
    assert_eq!(run(&program(1000)), vec!["1998"]);
    assert_eq!(run(&program(3000)), vec!["5998"]);
    if std::env::var_os("LIN_SANITIZE").is_some() {
        return;
    }
    let small = leak_counts_with_leak_runtime_env(&program(1000), "sumalloc_a", &[]);
    let big = leak_counts_with_leak_runtime_env(&program(3000), "sumalloc_b", &[]);
    let (Some((_, total_a)), Some((_, total_b))) = (small, big) else {
        return;
    };
    let per_step = (total_b - total_a) as f64 / 2000.0;
    assert!(per_step <= 3.5, "{per_step} allocations per step for two chains (expected about 3)");
}

/// A named variant record whose recursive child is `L | Null`, returned from a function and stored into
/// a sum-typed var, keeps the child as a packed node. Every consumer of the record sees the same value
/// as before: print, `==`, JSON, a worker transfer, a map slot, `keys`.
#[test]
fn test_named_variant_record_with_nullable_sum_child_keeps_the_child_packed() {
    let out = run(r##"import { print } from "std/io"
import { toString } from "std/string"
import { for, range, while } from "std/iter"
import { keys } from "std/object"
import { toJson } from "std/json"
import { async, await } from "std/async"
type Leaf = { "k": "leaf" }
type Node = { "k": "node", "v": Int32, "next": L | Null }
type L = Leaf | Node
val mk = (i: Int32, a: L): Node => { "k": "node", "v": i, "next": a }
val sumList = (l: L): Int32 =>
  var cur: L | Null = l
  var total: Int32 = 0
  while(() =>
    match cur
      is Node =>
        total = total + cur["v"]
        cur = cur["next"]
        true
      else => false
  )
  return total
val build = (n: Int32): L =>
  var acc: L = { "k": "leaf" }
  range(0, n).for(i => acc = mk(i, acc))
  return acc
val a = build(3)
print(toString(a))
print(toString(a == build(3)))
print(toString(sumList(build(1000))))
val n: Node = mk(7, a)
print(toString(n["next"]))
val any: AnyVal = n
print(toString(any["next"]))
print(toJson(n))
val nStr = toString(n)
print(await(async(() => nStr)))
val m: { String: Node } = { "x": n }
print(toString(m["x"]["v"]))
print(toString(keys(n)))
"##);
    let a = r##"{"k": "node", "v": 2, "next": {"k": "node", "v": 1, "next": {"k": "node", "v": 0, "next": {"k": "leaf"}}}}"##;
    let n = r##"{"k": "node", "v": 7, "next": {"k": "node", "v": 2, "next": {"k": "node", "v": 1, "next": {"k": "node", "v": 0, "next": {"k": "leaf"}}}}}"##;
    let j = r##"{"k":"node","v":7,"next":{"k":"node","v":2,"next":{"k":"node","v":1,"next":{"k":"node","v":0,"next":{"k":"leaf"}}}}}"##;
    assert_eq!(out, vec![a, "true", "499500", a, a, j, n, "7", r##"["k", "v", "next"]"##]);
}

#[test]
fn test_named_variant_record_with_nullable_sum_child_chain_is_linear_in_allocations() {
    let program = |n: u32| {
        format!(
            r##"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ for, range }} from "std/iter"
type Leaf = {{ "k": "leaf" }}
type Node = {{ "k": "node", "v": Int32, "next": L | Null }}
type L = Leaf | Node
val mk = (i: Int32, a: L): Node => {{ "k": "node", "v": i, "next": a }}
val head = (l: L): Int32 =>
  return match l
    is Node => l["v"]
    else => 0
val build = (n: Int32): Int32 =>
  var acc: L = {{ "k": "leaf" }}
  range(0, n).for(i => acc = mk(i, acc))
  return head(acc)
print(toString(build({n})))
"##
        )
    };
    assert_eq!(run(&program(1000)), vec!["999"]);
    if std::env::var_os("LIN_SANITIZE").is_some() {
        return;
    }
    let small = leak_counts_with_leak_runtime_env(&program(1000), "namedchain_a", &[]);
    let big = leak_counts_with_leak_runtime_env(&program(3000), "namedchain_b", &[]);
    let (Some((live_a, total_a)), Some((live_b, total_b))) = (small, big) else {
        return;
    };
    assert_eq!(live_a, live_b, "live allocations grew with chain length: {live_a} -> {live_b}");
    let per_step = (total_b - total_a) as f64 / 2000.0;
    assert!(per_step <= 16.0, "{per_step} allocations per step (a re-projected chain costs hundreds)");
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_sums_1() {
    run_cases(&[
        ("test_sum_shared_field_name_with_different_types", r####"import { print } from "std/io"

type A = { "type": "a", "v": Int32 }
type B = { "type": "b", "v": String }
type C = { "type": "c", "w": Float64, "v": Int64 }
type S = A | B | C

val show = (s: S): String =>
  return match s
    has { "v": v } => "v=${v}"
    else => "none"

val x: S = { "type": "a", "v": 42 }
val y: S = { "type": "b", "v": "hi" }
val z: S = { "type": "c", "w": 1.5, "v": 7 }
print(show(x))
print(show(y))
print(show(z))
"####, &["v=42", "v=hi", "v=7"]),
        ("test_tagged_unions", r####"import { print } from "std/io"

val divide = (a: Float64, b: Float64): AnyVal =>
  return if b == 0.0 then { "type": "failure", "error": "div by zero" }
  else { "type": "success", "value": a / b }

val msg = match divide(10.0, 2.0)
  has { "type": "success", value } => "ok: ${value}"
  has { "type": "failure", error } => "err: ${error}"

print(msg)

val err = match divide(1.0, 0.0)
  has { "type": "success", value } => "ok: ${value}"
  has { "type": "failure", error } => "err: ${error}"

print(err)
"####, &["ok: 5.0", "err: div by zero"]),
        // A LOCAL (nested-in-a-function-body) recursive function-`val` whose RETURN type is a
        // union must be forward-declared so its body can call itself — exactly like the non-union case.
        // Before the fix, a local function whose enclosing function declared a Union/Named/Object return
        // went through the expected-type-directed block-check path (`check_expr` block-push), which —
        // unlike `infer_block` — never hoisted inner function-vals, so a recursive self-call reported
        // "Undefined variable". This also exercises two codegen fixes the type-check fix newly reached:
        //   - the TCO arg→slot store offset for a self-tail-recursive CLOSURE (the implicit env param at
        //     slot 0 must be skipped, else the counter is stored into the env slot → infinite loop);
        //   - the NullableRecord indirect-call ABI bridge (a closure returns a BOXED union; the call result
        //     must be Coerced boxed → NullableRecord so the consumer's `is T` narrowing sees a real record).
        // Annotated `T | Null` return, recursing to a base that yields a record; `is T` after must
        // narrow correctly (would print "none" if the closure-return repr were mishandled).
        ("test_local_recursive_fn_with_union_return", r####"import { print } from "std/io"
type Trip = { "id": Int32 }
val getTrip = (target: Int32): Trip | Null =>
  val scan = (i: Int32, lastFound: Trip | Null): Trip | Null =>
    return if i < 0 then lastFound
    else if i == target then scan(i - 1, { "id": i })
    else scan(i - 1, lastFound)
  return scan(20, null)
val r = getTrip(5)
if r is Trip then print("found") else print("none")
"####, &["found"]),
        // A union of a SCALAR with Error (`Int64 | Error`):
        //   (a) NARROWING under `is Error` must refine the binding to the bare scalar in the
        //       else/non-error branch, so it can flow into an `Int64`-parameter use.
        //   (b) The if/match merge that consumes the narrowed scalar alongside an int LITERAL must
        //       not MISCOMPILE its PHI. The literal `0`/`-1` defaults to Int32 while the merge result
        //       is Int64; without a width coercion at the merge the emitted PHI mixed an i32 and an
        //       i64 incoming and LLVM rejected the module ("PHI node operands are not the same type as
        //       the result"). The fix coerces the narrower-int branch to the merge's result width.
        ("test_scalar_error_union_narrows_and_phi", r####"import { print } from "std/io"
import { toString } from "std/string"
val mk = (n: Int64): Int64 | Error => if n < 0 then { "type": "error", "message": "neg" } else n
val use = (n: Int64): Int64 => n + 100
val r1 = mk(5)
val out1 = if r1 is Error then 0 else use(r1)
print(toString(out1))
val r2 = mk(0 - 3)
val out2: Int64 = match r2
  is Error => 0 - 1
  else => use(r2)
print(toString(out2))
// bare narrowed scalar as the else-arm, merged with an int literal then used in arithmetic
val r3 = mk(7)
val out3 = if r3 is Error then 0 else r3
print(toString(out3))
"####, &["105", "-1", "7"]),
        // Indexing a record by a key whose TYPE is a closed union of string literals, ALL of which
        // are declared fields, is provably total: the safe-bracket `Null` (§6.1, missing-key
        // fallback) must NOT be added. `dow: DayOfWeek` (= the seven day literals) indexing a
        // `ServiceDays` record keyed by exactly those seven reads precisely `Boolean` — so a
        // `: Boolean` return annotation type-checks. Before the fix the body inferred
        // `Boolean | … | Boolean | Null` and failed the return-type check. This is the exact shape
        // from the user's GTFS `service.lin`, run end-to-end: the literal-union argument refinement
        // (a bare `"Monday"` narrows to the `DayOfWeek` member) lets `runsOn` be CALLED with a literal.
        ("test_object_index_by_total_literal_union_drops_null", r####"import { print } from "std/io"
import { toString } from "std/string"

type DayOfWeek = "Monday" | "Tuesday" | "Wednesday" | "Thursday" | "Friday" | "Saturday" | "Sunday"
type ServiceDays = { "Monday": Boolean, "Tuesday": Boolean, "Wednesday": Boolean, "Thursday": Boolean, "Friday": Boolean, "Saturday": Boolean, "Sunday": Boolean }

val runsOn = (days: ServiceDays, dow: DayOfWeek): Boolean => days[dow]

val d: ServiceDays = { "Monday": true, "Tuesday": false, "Wednesday": false, "Thursday": false, "Friday": false, "Saturday": false, "Sunday": false }
print(toString(runsOn(d, "Monday")))
print(toString(d.runsOn("Tuesday")))
"####, &["true", "false"]),
        ("test_speculative_reads_typed_union", r####"import { print } from "std/io"
import { toString } from "std/string"

type MyType = { "level1": { "level2": String } | Null }

val obj1: MyType = { "level1": { "level2": "str" } }
val obj2: MyType = { }

print(obj1["level1"]["level2"])
print(toString(obj2["level1"]["level2"]))
"####, &["str", "null"]),
        ("test_recursive_fibonacci", r####"import { print } from "std/io"
import { toString } from "std/string"

val fib = (n: Int32): Int32 =>
  return if n <= 1 then n else fib(n - 1) + fib(n - 2)

print(toString(fib(0)))
print(toString(fib(1)))
print(toString(fib(10)))
"####, &["0", "1", "55"]),
        // Regression (release segfault): a sealed record extracted from a UNION via field/index access
        // (`parsed["value"]`) is physically a BOXED `TaggedVal*` (union-index results stay boxed by
        // design), but its static type is the sealed `Record`. A subsequent typed field read
        // (`rec["name"]`) had `obj_ty` narrowed to the sealed record while `repr` was `Boxed`; codegen's
        // boxed FieldGet path then did a raw `lin_map_get` on the box → `find_slot_string` on garbage →
        // segfault (the report/parse.lin example). Fix: the boxed FieldGet path projects a boxed value
        // with a sealed `obj_ty` to a packed struct before the field read (releasing the temporary
        // projection); the repr oracle/verifier accept a Boxed object for a sealed-obj_ty FieldGet.
        ("test_field_read_of_union_extracted_sealed_record", r####"import { print } from "std/io"
import { toString } from "std/string"
type Record = { "name": String, "score": Int32 }
type Success = { "type": "success", "value": Record }
type Failure = { "type": "failure", "error": String }
type Parsed = Success | Failure
val parse = (ok: Boolean): Parsed =>
  return if ok then { "type": "success", "value": { "name": "Alice", "score": 85 } }
  else { "type": "failure", "error": "bad" }
val main = () =>
  val rec = parse(true)["value"]
  print(rec["name"])
  print(toString(rec["score"]))
main()
"####, &["Alice", "85"]),
        // `A | B | Null` minus Null = `A | B` (not collapsed to a single member). The narrowed branch
        // accepts a value typed `Int32 | String`, and a subsequent `is` arm discriminates it.
        ("test_null_narrow_three_member_union_keeps_rest", r####"import { print } from "std/io"
import { toString } from "std/string"
val describe = (v: Int32 | String | Null): String =>
  return if v == null then "null" else
    match v
      is Int32 => "int:${v.toString()}"
      else => "str"
print(describe(7))
print(describe("hi"))
print(describe(null))
"####, &["int:7", "str", "null"]),
        // ---------------------------------------------------------------------------
        // Unboxed-sum-type Stage 2 — RECURSIVE sum types pack as unboxed SumNodes.
        //
        // A `type Ast = Num | BinOp` whose `BinOp` carries recursive `left`/`right : Ast`
        // children packs end-to-end: each node is an unboxed heap `SumNode` with the
        // recursive children stored as 8-byte owned `*SumNode` pointer slots (KIND_SUMNODE
        // in the static SumDesc). Construction packs nested literals directly (no boxed
        // round-trip), `match is` dispatches on the inline tag, a recursive-child read is
        // a const-offset pointer load (borrowed interior `*SumNode`), and the whole tree
        // is freed by the runtime's recursive drop walk. The RC drop (the dominant risk)
        // is ASan-verified separately; these assert end-to-end CORRECTNESS.
        // ---------------------------------------------------------------------------
        // The interp `Ast`: construct a 2-level tree, dispatch with `match is`, read
        // the recursive children, and recurse. `3 + 4 = 7`.
        ("test_st2_recursive_sum_tree_eval", r####"import { print } from "std/io"
import { toString } from "std/string"
type Num   = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "op",  "left": Ast, "right": Ast }
type Ast   = Num | BinOp
val evalNode = (node: Ast): Int32 =>
  return match node
    is Num   => node["value"]
    is BinOp => evalNode(node["left"]) + evalNode(node["right"])
val tree: Ast = { "kind": "op", "left": { "kind": "num", "value": 3 }, "right": { "kind": "num", "value": 4 } }
print(evalNode(tree).toString())
"####, &["7"]),
        // Regression: a named record type whose discriminant field is a string-literal union
        // (e.g. `"rpwm" | "lpwm" | "stop"`) used in a nested if/else chain previously panicked
        // in the repr Stage-2 ORACLE with
        //   "MakeObject(sumnode) on t6 — old predicate says Packed(SumNode), repr says Boxed(Opaque)"
        // and then segfaulted after the oracle fix because the Coerce at function return treated
        // the LinMap* produced for the sub-union branch as a TaggedVal*.
        //
        // Root cause: the outer if produces a 3-variant sum Union; the else branch's inner if
        // produces a 2-variant sub-union — two different SumNode seeds in the same Phi carry class
        // → join() → Boxed(Opaque) → codegen took the LinMap path → Coerce read LinMap* as TaggedVal*.
        //
        // Fix: lower_if propagates the outer result_type into a nested-if else branch when both are
        // sum-eligible, ensuring all MakeObject sites share one SumNode descriptor.
        ("test_st2_litunion_record_nested_if_else", r####"import { print } from "std/io"
import { toString } from "std/string"
type MotorCommand = { "channel": "rpwm" | "lpwm" | "stop", "duty": Int32 }
val motorCommand = (speed: Float64): MotorCommand =>
  return if speed > 0.0 then { "channel": "rpwm", "duty": 1 }
  else if speed < 0.0 then { "channel": "lpwm", "duty": 2 }
  else { "channel": "stop", "duty": 0 }
val fwd = motorCommand(0.5)
val rev = motorCommand(-0.5)
val stp = motorCommand(0.0)
print(fwd["channel"])
print(toString(fwd["duty"]))
print(rev["channel"])
print(toString(rev["duty"]))
print(stp["channel"])
print(toString(stp["duty"]))
"####, &["rpwm", "1", "lpwm", "2", "stop", "0"]),
        // Regression: pushing an object literal with computed field values into a union-typed array
        // degraded the literal's field types to AnyVal instead of checking it against the union's
        // element type. `push<T>(arr: T[], item: T)` must solve T from the array arg first, then
        // check the literal against the substituted param type (the union variant), not infer it
        // bottom-up and degrade it.
        ("test_push_object_literal_into_union_array", r####"import { print } from "std/io"
import { push } from "std/array"
type Leg = { "origin": String, "destination": String }
type TimetableLeg = Leg & { "tripId": String }
type Transfer = Leg & { "duration": Int32 }
type AnyLeg = Transfer | TimetableLeg
val makeLeg = (tripId: String, origin: String, dest: String): AnyLeg[] =>
  val legs: AnyLeg[] = []
  legs.push({ "tripId": tripId, "origin": origin, "destination": dest })
  return legs
val result = makeLeg("IC123", "Amsterdam", "Utrecht")
val leg = result[0]
if leg is TimetableLeg then
  print(leg["tripId"])
  print(leg["origin"])
else
  print("not a timetable leg")
"####, &["IC123", "Amsterdam"]),
        ("test_s7b_records_of_different_field_order_compare_equal", r####"import { print } from "std/io"
import { toString } from "std/string"
print(toString({ "a": 1, "b": 2 } == { "b": 2, "a": 1 }))
print(toString({ "a": 1, "b": 2 } == { "b": 3, "a": 1 }))
"####, &["true", "false"]),
        // ADR-010: a union mixing a literal and a record (`"none" | { "k": Int32 }`) deep-checks the
        // record member's field types: `{ "k": "str" }` is not a `T`, through `if` and `match`.
        ("test_is_mixed_literal_record_union_checks_field_types", r####"
import { print } from "std/io"
type T = "none" | { "k": Int32 }
val viaIf = (v: AnyVal): String => if v is T then "T" else "not T"
val viaMatch = (v: AnyVal): String => match v
  is T => "T"
  else => "not T"
print(viaIf("none"))
print(viaIf({ "k": 1 }))
print(viaIf({ "k": "str" }))
print(viaIf("other"))
print(viaMatch({ "k": "str" }))
print(viaMatch({ "k": 2 }))
print(viaMatch("nope"))
"####, &["T", "T", "not T", "not T", "not T", "T", "not T"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_sums_2() {
    run_cases(&[
        ("test_sum_shared_field_same_type_at_different_offsets", r####"import { print } from "std/io"
import { toString } from "std/string"

type A = { "type": "a", "v": Int32 }
type C = { "type": "c", "w": Float64, "v": Int32 }
type S = A | C

val get = (s: S): Int32 => s["v"] + 1

val x: S = { "type": "a", "v": 41 }
val z: S = { "type": "c", "w": 1.5, "v": 99 }
print(toString(get(x)))
print(toString(get(z)))
"####, &["42", "100"]),
        // INFERRED union return (no annotation on `go`): the inner function-val must still be
        // forward-declared so `go` is in scope in its own body.
        ("test_local_recursive_fn_with_inferred_union_return", r####"import { print } from "std/io"
import { toString } from "std/string"
val outer = (): Int32 | Null =>
  val go = (n: Int32) => if n < 0 then null else if n == 0 then 42 else go(n - 1)
  return go(5)
val r = outer()
if r is Int32 then print(toString(r)) else print("none")
"####, &["42"]),
        // Regression: `{ DayOfWeek: Boolean }` where `DayOfWeek = 0|1|...|6` expands at type-check
        // time to a sealed record with string field names "0".."6" (closed-int-literal-union sugar).
        // When accessed with a DYNAMIC integer key (`dow: DayOfWeek = 1`), the codegen must convert
        // the integer key to its string form (via lin_int_to_string) before looking up in the
        // materialized string-keyed LinMap, not pass the raw integer as a LinString* (which caused
        // a misaligned-pointer panic in lin-runtime's hash_string_key). All seven day-keys round-trip.
        ("test_int_literal_union_keyed_object_dynamic_lookup", r####"import { print } from "std/io"
import { toString } from "std/string"
type DayOfWeek = 0 | 1 | 2 | 3 | 4 | 5 | 6
type ServiceDays = { DayOfWeek: Boolean }
val days: ServiceDays = { 0: true, 1: false, 2: true, 3: true, 4: true, 5: true, 6: true }
val lookup = (dow: DayOfWeek): String =>
  return if days[dow] then "yes" else "no"
val d0: DayOfWeek = 0
val d1: DayOfWeek = 1
val d2: DayOfWeek = 2
val d6: DayOfWeek = 6
print(lookup(d0))
print(lookup(d1))
print(lookup(d2))
print(lookup(d6))
"####, &["yes", "no", "yes", "yes"]),
        // A 3-variant recursive sum (`Num | Neg | Add`) with a unary recursive child
        // (`Neg.operand`) and a binary one (`Add.left/right`): `10 - 3 = 7`.
        ("test_st2_recursive_sum_three_variant", r####"import { print } from "std/io"
import { toString } from "std/string"
type Num = { "kind": "num", "value": Int32 }
type Neg = { "kind": "neg", "operand": Expr }
type Add = { "kind": "add", "left": Expr, "right": Expr }
type Expr = Num | Neg | Add
val eval = (e: Expr): Int32 =>
  return match e
    is Num => e["value"]
    is Neg => 0 - eval(e["operand"])
    is Add => eval(e["left"]) + eval(e["right"])
val t: Expr = { "kind": "add", "left": { "kind": "num", "value": 10 }, "right": { "kind": "neg", "operand": { "kind": "num", "value": 3 } } }
print(eval(t).toString())
"####, &["7"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_sums_3() {
    run_cases(&[
        // An un-narrowed read of a tagged field (`f["expected"]` on the whole sum) hands back an owned copy.
        ("test_sum_tagged_field_read_without_narrowing_is_owned", r####"import { print } from "std/io"
import { for } from "std/iter"
import { toJson } from "std/json"
type Pass = { "type": "pass" }
type Fail = { "type": "fail", "message": String, "expected": Int32 | String | Null, "actual": Int32 | String | Null }
type Assertion = Pass | Fail
val mk = (message: String, expected: Int32 | String | Null, actual: Int32 | String | Null): Assertion =>
  return { "type": "fail", "message": message, "expected": expected, "actual": actual }
val a = mk("m", 3, "two")
val arr: Assertion[] = [a, { "type": "pass" }]
arr.for(f =>
  print("${toJson(f["expected"])} ${toJson(f["actual"])}")
)
print("${toJson(a["expected"])} ${toJson(a["actual"])}")
val passed: Assertion = { "type": "pass" }
print(toJson(passed["expected"]))
"####, &["3 \"two\"", "null null", "3 \"two\"", "null"]),
        // A self-tail-recursive local function (a CLOSURE) returning a union must tail-call-optimize:
        // 5,000,000 iterations must terminate without a stack overflow AND produce the right answer.
        // Regression for the TCO arg→slot store landing in the env slot (infinite loop) instead of the
        // counter slot.
        ("test_local_recursive_union_fn_deep_tco", r####"import { print } from "std/io"
type Trip = { "id": Int32 }
val getTrip = (target: Int32): Trip | Null =>
  val scan = (i: Int32, lastFound: Trip | Null): Trip | Null =>
    return if i < 0 then lastFound
    else if i == target then scan(i - 1, { "id": i })
    else scan(i - 1, lastFound)
  return scan(5000000, null)
val r = getTrip(5)
if r is Trip then print("found") else print("none")
"####, &["found"]),
        // `{ <literal-union>: V }` is sugar for a fixed record with one field per literal (value type
        // V). `{ DayOfWeek: Boolean }` ≡ `{ "Monday": Boolean, …, "Sunday": Boolean }`. Indexing it by
        // a key of the same union is provably total (no `Null`), so `runsOn` returns `Boolean`. Run
        // end-to-end with a record literal supplying all seven fields.
        ("test_index_sig_literal_union_key_expands_to_record", r####"import { print } from "std/io"
import { toString } from "std/string"

type DayOfWeek = "Monday" | "Tuesday" | "Wednesday" | "Thursday" | "Friday" | "Saturday" | "Sunday"
type Calendar = { DayOfWeek: Boolean }

val runsOn = (c: Calendar, dow: DayOfWeek): Boolean => c[dow]

val c: Calendar = { "Monday": true, "Tuesday": false, "Wednesday": false, "Thursday": false, "Friday": false, "Saturday": false, "Sunday": false }
print(toString(runsOn(c, "Monday")))
print(toString(c.runsOn("Sunday")))
"####, &["true", "false"]),
        // An indented single-variant body (no pipe) must not swallow the following decl:
        // the trailing Dedent is consumed without over-running the statement boundary.
        ("test_multiline_single_variant_body_then_decl", r####"import { print } from "std/io"
type Box =
  { "value": Int32 }
type Other = { "x": String }
val b: Box = { "value": 9 }
val o: Other = { "x": "hi" }
print("${b["value"]} ${o["x"]}")
"####, &["9 hi"]),
        // Gap 3 (recursive shape, the interp `Ast`): `node["left"]` is typed `Ast`
        // (a Named alias resolving to `Num | BinOp`); indexing `["value"]` over it
        // resolves the alias + each variant. `value` is present on `Num` but not on
        // `BinOp`, so the precise result is `Int32 | Null` (the safe-bracket Null) —
        // the program guards the Null and runs.
        ("test_st0_index_recursive_named_child_field", r####"import { print } from "std/io"
import { toString } from "std/string"
type Num   = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "op",  "op": String, "left": Ast, "right": Ast }
type Ast   = Num | BinOp
val leftVal = (node: BinOp): Int32 =>
  val v = node["left"]["value"]
  return if v == null then -1 else v
val n: BinOp = { "kind": "op", "op": "+", "left": { "kind": "num", "value": 3 }, "right": { "kind": "num", "value": 4 } }
print(leftVal(n).toString())
"####, &["3"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_sums_4() {
    run_cases(&[
        // The sugar produces a record STRUCTURALLY IDENTICAL to the hand-written one: a `Calendar`
        // (= `{ DayOfWeek: Boolean }`) value is assignable to the equivalent explicit record type and
        // vice versa. This pins that the expansion is plain structural typing, not a distinct kind.
        ("test_index_sig_literal_union_record_equiv_to_handwritten", r####"import { print } from "std/io"

type DayOfWeek = "Mon" | "Tue"
type Calendar = { DayOfWeek: Boolean }
type Hand = { "Mon": Boolean, "Tue": Boolean }

val asHand = (c: Calendar): Hand => c
val asCal = (h: Hand): Calendar => h

val c: Calendar = { "Mon": true, "Tue": false }
val h: Hand = asHand(c)
val back: Calendar = asCal(h)
print(if back["Mon"] then "ok" else "no")
"####, &["ok"]),
        ("test_narrowing_anyval_to_a_valid_sum_still_projects", r####"import { print } from "std/io"
import { toString } from "std/string"

type Num = { "k": "num", "v": Int32 }
type Neg = { "k": "neg", "x": Ex }
type Add = { "k": "add", "l": Ex, "r": Ex }
type Ex = Num | Neg | Add
val eval = (e: Ex): Int32 => match e
  is Num => e["v"]
  is Neg => 0 - eval(e["x"])
  is Add => eval(e["l"]) + eval(e["r"])
val j: AnyVal = { "k": "add", "l": { "k": "num", "v": 3 }, "r": { "k": "neg", "x": { "k": "num", "v": 1 } } }
val e: Ex = j
print(toString(eval(e)))
"####, &["2"]),
        // Sum a field across the array (fused arr[i].field reads) and read length().
        ("test_sealed_array_sum_field_via_recursion_and_length", r####"
import { print } from "std/io"
import { length } from "std/array"
type Point = { "x": Int64, "y": Int64 }
val pts: Point[] = [{ "x": 10i64, "y": 1i64 }, { "x": 20i64, "y": 2i64 }, { "x": 30i64, "y": 3i64 }]
val sumX = (arr: Point[], i: Int64, acc: Int64): Int64 =>
  return if i == 3i64 then acc else sumX(arr, i + 1i64, acc + arr[i]["x"])
print("${sumX(pts, 0i64, 0i64)}")
print("${length(pts)}")
"####, &["60", "3"]),
        ("test_bool_literal_arms_in_union_exhaustive_run", r####"import { print } from "std/io"
val f = (x: Boolean | Null): String =>
  return match x
    is true => "t"
    is false => "f"
    is Null => "n"
print(f(true))
print(f(false))
print(f(null))
"####, &["t", "f", "n"]),
        ("test_place_narrowed_nullable_union_and_array_fields", r####"import { print } from "std/io"
import { length } from "std/array"
type Z1 = { "k": "a", "z": Int32 }
type Z2 = { "k": "b", "w": Int32 }
type U = { "i": Z1 | Z2 | Null }
val u: U = { "i": { "k": "a", "z": 1 } }
if u["i"] != null then
  match u["i"]
    is Z1 => print(u["i"]["z"])
    else => print("other")
type Z = { "z": Int32 }
type A = { "i": Z[] | Null }
val a: A = { "i": [{ "z": 5 }, { "z": 6 }] }
if a["i"] != null then
  print(length(a["i"]))
  print(a["i"][1]["z"])
"####, &["1", "2", "6"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_sums_5() {
    run_cases(&[
        // When exactly one branch is literal Null and the other is `AnyVal` (the dynamic top type
        // that already subsumes Null), the result collapses to `AnyVal` rather than `AnyVal | Null`.
        // This both avoids a redundant union and keeps the internal `?T…` sentinel out of
        // diagnostics. An `AnyVal` result is assignable to `Int32` under the lenient-json rule.
        ("test_union_if_null_else_json_collapses_to_json", r####"import { print } from "std/io"
import { toString } from "std/string"

val j: AnyVal = 7
val c = false
val x: Int32 = if c then null else j
print(toString(x))
"####, &["7"]),
        // ADR-030: the TRUE branch of `if x is Error` must narrow a NON-AnyVal `T | Error` scrutinee to
        // `Error` (the matched member), so returning `x` where `Error` is expected type-checks. The
        // FALSE branch narrows to the value type `T`. Previously the then-branch was left as the full
        // `T | Error` union and only happened to work for AnyVal (which is universally assignable);
        // `UInt8[] | Error` / `Int32[] | Error` spuriously errored.
        ("test_if_is_error_narrows_then_branch_non_json_union", r####"import { print } from "std/io"
import { length } from "std/array"

val f = (b: UInt8[] | Error): String | Error =>
  return if b is Error then b else "ok"

val g = (b: Int32[] | Error): Int32 | Error =>
  return if b is Error then b else length(b)

val ok = f([1u8, 2u8, 3u8])
if ok is Error then print("ok-was-error") else print(ok)

val n = g([10, 20, 30])
if n is Error then print("n-was-error") else print("len ${n}")
"####, &["ok", "len 3"]),
        // A deeper full binary tree whose `BinOp` ALSO carries a scalar `op` field
        // (read directly from the SumNode, not via materialize): `((3+4)*(5+6)) = 77`.
        // Exercises the recursive drop walk over a 7-node tree at scope exit.
        ("test_st2_recursive_sum_deep_tree_with_scalar_field", r####"import { print } from "std/io"
import { toString } from "std/string"
type Num   = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "op", "op": Int32, "left": Ast, "right": Ast }
type Ast   = Num | BinOp
val evalNode = (node: Ast): Int32 =>
  return match node
    is Num   => node["value"]
    is BinOp =>
      val l = evalNode(node["left"])
      val r = evalNode(node["right"])
      if node["op"] == 0 then l + r
      else l * r
val tree: Ast = {
  "kind": "op", "op": 1,
  "left":  { "kind": "op", "op": 0, "left": { "kind": "num", "value": 3 }, "right": { "kind": "num", "value": 4 } },
  "right": { "kind": "op", "op": 0, "left": { "kind": "num", "value": 5 }, "right": { "kind": "num", "value": 6 } }
}
print(evalNode(tree).toString())
"####, &["77"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_sums_6() {
    run_cases(&[
        // The spec §19 canonical form: a multi-line tagged union with a leading `|` on each
        // variant in a `type` alias. Previously failed to parse ("unexpected token Pipe")
        // because the indented body's INDENT token sat between `=` and the first `|`.
        ("test_multiline_union_leading_pipe", r####"import { print } from "std/io"
type Result =
  | { "type": "success", "value": Int32 }
  | { "type": "failure", "error": String }
val r: Result = { "type": "success", "value": 7 }
val msg = match r
  has { "type": "success", "value": v } => "ok ${v}"
  has { "type": "failure", "error": e } => "err ${e}"
  else => "?"
print(msg)
"####, &["ok 7"]),
        // Gap 2: `is Num / is BinOp` covers every variant of `Ast = Num | BinOp` →
        // exhaustive WITHOUT an `else`. Previously flagged non-exhaustive.
        ("test_st0_match_union_variants_exhaustive_no_else_2variant", r####"import { print } from "std/io"
import { toString } from "std/string"
type Num   = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "op",  "value": Int32 }
type Ast   = Num | BinOp
val classify = (x: Ast): Int32 =>
  return match x
    is Num => 1
    is BinOp => 2
val n: Ast = { "kind": "num", "value": 5 }
print(classify(n).toString())
"####, &["1"]),
        // Gap 2, 3-variant discriminated union — all covered → exhaustive, no `else`.
        ("test_st0_match_union_variants_exhaustive_no_else_3variant", r####"import { print } from "std/io"
import { toString } from "std/string"
type A = { "kind": "a", "x": Int32 }
type B = { "kind": "b", "x": Int32 }
type C = { "kind": "c", "x": Int32 }
type T = A | B | C
val f = (v: T): Int32 =>
  return match v
    is A => 1
    is B => 2
    is C => 3
val a: T = { "kind": "c", "x": 9 }
print(f(a).toString())
"####, &["3"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_sums_7() {
    run_cases(&[
        // Multi-line union whose first variant has no leading pipe and a `|` continues the
        // next line. Previously this STACK-OVERFLOWED the parser; now it parses and runs.
        ("test_multiline_union_no_leading_pipe", r####"import { print } from "std/io"
type Result =
  { "type": "success", "value": Int32 }
  | { "type": "failure", "error": String }
val r: Result = { "type": "failure", "error": "boom" }
val msg = match r
  has { "type": "success", "value": v } => "ok ${v}"
  has { "type": "failure", "error": e } => "err ${e}"
  else => "?"
print(msg)
"####, &["err boom"]),
        // Gap 2 on the recursive interp `Ast`: the variant `BinOp` has recursive
        // `Ast` fields whose expansion depth differs between the pattern-resolved
        // type and the scrutinee union variant. StrLit-discriminant coverage makes
        // `is Num / is BinOp` exhaustive without an `else` regardless of depth.
        ("test_st0_match_recursive_union_variants_exhaustive_no_else", r####"import { print } from "std/io"
import { toString } from "std/string"
type Num   = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "op",  "op": String, "left": Ast, "right": Ast }
type Ast   = Num | BinOp
val tag = (node: Ast): Int32 =>
  return match node
    is Num => 1
    is BinOp => 2
val n: Ast = { "kind": "num", "value": 5 }
print(tag(n).toString())
"####, &["1"]),
        // ADR-012 amendment: when the resolved param is a union with several array arms, an empty `[]`
        // adopts the arm whose declared form mentions the type parameter (`T[]`, not `String[]`).
        ("test_empty_array_arg_into_multi_array_union_param", r####"import { print } from "std/io"
import { length } from "std/array"
val h = <T>(a: T[] | String[], b: T[], g: (T) => Boolean): Int32 => length(a) + length(b)
val u: Int64[] = [1, 2]
print(h([], u, (x: Int64) => x > 1))
"####, &["2"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_sums_8() {
    run_cases(&[
        // ADR-028: fromJson validates the exact literal value of a StrLit field, so a tagged-union
        // decode discriminates by the discriminant tag. Correct tags decode to the right variant;
        // first-match-wins probes each variant's KIND_STRLIT check.
        ("test_from_json_strlit_discriminates_union", r####"import { print } from "std/io"
import { fromJson } from "std/json"
type Result = { "type": "success", "value": Int32 } | { "type": "failure", "error": String }
val show = (j: AnyVal): String =>
  val r = Result.fromJson(j)
  return match r
    is Error => "decode-error"
    has { "type": "success", "value": v } => "ok ${v}"
    has { "type": "failure", "error": e } => "fail ${e}"
    else => "?"
print(show({ "type": "success", "value": 7 }))
print(show({ "type": "failure", "error": "boom" }))
"####, &["ok 7", "fail boom"]),
        // (b) An if/else whose tail VALUE is a nested sum literal, returned from a function,
        // then evaluated recursively. `mk(1)` → (3+4) = 7; `mk(0)` → the Num leaf 9.
        ("test_st2_sum_if_else_tail_return_then_eval", r####"import { print } from "std/io"
import { toString } from "std/string"
type Num   = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "op", "op": Int32, "left": Ast, "right": Ast }
type Ast   = Num | BinOp
val eval = (e: Ast): Int32 =>
  return match e
    is Num   => e["value"]
    is BinOp => eval(e["left"]) + eval(e["right"])
val mk = (n: Int32): Ast =>
  return if n == 1 then
    { "kind": "op", "op": 0, "left": { "kind": "num", "value": 3 }, "right": { "kind": "num", "value": 4 } }
  else
    { "kind": "num", "value": 9 }
print(eval(mk(1)).toString())
print(eval(mk(0)).toString())
"####, &["7", "9"]),
        // An array literal into a union param with BOTH a tuple arm and a plain array arm keeps its
        // bottom-up array typing when that fits; the tuple arm is used only when the bottom-up typing fits
        // no arm (`["x", 5]` into `[String, Int64] | Int64[]`, `[1, 5]` into `[Int64, Int64] | String[]`).
        ("test_array_literal_into_tuple_or_array_union_param", r####"import { print } from "std/io"
import { length } from "std/array"
val f = <T>(a: T, b: [Int32, Int32] | Int32[]): Int32 => length(b)
print(f(1, [1, 2]))
print(f(1, [1, 2, 3]))
val g = <T>(a: T, b: [String, Int64] | Int64[]): T => a
print(g(1, ["x", 5]))
val k = <T>(a: T, b: [Int64, Int64] | String[]): T => a
print(k(2, [1, 5]))
"####, &["2", "3", "1", "2"]),
        // ADR-010: over a literal-union scrutinee, a literal test narrows the else branch / later arms to
        // the remaining members.
        ("test_is_literal_narrows_literal_union_remainder", r####"
import { print } from "std/io"
type StopId = "r" | "o" | "y"
val name = (c: StopId): String =>
  return match c
    is "r" => "red"
    else =>
      val rest: "o" | "y" = c
      rest
val flip = (c: StopId): "o" | "y" => if c is "r" then "o" else c
print(name("r"))
print(name("y"))
print(flip("r"))
print(flip("y"))
"####, &["red", "y", "o", "y"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_sums_9() {
    run_cases(&[
        // ---------------------------------------------------------------------------
        // Unboxed-sum-type Stage 0 — checker warm-up (type-check-only) fixes.
        // Gap 3: `infer_index` now resolves a `Type::Named` (or a Named-aliased union)
        //        to its record/union body before indexing.
        // Gap 2: an `is V` arm per variant of a discriminated union counts as exhaustive
        //        coverage (matched by StrLit discriminant), so no redundant `else` is
        //        required — while a genuinely missing variant STILL errors.
        // ---------------------------------------------------------------------------
        // Gap 3: a value whose static type is a named record (`Node`) can be indexed.
        // The `build` fn returns `Node` (a `Type::Named`/record); `r["node"]` previously
        // hit the `_ => "Cannot index into type Node"` arm. Now it resolves + indexes.
        ("test_st0_index_named_record_value", r####"import { print } from "std/io"
import { toString } from "std/string"
type Node = { "tag": String, "node": Int32 }
val build = (n: Int32): Node =>
  return if n <= 0 then { "tag": "leaf", "node": 0 }
  else { "tag": "branch", "node": n }
val r: Node = build(7)
print(r["node"].toString())
"####, &["7"]),
        // A `match`-arm tail VALUE that is a nested sum literal, returned from a function.
        // `mk(1)` → (3*4) = 12; `mk(0)` → the Num leaf 5.
        ("test_st2_sum_match_arm_tail_return_then_eval", r####"import { print } from "std/io"
import { toString } from "std/string"
type Num   = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "op", "op": Int32, "left": Ast, "right": Ast }
type Ast   = Num | BinOp
val eval = (e: Ast): Int32 =>
  return match e
    is Num   => e["value"]
    is BinOp => eval(e["left"]) * eval(e["right"])
val mk = (n: Int32): Ast =>
  return match n
    is 0 => { "kind": "num", "value": 5 }
    else => { "kind": "op", "op": 2, "left": { "kind": "num", "value": 3 }, "right": { "kind": "num", "value": 4 } }
print(eval(mk(1)).toString())
print(eval(mk(0)).toString())
"####, &["12", "5"]),
        // #235: a variable sub-pattern on a nullable field is irrefutable and covers its variant, and the
        // arm matches a record whose nullable key is null or absent.
        ("test_nullable_field_variable_pattern_covers_variant", r####"import { print } from "std/io"
type U = { "k": "a" } | { "k": "b", "x": Int32 | Null }
val h = (u: U): Int32 =>
  return match u
    is { "k": "a" } => 1
    is { "k": "b", "x": x } => 2
val absent: U = { "k": "b" }
print(h({ "k": "b", "x": null }))
print(h(absent))
type E = { "k": "num", "v": Int32 } | { "k": "neg", "e": E | Null }
val ev = (e: E | Null): Int32 =>
  return match e
    is Null => 0
    is { "k": "num", "v": v } => v
    is { "k": "neg", "e": x } => 0 - ev(x)
print(ev({ "k": "neg", "e": { "k": "num", "v": 4 } }))
print(ev({ "k": "neg", "e": null }))
"####, &["2", "2", "-4", "0"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_sums_10() {
    run_cases(&[
        // ---------------------------------------------------------------------------
        // Unboxed-sum-type Stage 2 — TAIL-RETURN construction pushdown.
        //
        // Regression for the tail-return pushdown bug: a recursive sum literal built in a
        // function and RETURNED (the canonical parser shape) — directly, from an `if`/`else`
        // tail, or from a `match` arm — must construct its nested recursive children AS
        // `SumNode`s (the per-variant expected type is pushed into the children), exactly like
        // a `val n: <Sum> = {…}; n` binding. Before the fix the children were boxed as plain
        // `LinObject`s and stored into the parent's `*SumNode` child slots, so reading a
        // child's discriminant read boxed memory → garbage tag → "non-exhaustive match"
        // (ASan-clean, hence missed by the inline-construct-then-traverse Stage-2 tests).
        // ---------------------------------------------------------------------------
        // (a) Build a recursive BinOp INSIDE a function, return it, then traverse a child.
        // The returned tree's children must be unboxed SumNodes (the disc reads correctly).
        ("test_st2_sum_build_and_return_then_read_child", r####"import { print } from "std/io"
import { toString } from "std/string"
type Num   = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "op", "op": Int32, "left": Ast, "right": Ast }
type Ast   = Num | BinOp
val build = (): Ast =>
  return { "kind": "op", "op": 0, "left": { "kind": "num", "value": 3 }, "right": { "kind": "num", "value": 4 } }
val t: Ast = build()
val r = match t
  is Num   => -1
  is BinOp => match t["left"]
    is Num   => t["left"]["value"]
    is BinOp => -2
print(r.toString())
"####, &["3"]),
        // #180: the same record walked through the `else` arm runs and prints the nested value.
        ("test_recursive_record_two_nullable_fields_runs", r####"import { print } from "std/io"

type Node = { "v": Int32, "next": Node | Null, "w": Int32 | Null }

val mk = (): Node => { "v": 1, "next": { "v": 2, "next": null, "w": null }, "w": null }
val n = mk()
val nx = n["next"]
match nx
  is Null => print("no next")
  else => print(nx["v"])
"####, &["2"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_sums_11() {
    run_cases(&[
        // (c) A small parser-style function that RECURSIVELY builds and returns a tree:
        // `chain(n)` folds `n` additions of leaf `1` into a left-leaning BinOp spine,
        // returning a fresh sub-tree at each level. Evaluating it sums to `n` (n leaves of 1).
        // Exercises the tail-return pushdown at every recursion depth + the recursive drop.
        ("test_st2_sum_parser_style_recursive_build_and_return", r####"import { print } from "std/io"
import { toString } from "std/string"
type Num   = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "op", "op": Int32, "left": Ast, "right": Ast }
type Ast   = Num | BinOp
val eval = (e: Ast): Int32 =>
  return match e
    is Num   => e["value"]
    is BinOp => eval(e["left"]) + eval(e["right"])
val chain = (n: Int32): Ast =>
  return if n <= 1 then
    { "kind": "num", "value": 1 }
  else
    { "kind": "op", "op": 0, "left": chain(n - 1), "right": { "kind": "num", "value": 1 } }
print(eval(chain(1)).toString())
print(eval(chain(4)).toString())
print(eval(chain(10)).toString())
"####, &["1", "4", "10"]),
        ("test_is_discriminant_literal_arms_exhaustive_run", r####"import { print } from "std/io"
type R = { "type": "a", "v": Int32 } | { "type": "b", "w": String }
val f = (r: R): String =>
  return match r
    is { "type": "a", v } => "a${v}"
    is { "type": "b", w } => w
val x: R = { "type": "a", "v": 1 }
val y: R = { "type": "b", "w": "bee" }
print(f(x))
print(f(y))
"####, &["a1", "bee"]),
        // ADR-010: a literal union reached through aliases (`Wrapped = StopId`) narrows and checks the
        // same as the direct alias: aliases resolve to their structural type before either test runs.
        ("test_literal_union_alias_of_alias_narrows_everywhere", r####"
import { print } from "std/io"
import { map } from "std/iter"
type StopId = "A" | "B"
type Wrapped = StopId
val viaIf = (s: String): Wrapped | Null => if s is Wrapped then s else null
val viaMatch = (s: String): Wrapped | Null => match s
  is Wrapped => s
  else => null
val viaAnd = (s: String): Boolean => s is Wrapped && s == "A"
val branch = (n: Int32): Wrapped => if n > 0 then "A" else "B"
val ids: Wrapped[] = [1, 0].map(n => if n > 0 then "A" else "B")
print(viaIf("B"))
print(viaIf("C"))
print(viaMatch("A"))
print(viaMatch("Z"))
print(viaAnd("A"))
print(viaAnd("B"))
print(branch(0))
print(ids)
"####, &["B", "null", "A", "null", "true", "false", "B", "[\"A\", \"B\"]"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_sums_12() {
    run_cases(&[
        // Regression: a SumNode whose variant carries a non-recursive sum-type field (e.g. Cursor
        // holding an `Ast` field where `Ast = Num | BinOp`) caused the SumDesc to record
        // KIND_SUMNODE_FIELD (5) for that slot. `sumnode::release_field` only handles kinds 1–4;
        // on the next `lin_sumnode_release` of the outer sum it hit the debug_assert("unknown kind
        // 5 — possible namespace violation") and aborted. Fix: translate KIND_SUMNODE_FIELD →
        // KIND_SUMNODE (4) in `sumnode_descriptor` so the drop walk calls `lin_sumnode_release_self`.
        ("test_sumnode_kind5_namespace_violation_regression", r####"import { print } from "std/io"
type Num = { "kind": "num", "value": Int32 }
type BinOp = { "kind": "binop", "op": String, "left": Ast, "right": Ast }
type Ast = Num | BinOp
type Failure = { "type": "failure", "error": String }
type Cursor = { "type": "cursor", "node": Ast, "pos": Int32 }
type Step = Cursor | Failure
val run = (): String =>
  val ast: Ast = { "kind": "num", "value": 42 }
  val step: Step = { "type": "cursor", "node": ast, "pos": 1 }
  return match step
    is Failure => "failed"
    else => "ok"
print(run())
"####, &["ok"]),
        // Issues #176 (an Int/Float literal bound to `Int64 | String` / `Float64 | String` takes the
        // numeric member type, so the runtime tag matches and the match is exhaustive) and #190 (a wide
        // literal in arithmetic under an Int64 context; Float32 | Null accepts a Float64 literal).
        ("test_numeric_literals_take_union_member_and_wide_literal_arithmetic", r####"import { print } from "std/io"

val a: Int64 | String = 3
print(a is Int64)
print(a is Int32)
print(a is String)
val z: Int64 = 3
val w: Int64 | String = z
print(w is Int64)
val fl: Float64 | String = 3
print(fl is Float64)
val d = (x: Int64 | String): String =>
  return match x
    is String => "s"
    is Int64 => "i"
print(d(3))
print(d("q"))
val b: (Int64 | String)[] = [3, "x"]
print(d(b[0]))
type R = { "n": Int64 | Null, "f": Float64 | Null }
val r: R = { "n": 7, "f": 2 }
print(r["n"] is Int64)
print(r["f"] is Float64)
val g = (x: Float64 | String): String =>
  return match x
    is String => "s"
    is Float64 => "f"
print(g(2))
val mk = (): Int64 | String => 4
print(mk() is Int64)
val big: Int64 | String = 5000000000
print(big is Int64)
val f32: Float32 | Null = 2.5
print(f32 is Float32)
val n32: Int32 | String = 3
print(n32 is Int32)

val c: Int64 = 5000000000 + 1
print(c)
val e: Int64 = 9223372036854775807 - 1
print(e)
val h: Int64 = -5000000000 - 1
print(h)
val m: Int64 = -9223372036854775807 - 1
print(m)
val d32: Float32 | Null = 2.5
print(d32)
val arr: (Float32 | Null)[] = [1.5, null, 2.5]
print(arr)
val e32: Float32 | String = 2.5
print(e32)
print(e32 is Float32)
"####, &["true", "false", "false", "true", "true", "i", "s", "i", "true", "true", "f", "true", "true", "true", "true", "5000000001", "9223372036854775806", "-5000000001", "-9223372036854775808", "2.5", "[1.5, null, 2.5]", "2.5", "true"]),
    ]);
}

// Folded single-program tests: one compiled program per batch, each case a labelled section of it.
#[test]
fn batch_sums_13() {
    run_cases(&[
        // A recursive sum type folded through `reduce` as the accumulator. The generic boxed-accumulator
        // path must materialize the raw `*SumNode` init into an AnyVal box (and project the result back), the
        // closure wrapper must release the node it projects for the callback, and a pure-IntLit-union
        // field (`op: Op`, an inline i32 slot) must be stored/loaded as i32 across materialize/project.
        ("test_reduce_recursive_sum_type_accumulator", r####"
import { print } from "std/io"
import { range, reduce } from "std/iter"
type Op = 0 | 1 | 2
val ZERO: Op = 0
type Num = { "kind": "num", "value": Int32 }
type Bin = { "kind": "op", "op": Op, "left": Expr, "right": Expr }
type Expr = Num | Bin
val num = (v: Int32): Expr => { "kind": "num", "value": v }
val bin = (o: Op, l: Expr, r: Expr): Expr => { "kind": "op", "op": o, "left": l, "right": r }
val ev = (e: Expr): Int32 =>
  return match e
    is Num => e["value"]
    is Bin => ev(e["left"]) + ev(e["right"])
val t = range(1, 5).reduce(num(1), (acc, _) => bin(ZERO, acc, num(1)))
print(ev(t))
val deep = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12].reduce(num(1), (acc, _) => bin(ZERO, acc, num(1)))
print(ev(deep))
"####, &["5", "13"]),
        // #175: an `is <UnionAlias>` arm tests the whole union, so it covers every variant (including the
        // documented `fromJson` idiom and a literal-discriminated alias beside another variant).
        ("test_is_union_alias_arm_covers_all_variants", r####"import { print } from "std/io"
import { fromJson } from "std/json"
type A = { "r": Float64 }
type B = { "w": Float64 }
type S1 = A | B
type Circle = { "kind": "circle", "r": Int32 }
type Square = { "kind": "square", "s": Int32 }
type Shape = Circle | Square
val f = (x: S1 | Null): String =>
  return match x
    is Null => "null"
    is S1 => "shape"
val g = (x: Shape | Int32): String =>
  return match x
    is Int32 => "int"
    is Shape => "shape"
val h = (j: AnyVal): String =>
  return match Shape.fromJson(j)
    is Error => "bad"
    is Shape => "ok"
print(f(null))
print(f({ "r": 1.0 }))
print(g(3))
print(g({ "kind": "circle", "r": 1 }))
print(h({ "kind": "square", "s": 2 }))
print(h({ "kind": "tri" }))
"####, &["null", "shape", "int", "shape", "ok", "bad"]),
        // #206: building a recursive sum list through a self tail call (the literal flows into the
        // unboxed-sum param directly) and through a `reduce` accumulator (the closure returns a
        // keep-packed sum box) is O(n), not O(n^2), and keeps the right contents. 20000 nodes took
        // ~30 s before; the structure is also checked element by element.
        ("test_sum_list_built_by_tail_call_and_reduce_is_linear", r####"import { print } from "std/io"
import { toString } from "std/string"
import { range, reduce } from "std/iter"
type Leaf = { "k": "leaf", "v": Int64 }
type Cons = { "k": "cons", "v": Int64, "rest": List }
type List = Leaf | Cons
val build = (i: Int64, n: Int64, acc: List): List =>
  return if i >= n then
    acc
  else
    build(i + 1, n, { "k": "cons", "v": i, "rest": acc })
val sumL = (e: List, s: Int64): Int64 =>
  return match e
    is Leaf => s + e["v"]
    is Cons => sumL(e["rest"], s + e["v"])
val head = (e: List): Int64 =>
  return match e
    is Leaf => -1
    is Cons => e["v"]
val viaReduce = (n: Int64): List =>
  return range(0, n).reduce({ "k": "leaf", "v": 0 }, (acc: List, i: Int64): List => { "k": "cons", "v": i, "rest": acc })
val a = build(0, 20000, { "k": "leaf", "v": 0 })
val b = viaReduce(20000)
print(toString(sumL(a, 0)))
print(toString(sumL(b, 0)))
print(toString(head(a)))
print(toString(head(b)))
"####, &["199990000", "199990000", "19999", "19999"]),
        // ADR-010: a literal in an `if`/`match` branch, block tail or callback body keeps its literal type
        // when the expected type is a literal union mixed with other members (`StopId | Null`).
        ("test_literal_in_branch_checked_against_expected_literal_union", r####"
import { print } from "std/io"
import { map } from "std/iter"
type StopId = "r" | "o" | "y"
type Port = 80 | 443
val viaIf = (c: String): StopId | Null => if c == "r" then "r" else null
val viaMatch = (c: String): StopId | Null =>
  return match c
    is "o" => "o"
    else => null
val viaBlock = (c: String): StopId | Null =>
  val y = "y"
  return if c == y then "y" else if c == "o" then "o" else null
val port = (n: Int32): Port | Null => if n == 1 then 443 else null
val direct: StopId | Null = "y"
val arr: (StopId | Null)[] = ["r", null]
val mapped: (StopId | Null)[] = ["r", "x"].map(c => if c == "r" then "r" else null)
print(viaIf("r"))
print(viaIf("q"))
print(viaMatch("o"))
print(viaBlock("y"))
print(viaBlock("z"))
print(port(1))
print(direct)
print(arr)
print(mapped)
"####, &["r", "null", "o", "y", "null", "443", "y", "[\"r\", null]", "[\"r\", null]"]),
    ]);
}

fn assert_clean_under_rc_checks(src: &str, expected: &[&str]) {
    let expected: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_else_narrowed_sum_child_read_in_tail_recursive_walk() {
    // `else` after `is Leaf` narrows `a` to the node record, so `a["r"]` is read straight off the sum node with the
    // child typed by the alias: rc_insert used to leave the read untaken, and the join of the two arms' reprs
    // (`Node` against the nullable accumulator narrowed to the sum in another variant order) used to demote a
    // SumNode to Boxed. (#707 item 4)
    let src = r#"import { print } from "std/io"
type Leaf = { "k": "leaf", "v": Int32 }
type Node = { "k": "node", "l": Tr, "r": Tr, "v": Int32 }
type Tr = Leaf | Node
val build = (d: Int32): Tr =>
  return if d == 0 then { "k": "leaf", "v": 1 } else { "k": "node", "l": build(d - 1), "r": build(d - 1), "v": d }
val total = (a: Tr, acc: Int32): Int32 =>
  return match a
    is Leaf => acc + a["v"]
    else => total(a["r"], total(a["l"], acc + a["v"]))
val lastLeaf = (a: Tr, acc: Tr | Null): Tr | Null =>
  return match a
    is Leaf => a
    else => lastLeaf(a["r"], lastLeaf(a["l"], a))
val firstSeen = (a: Tr, acc: Tr | Null): Tr | Null =>
  return match a
    is Leaf => acc
    else => firstSeen(a["r"], if acc == null then a else acc)
print(total(build(3), 0))
print(lastLeaf(build(3), null))
print(firstSeen(build(2), null))
"#;
    let node = r#"{"k": "node", "l": {"k": "leaf", "v": 1}, "r": {"k": "leaf", "v": 1}, "v": 1}"#;
    let big = r#"{"k": "node", "l": __N__, "r": __N__, "v": 2}"#.replace("__N__", node);
    assert_clean_under_rc_checks(src, &["19", r#"{"k": "leaf", "v": 1}"#, &big]);
}

#[test]
fn test_if_with_variant_literal_and_null_against_nullable_sum() {
    // (#736 item 5) the variant literal in the other arm of `if c then { ... } else null` is checked against the
    // sum's members instead of inferring its tag as `String`.
    let src = r#"import { print } from "std/io"
type Nil = { "k": "nil" }
type Cons = { "k": "cons", "v": Int32, "rest": L }
type L = Nil | Cons
val mk = (c: Boolean): L | Null => if c then { "k": "cons", "v": 1, "rest": { "k": "nil" } } else null
print(mk(true))
print(mk(false))
val y: L | Null = if true then { "k": "cons", "v": 3, "rest": { "k": "nil" } } else null
print(y)
"#;
    assert_clean_under_rc_checks(
        src,
        &[r#"{"k": "cons", "v": 1, "rest": {"k": "nil"}}"#, "null", r#"{"k": "cons", "v": 3, "rest": {"k": "nil"}}"#],
    );
}

#[test]
fn test_p_or_error_result_and_sum_closures_and_generic_pick() {
    // (#736 items 1, 3, 4) shapes that crashed or printed the wrong value before and run clean now.
    assert_clean_under_rc_checks(
        r#"import { print } from "std/io"
type P = { "x": Int32, "name": String }
val f = (s: String): P | Error =>
  return if s == "bad" then { "type": "error", "message": "boom ${s}" } else { "x": 1, "name": s }
val g = (s: String): String | Error =>
  val r = f(s)
  return if r is Error then r else r["name"]
val show = (r: P | Error): String =>
  return match r
    is Error => "E:${r["message"]}"
    is P => "P:${r["name"]}"
print(show(f("bad")))
print(show(f("ok")))
print(g("bad"))
print(g("ok"))
"#,
        &["E:boom bad", "P:ok", r#"{"type": "error", "message": "boom bad"}"#, "ok"],
    );
    assert_clean_under_rc_checks(r#"import { print } from "std/io"
type Nil = { "k": "nil" }
type Cons = { "k": "cons", "v": Int32, "rest": L }
type L = Nil | Cons
val mk = (n: Int32): L => if n == 0 then { "k": "nil" } else { "k": "cons", "v": n, "rest": mk(n - 1) }
val f = (q: L): Int32 =>
  val lenL = (x: L): Int32 =>
    return match x
      is Nil => 0
      is Cons => 1 + lenL(x["rest"])
  return lenL(q)
print(f(mk(5)))
val h = (q: Cons): Int32 =>
  val lenL = (x: L): Int32 =>
    return match x
      is Nil => 0
      is Cons => 1 + lenL(x["rest"])
  return 1 + lenL(q["rest"])
print(h({ "k": "cons", "v": 1, "rest": mk(3) }))
val h2 = (q: L): Int32 =>
  val lenL = (x: L): Int32 =>
    return match x
      is Nil => 0
      is Cons => 1 + lenL(x["rest"])
  return match q
    is Cons => 1 + lenL(q["rest"])
    else => 0
print(h2(mk(3)))
"#, &["5", "4", "3"]);
    assert_clean_under_rc_checks(r#"import { print } from "std/io"
val pick = <T>(c: Boolean, a: T, b: T): T => if c then a else b
val u: String | Int32 | Null = pick(true, "u", null)
print(u)
val v: String | Int32 | Null = pick(false, "u", null)
print(v)
val w: String | Int32 | Null = pick(true, 5, "x")
print(w)
"#, &["u", "null", "5"]);
}

/// A match over every variant of a sum type has no tag test on its last arm: each variant, including
/// values decoded from `AnyVal` and a value built by a function, reaches its own arm, and a decoded
/// value with a tag outside the sum is an `Error` and never a node.
#[test]
fn test_sum_match_last_arm_without_tag_test() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
import { fromJson } from "std/json"
import { map } from "std/iter"
type Push = { "op": "push", "arg": Int64 }
type Load = { "op": "load", "slot": Int32 }
type Add = { "op": "add" }
type Halt = { "op": "halt" }
type Ins = Push | Load | Add | Halt
val show = (i: Ins): String =>
  return match i
    is Push => "push ${toString(i["arg"])}"
    is Load => "load ${toString(i["slot"])}"
    is Add => "add"
    is Halt => "halt"
val raw: AnyVal = [
  { "op": "push", "arg": 5 },
  { "op": "load", "slot": 2 },
  { "op": "add" },
  { "op": "halt" }
]
val decoded = Ins[].fromJson(raw)
print(if decoded is Error then "ERR" else decoded.map(show).toString())
val bad: AnyVal = [{ "op": "push", "arg": 1 }, { "op": "jump" }]
val rejected = Ins[].fromJson(bad)
print(if rejected is Error then "rejected" else "accepted")
val one: AnyVal = { "op": "halt" }
val h = Ins.fromJson(one)
print(if h is Error then "ERR" else show(h))
"#);
    assert_eq!(out, vec![r#"["push 5", "load 2", "add", "halt"]"#, "rejected", "halt"]);
}

fn emit_unoptimised_ir(source: &str, tag: &str, envs: &[(&str, &str)]) -> String {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_{tag}_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_{tag}_{id}"));
    let ll_path = ws.join(format!("target/lin_test_{tag}_{id}.ll"));
    fs::write(&src, source).unwrap();
    let mut cmd = lin_cmd();
    cmd.args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env("LIN_NO_OPT", "1")
        .current_dir(&ws);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("failed to invoke lin");
    let ll = fs::read_to_string(&ll_path).unwrap_or_default();
    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&bin);
    let _ = fs::remove_file(&ll_path);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    ll
}

/// The exhaustive sum switch has an unreachable default in a normal build, and a trap under the
/// verifier modes (and in a debug `lin`, which is how this suite runs), so a representation bug that
/// hands a node an out-of-range tag is caught there instead of becoming undefined behaviour.
#[test]
fn test_exhaustive_sum_switch_traps_under_verifier_modes() {
    let src = r#"import { print } from "std/io"
type A = { "k": "a", "v": Int32 }
type B = { "k": "b" }
type C = { "k": "c", "w": Int32 }
type S = A | B | C
val f = (s: S): Int32 =>
  return match s
    is A => 1
    is B => 2
    is C => 3
print("${f({ "k": "b" })}")
"#;
    let ll = emit_unoptimised_ir(src, "sum_trap", &[("LIN_VERIFY_RC", "1")]);
    assert!(ll.contains("sumtag_unreachable"), "no tag switch was emitted:\n{ll}");
    assert!(ll.contains("@llvm.trap"), "the switch default does not trap under a verifier mode");
}

/// A match the checker only warns about (a partial `has` arm covering a variant) keeps its
/// "non-exhaustive match" fault; only a match whose unguarded `is V` arms name every variant gets an
/// unreachable fall-off.
#[test]
fn test_partially_covered_sum_match_still_faults_with_message() {
    let prelude = r#"import { print } from "std/io"
type A = { "k": "a", "v": Int32 }
type B = { "k": "b" }
type C = { "k": "c", "w": Int32 }
type S = A | B | C
val c: S = { "k": "c", "w": 5 }
"#;
    let partial_has = "val f = (s: S): Int32 =>\n  return match s\n    is A => 1\n    is B => 2\n    has { \"k\": \"c\", \"w\": 0 } => 3\nprint(\"${f(c)}\")\n";
    let err = run_expecting_fault(&format!("{prelude}{partial_has}"));
    assert!(err.contains("non-exhaustive match"), "got {err}");
}

// #976: an `if` test on a record union narrows reads of the tested variant's fields, like `match`.
#[test]
fn test_if_is_and_discriminant_test_narrow_a_record_union_field_read() {
    let src = r##"import { print } from "std/io"
type A = { "k": "a", "x": Int32, "s": String }
type B = { "k": "b", "y": String }
val viaIs = (u: A | B): String =>
  return if u is A then "${u["x"] + 1}${u["s"]}" else u["y"]
val viaDisc = (u: A | B): Int32 =>
  return if u["k"] == "a" then u["x"] else 0
val mk = (n: Int32): A | B => if n > 0 then { "k": "a", "x": n, "s": "q" } else { "k": "b", "y": "yy" }
print(viaIs(mk(5)))
print(viaIs(mk(0)))
print(viaDisc(mk(5)))
print(viaDisc(mk(0)))
"##;
    let expected = vec!["6q", "yy", "5", "0"];
    assert_eq!(run(src), expected);
    assert_eq!(run_rc_exact(src), expected);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, expected);
    }
}

// A user-declared sum variant shaped like the built-in `Error` is an ordinary packed sum variant; only
// the built-in (unsealed) `Error` alias keeps a `T | Error` union boxed. `is Error`, `isError` and an
// `Okay | Error` parameter behave the same on such a variant.
#[test]
fn test_user_error_shaped_sum_variant_is_packed_788() {
    let src = r##"import { print } from "std/io"
type Fail = { "type": "error", "message": String }
type Okay = { "type": "ok", "n": Int32 }
type Ev = Fail | Okay
val show = (e: Ev): String =>
  return match e
    is Fail => "err ${e["message"]}"
    is Okay => "ok ${e["n"]}"
val xs: Ev[] = [{ "type": "error", "message": "x" }, { "type": "ok", "n": 3 }]
print(show(xs[0]))
print(show(xs[1]))
"##;
    assert_eq!(run(src), vec!["err x", "ok 3"]);
    assert_eq!(run_rc_exact(src), vec!["err x", "ok 3"]);
    let ir = build_ir(src);
    assert!(ir.contains("lin_sumproj_"), "a user Error-shaped variant must stay a packed sum:\n{ir}");
}

#[test]
fn test_user_error_shaped_sum_variant_error_checks_788() {
    let src = r##"import { print } from "std/io"
import { map } from "std/iter"
import { isError } from "std/object"
type Fail = { "type": "error", "message": String }
type Okay = { "type": "ok", "n": Int32 }
type Ev = Fail | Okay
val classify = (ev: Ev): String =>
  return if ev is Error then "isErr ${ev["message"]}" else "notErr"
val viaFn = (ev: Ev): Boolean => isError(ev)
val expectOkOrError = (x: Okay | Error): String =>
  return if x is Error then "E:${x["message"]}" else "O"
val mkFail = (): Ev => { "type": "error", "message": "boom" }
val mkOk = (): Ev => { "type": "ok", "n": 1 }
print(classify(mkFail()))
print(classify(mkOk()))
print(viaFn(mkFail()))
print(viaFn(mkOk()))
val f = mkFail()
if f is Fail then print(expectOkOrError(f))
val evs: Ev[] = [mkFail(), mkOk()]
print(evs.map(e => classify(e)))
"##;
    let want = vec!["isErr boom", "notErr", "true", "false", "E:boom", r#"["isErr boom", "notErr"]"#];
    assert_eq!(run(src), want);
    assert_eq!(run_rc_exact(src), want);
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, want);
    }
}

// ---------------------------------------------------------------------------------------------
// Arrays of a sum type: elements are pushed as the packed node itself (no box), the array drops them
// through a generated loop, and payload-less variants of an immutable sum are shared immortal nodes.
// ---------------------------------------------------------------------------------------------

pub(crate) const SUM_ARRAY_PRELUDE: &str = r##"import { print } from "std/io"
import { push, length, set, slice, sort, reverse } from "std/array"
import { map, filter, for, range, concat } from "std/iter"
import { toString } from "std/string"

type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "s": String, "xs": Int32[] }
type C = { "k": "c" }
type S = A | B | C

val describe = (s: S): String =>
  return match s
    is A => "a${s["v"]}"
    is B => "b${s["s"]}${length(s["xs"])}"
    is C => "c"

val show = (arr: S[]): String =>
  var out = ""
  arr.for(s => out = "${out}${describe(s)} ")
  return out
"##;

pub(crate) fn sum_array_src(body: &str) -> String {
    format!("{SUM_ARRAY_PRELUDE}{body}")
}

pub(crate) const SUM_ARRAY_SHARE: &str = r##"val n: S = { "k": "a", "v": 1 }
val arr: S[] = []
push(arr, n)
push(arr, n)
val view: AnyVal = n
view["v"] = 42
print(show(arr))
print(describe(n))
val m: S = { "k": "b", "s": "x", "xs": [1, 2] }
push(arr, m)
val mv: AnyVal = arr[2]
mv["s"] = "yy"
print(show(arr))
print(describe(m))
"##;

pub(crate) const SUM_ARRAY_VIEW: &str = r##"val n: S = { "k": "a", "v": 1 }
val arr: S[] = []
push(arr, n)
push(arr, n)
val view: AnyVal = arr
view[0]["v"] = 42
print(show(arr))
print(describe(n))
val other: S = { "k": "b", "s": "w", "xs": [3] }
push(arr, other)
view[2]["s"] = "ww"
print(show(arr))
print(describe(other))
view[1]["v"] = 7
print(show(arr))
print(describe(n))
push(view, { "k": "c" })
print(show(arr))
print(length(arr))
view[3] = { "k": "a", "v": 100 }
print(show(arr))
set(view, 0, { "k": "c" })
print(show(arr))
print(describe(n))
"##;

pub(crate) const SUM_ARRAY_GROW: &str = r##"val arr: S[] = []
range(0, 100).for(i =>
  if i % 3 == 0 then
    push(arr, { "k": "a", "v": i })
  else if i % 3 == 1 then
    push(arr, { "k": "b", "s": "s${i}", "xs": [i, i] })
  else
    push(arr, { "k": "c" })
)
print(length(arr))
print(describe(arr[0]))
print(describe(arr[1]))
print(describe(arr[2]))
print(describe(arr[99]))
var n = 0
arr.for(s =>
  n = n + match s
    is A => s["v"]
    is B => length(s["xs"])
    is C => 1
)
print(n)
val lit: S[] = [{ "k": "c" }, { "k": "a", "v": 3 }]
push(lit, { "k": "a", "v": 4 })
print(show(lit))
val empty: S[] = []
push(empty, { "k": "c" })
print(show(empty))
"##;

pub(crate) const SUM_ARRAY_OPS: &str = r##"val arr: S[] = [{ "k": "a", "v": 5 }, { "k": "b", "s": "q", "xs": [1] }, { "k": "c" }, { "k": "a", "v": 2 }]
val sl = slice(arr, 1, 3)
print(show(sl))
val cc = concat(arr, sl)
print(show(cc))
val mp = arr.map(s => s)
print(show(mp))
val fl = arr.filter(s =>
  return match s
    is A => true
    else => false
)
print(show(fl))
val so = sort(arr, (x, y) => length(describe(x)) - length(describe(y)))
print(show(so))
set(arr, 0, { "k": "c" })
print(show(arr))
arr[1] = { "k": "a", "v": 77 }
print(show(arr))
print(show(sl))
print(show(mp))
arr[3] = arr[1]
print(show(arr))
val rv = reverse(arr)
print(show(rv))
"##;

pub(crate) const SUM_ARRAY_NULLABLE: &str = r##"val arr: (S | Null)[] = []
push(arr, { "k": "a", "v": 1 })
push(arr, null)
push(arr, { "k": "c" })
var out = ""
arr.for(s =>
  val d = match s
    is Null => "null"
    else => describe(s)
  out = "${out}${d} "
)
print(out)
type Holder = { "items": S[], "n": Int32 }
val h: Holder = { "items": [], "n": 0 }
push(h["items"], { "k": "a", "v": 9 })
push(h["items"], { "k": "b", "s": "z", "xs": [] })
print(show(h["items"]))
val ma: { String: S[] } = {}
ma["k"] = [{ "k": "c" }]
print(length(ma["k"]))
"##;

pub(crate) const SUM_ARRAY_REC: &str = r##"import { print } from "std/io"
import { push, length } from "std/array"
import { for, range } from "std/iter"
type Leaf = { "k": "leaf", "v": Int32 }
type Node = { "k": "node", "l": Tree, "r": Tree, "name": String }
type Tree = Leaf | Node
val build = (d: Int32): Tree =>
  return if d == 0 then
    { "k": "leaf", "v": 1 }
  else
    { "k": "node", "l": build(d - 1), "r": build(d - 1), "name": "n${d}" }
val sum = (t: Tree): Int32 =>
  return match t
    is Leaf => t["v"]
    is Node => sum(t["l"]) + sum(t["r"])
val trees: Tree[] = []
range(0, 20).for(i =>
  val t = build(i % 6)
  push(trees, t)
  push(trees, t)
)
var total = 0
trees.for(t => total = total + sum(t))
print(total)
print(length(trees))
"##;

pub(crate) const SUM_ARRAY_DROPVIEW: &str = r##"type Other = { "o": "x", "n": Int32 }
val arr: S[] = []
push(arr, { "k": "b", "s": "keep", "xs": [1, 2, 3] })
val view: AnyVal = arr
push(view, { "plain": "map", "n": [1] })
val o: Other = { "o": "x", "n": 3 }
push(view, o)
push(arr, { "k": "a", "v": 8 })
print(length(arr))
print(describe(arr[0]))
print(describe(arr[3]))
val copy = slice(arr, 0, 2)
print(length(copy))
val grown: S[] = []
range(0, 40).for(i =>
  push(grown, { "k": "b", "s": "g${i}", "xs": [i] })
)
val gv: AnyVal = grown
range(0, 40).for(i => push(gv, { "extra": "e${i}" }))
print(length(grown))
"##;

pub(crate) const SUM_ARRAY_THREAD: &str = r##"import { async, await, frozen } from "std/async"
val main = (): Null =>
  val arr: S[] = []
  range(0, 30).for(i =>
    push(arr, { "k": "b", "s": "t${i}", "xs": [i] })
    push(arr, { "k": "c" })
    push(arr, { "k": "a", "v": i })
  )
  val p = async(() =>
    var n = 0
    arr.for(s =>
      n = n + match s
        is A => s["v"]
        is B => length(s["xs"])
        is C => 1
    )
    val local: S[] = []
    arr.for(s => push(local, s))
    return n + length(local)
  )
  print(await(p))
  val fz = frozen(arr)
  print(show(slice(fz, 0, 4)))
  val q = async(() =>
    val mine: S[] = []
    fz.for(s => push(mine, s))
    return length(mine)
  )
  print(await(q))
  val copy = slice(fz, 0, 3)
  push(copy, { "k": "c" })
  print(show(copy))
  print(length(fz))
  return null
main()
"##;

pub(crate) const SUM_ARRAY_FAULT: &str = r##"import { async, await } from "std/async"
val build = (n: Int32): Int32 =>
  val arr: S[] = []
  val keep: S = { "k": "b", "s": "kept", "xs": [1] }
  range(0, n).for(i =>
    push(arr, keep)
    val twice: S = { "k": "b", "s": "t${i}", "xs": [i] }
    push(arr, twice)
    push(arr, twice)
    push(arr, { "k": "a", "v": i })
    push(arr, { "k": "b", "s": "s${i}", "xs": [i] })
    if i == 7 then
      val w: Int32[] = [1]
      print("${w[9]}")
  )
  return length(arr)
val a = async(() => build(5))
val b = async(() => build(12))
print(if await(a) is Error then "a-error" else "a-ok")
print(if await(b) is Error then "b-error" else "b-ok")
print("done")
"##;

/// The numbers of the `runN` functions in [`SUM_FAULT_FUNCTIONS`].
pub(crate) const SUM_FAULT_CASES: &[usize] = &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58];

/// One function per way a frame can hold a sum value when a fault unwinds through it (#1016): a local, a parameter,
/// a temporary, a field or element, a nullable or recursive sum, a value moved into a call, a loop, a `match` arm, a
/// closure, a nested `async`, a tail call, and each kind of fault. Each is run in a thunk that faults (`9`) and in
/// one that does not (`0`).
const SUM_FAULT_FUNCTIONS: &str = r###"import { print } from "std/io"
import { async, await, shared, withLock, get, set } from "std/async"
import { push, length } from "std/array"
import { range, for, map, while } from "std/iter"
type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "s": String, "xs": Int32[] }
type C = { "k": "c", "w": Int32 }
type S = A | B
type S3 = A | B | C
type Nil = { "t": "nil" }
type Cons = { "t": "cons", "head": Int32, "tail": L }
type L = Nil | Cons
type R = { "s": S, "n": Int32 }
val boom = (n: Int32): Int32 =>
  val w: Int32[] = [1]
  return w[n]
val mk = (i: Int32): S =>
  return if i % 2 == 0 then { "k": "a", "v": i } else { "k": "b", "s": "s${i}", "xs": [i, i] }
val describe = (s: S): String =>
  return match s
    is A => "a${s["v"]}"
    is B => "b${s["s"]}${length(s["xs"])}"
val sumList = (l: L): Int32 =>
  return match l
    is Nil => 0
    is Cons => l["head"] + sumList(l["tail"])
val build = (n: Int32): L =>
  var l: L = { "t": "nil" }
  range(0, n).for(i => l = { "t": "cons", "head": i, "tail": l })
  return l
// 01_local
val run1 = (n: Int32): Int32 =>
  val keepA: S = mk(2)
  val keepB: S = mk(1)
  val x = boom(n)
  print(describe(keepA))
  print(describe(keepB))
  return x

// 02_param
val f2 = (s: S, n: Int32): Int32 =>
  val x = boom(n)
  print(describe(s))
  return x
val run2 = (n: Int32): Int32 =>
  return f2(mk(1), n)

// 03_temp_mid_expr
val g3 = (s: S, x: Int32): Int32 =>
  return x + length(describe(s))
val run3 = (n: Int32): Int32 =>
  return g3(mk(1), boom(n)) + g3(mk(3), 1)

// 04_record_field
val run4 = (n: Int32): Int32 =>
  val r: R = { "s": mk(1), "n": n }
  val x = boom(n)
  print(describe(r["s"]))
  return x

// 05_array_elems
val run5 = (n: Int32): Int32 =>
  val arr: S[] = [mk(1), mk(2)]
  push(arr, mk(3))
  val x = boom(n)
  print("${length(arr)}")
  return x

// 06_array_elem_read
val run6 = (n: Int32): Int32 =>
  val arr: S[] = [mk(1), mk(2)]
  val e = arr[0]
  val x = boom(n)
  print(describe(e))
  print("${length(arr)}")
  return x

// 07_nullable
val run7 = (n: Int32): Int32 =>
  val s: S | Null = if n > 100 then null else mk(1)
  val x = boom(n)
  print(if s is Null then "null" else describe(s))
  return x

// 08_recursive
val run8 = (n: Int32): Int32 =>
  val l = build(5)
  val x = boom(n)
  print("${sumList(l)}")
  return x

// 09_recursive_deep_fault
val walk9 = (l: L, n: Int32): Int32 =>
  return match l
    is Nil => boom(n)
    is Cons => l["head"] + walk9(l["tail"], n)
val run9 = (n: Int32): Int32 =>
  return walk9(build(5), n)

// 10_recursive_child_read
val run10 = (n: Int32): Int32 =>
  val l = build(5)
  return match l
    is Nil => 0
    is Cons =>
      val t = l["tail"]
      val x = boom(n)
      x + sumList(t)

// 11_moved_into_faulting_call
val eat11 = (s: S, n: Int32): Int32 =>
  return boom(n)
val run11 = (n: Int32): Int32 =>
  return eat11(mk(1), n)

// 12_returned_after_fault
val mkf12 = (n: Int32): S =>
  val s: S = mk(1)
  val x = boom(n)
  return if x > 100 then mk(2) else s
val run12 = (n: Int32): Int32 =>
  return length(describe(mkf12(n)))

// 13_returned_direct
val mkf13 = (n: Int32): S =>
  val s: S = mk(1)
  boom(n)
  return s
val run13 = (n: Int32): Int32 =>
  return length(describe(mkf13(n)))

// 14_loop_for
val run14 = (n: Int32): Int32 =>
  var total = 0
  range(0, 12).for(i =>
    val s: S = mk(i)
    if i == 7 then
      total = total + boom(n)
    total = total + length(describe(s))
  )
  return total

// 15_loop_while_var
val run15 = (n: Int32): Int32 =>
  var cur: S = mk(1)
  var i = 0
  while(() =>
    cur = mk(i)
    if i == 7 then
      i = i + boom(n)
    i = i + 1
    return i < 10
  )
  print(describe(cur))
  return i

// 16_match_arm
val run16 = (n: Int32): Int32 =>
  val s: S = mk(1)
  return match s
    is A => s["v"]
    is B => length(s["xs"]) + boom(n) + length(s["xs"])

// 17_closure_called
val run17 = (n: Int32): Int32 =>
  val s: S = mk(1)
  val f = (k: Int32): Int32 => boom(k) + length(describe(s))
  return f(n)

// 18_closure_before_call
val run18 = (n: Int32): Int32 =>
  val s: S = mk(1)
  val f = (k: Int32): Int32 => k + length(describe(s))
  val x = boom(n)
  return x + f(0)

// 19_nested_async_outer_faults
val run19 = (n: Int32): Int32 =>
  val s: S = mk(1)
  val inner = async(() => boom(n))
  val r = await(inner)
  val x = if r is Error then 100 else 0
  val y = boom(n)
  print(describe(s))
  return x + y

// 20_nested_async_inner_faults
val run20 = (n: Int32): Int32 =>
  val s: S = mk(1)
  val inner = async(() =>
    val t: S = mk(3)
    val x = boom(n)
    print(describe(t))
    return x
  )
  val r = await(inner)
  print(describe(s))
  return if r is Error then boom(n) else 0

// 21_fault_div_zero
val run21 = (n: Int32): Int32 =>
  val keep: S = mk(1)
  val x = 10 / (n - 9)
  print(describe(keep))
  return x

// 22_fault_mod_zero
val run22 = (n: Int32): Int32 =>
  val keep: S = mk(1)
  val x = 10 % (n - 9)
  print(describe(keep))
  return x

// 23_fault_generic_array_oob
val run23 = (n: Int32): Int32 =>
  val keep: S = mk(1)
  val ws: S[] = [mk(3)]
  val x = length(describe(ws[n]))
  print(describe(keep))
  return x

// 24_fault_nonexhaustive_match
val run24 = (n: Int32): Int32 =>
  val keep: S = mk(1)
  val x = match n
    is 0 => 1
    is 1 => 2
  print(describe(keep))
  return x

// 25_fault_bad_destructure
val run25 = (n: Int32): Int32 =>
  val keep: S = mk(1)
  val any: AnyVal = if n == 9 then 5 else [1, 2]
  val [a, b] = any
  print(describe(keep))
  return 1

// 26_var_cell_captured
val run26 = (n: Int32): Int32 =>
  var cur: S = mk(1)
  val setIt = (i: Int32): Int32 =>
    cur = mk(i)
    return i
  setIt(3)
  val x = boom(n)
  print(describe(cur))
  return x

// 28_map_callback
val run28 = (n: Int32): Int32 =>
  val arr: S[] = [mk(1), mk(2), mk(3)]
  val ls = arr.map(s => length(describe(s)) + boom(n))
  return length(ls)

// 29_anyval_view
val run29 = (n: Int32): Int32 =>
  val s: S = mk(1)
  val a: AnyVal = s
  val x = boom(n)
  print("${a}")
  return x

// 30_if_phi
val run30 = (n: Int32): Int32 =>
  val s: S = if n > 4 then mk(1) else mk(3)
  val x = boom(n)
  print(describe(s))
  return x

// 31_cons_child_adopted
val run31 = (n: Int32): Int32 =>
  val tail = build(3)
  val l: L = { "t": "cons", "head": boom(n), "tail": tail }
  return sumList(l)

// 32_nullable_recursive
type T32 = { "v": Int32, "next": S | Null }
val run32 = (n: Int32): Int32 =>
  val t: T32 = { "v": 1, "next": mk(1) }
  val nx = t["next"]
  val x = boom(n)
  print(if nx is Null then "null" else describe(nx))
  return x

// 33_map_built_then_fault
val run33 = (n: Int32): Int32 =>
  val made = range(0, 6).map(i => mk(i))
  val x = boom(n)
  print("${length(made)}")
  return x

// 34_two_frames
val inner34 = (n: Int32): Int32 =>
  val a: S = mk(1)
  val x = boom(n)
  print(describe(a))
  return x
val mid34 = (n: Int32): Int32 =>
  val b: S = mk(3)
  val l = build(4)
  val x = inner34(n)
  print(describe(b))
  return x + sumList(l)
val run34 = (n: Int32): Int32 =>
  val c: S = mk(5)
  val x = mid34(n)
  print(describe(c))
  return x

// 35_fault_nonexhaustive_in_callee
val pick35 = (n: Int32): Int32 =>
  return match n
    is 0 => 1
    is 1 => 2
val run35 = (n: Int32): Int32 =>
  val keep: S = mk(1)
  val x = pick35(n)
  print(describe(keep))
  return x

// 36_fault_destructure_in_callee
val split36 = (n: Int32): Int32 =>
  val any: AnyVal = if n == 9 then 5 else [1, 2]
  val [a, b] = any
  return 1
val run36 = (n: Int32): Int32 =>
  val keep: S = mk(1)
  val x = split36(n)
  print(describe(keep))
  return x

// 37_loop_carried_var
val run37 = (n: Int32): Int32 =>
  var acc: S = mk(1)
  range(0, 6).for(i =>
    acc = if i % 2 == 0 then mk(i + 1) else acc
    if i == 4 then
      boom(n)
  )
  print(describe(acc))
  return 1

// 38_early_return
val f38 = (n: Int32): Int32 =>
  val s: S = mk(1)
  if n == 0 then
    return length(describe(s))
  val t: S = mk(3)
  val x = boom(n)
  return x + length(describe(s)) + length(describe(t))
val run38 = (n: Int32): Int32 =>
  return f38(n)

// 40_array_for_view
val run40 = (n: Int32): Int32 =>
  val arr: S[] = [mk(1), mk(2), mk(3)]
  var total = 0
  arr.for(s =>
    total = total + boom(n) + length(describe(s))
  )
  return total

// 41_tree_nullable_children
type N41 = { "t": "n", "l": Tree41 | Null, "r": Tree41 | Null }
type Leaf41 = { "t": "leaf", "v": Int32 }
type Tree41 = N41 | Leaf41
val grow41 = (d: Int32): Tree41 =>
  return if d == 0 then { "t": "leaf", "v": d } else { "t": "n", "l": grow41(d - 1), "r": if d % 2 == 0 then null else grow41(d - 1) }
val count41 = (t: Tree41 | Null): Int32 =>
  return match t
    is Null => 0
    is Leaf41 => 1
    is N41 => count41(t["l"]) + count41(t["r"])
val run41 = (n: Int32): Int32 =>
  val t = grow41(4)
  val l: Tree41 | Null = match t
    is N41 => t["l"]
    is Leaf41 => null
  val x = boom(n)
  return x + count41(t) + count41(l)

// 42_shared_twice
val run42 = (n: Int32): Int32 =>
  val s: S = mk(1)
  val arr: S[] = []
  push(arr, s)
  push(arr, s)
  val r: R = { "s": s, "n": 1 }
  val x = boom(n)
  print(describe(s))
  print("${length(arr)}${r["n"]}")
  return x

// 43_fault_in_node_literal_args
val run43 = (n: Int32): Int32 =>
  val a = build(2)
  val l: L = { "t": "cons", "head": 1, "tail": { "t": "cons", "head": boom(n), "tail": a } }
  val m: S = { "k": "b", "s": "x${n}", "xs": [boom(n)] }
  return sumList(l) + length(describe(m))

// 57_held_for_a_later_merge
val run57 = (n: Int32): Int32 =>
  val v: S = mk(3)
  val x = boom(n)
  val w: S = if n > 4 then v else v
  print(describe(w))
  return x

// 44_shared_cell_read
val run44 = (n: Int32): Int32 =>
  val sh = shared(mk(1))
  val keep: S = mk(2)
  val got = get(sh)
  print(describe(got))
  set(sh, mk(4))
  val x = boom(n)
  print(describe(keep))
  return x

// 46_nested_async_captures
val run46 = (n: Int32): Int32 =>
  val s: S = mk(1)
  val inner = async(() => boom(n) + length(describe(s)))
  val keep: S = mk(3)
  val r = await(inner)
  print(describe(keep))
  return if r is Error then boom(n) else r

// 47_widened_to_larger_sum
val run47 = (n: Int32): Int32 =>
  val s: S = mk(1)
  val w: S3 = s
  val x = boom(n)
  print(describe(s))
  print(match w
    is A => "a"
    is B => "b"
    is C => "c")
  return x

// 48_nullable_and_anyval_views
val run48 = (n: Int32): Int32 =>
  val s: S = mk(1)
  val m: S | Null = s
  val a: AnyVal = s
  val x = boom(n)
  print(describe(s))
  print(if m is Null then "null" else describe(m))
  print("${a}")
  return x

// 49_while_loop_carried
val run49 = (n: Int32): Int32 =>
  var cur: S = mk(1)
  var i = 0
  while(() =>
    val next: S = mk(i)
    cur = next
    i = i + 1
    if i == 5 then
      i = i + boom(n)
    return i < 8
  )
  print(describe(cur))
  return i

// 50_deep_list
val run50 = (n: Int32): Int32 =>
  val l = build(100000)
  val x = boom(n)
  return x + sumList(l)

// 51_node_in_record_array_closure
val run51 = (n: Int32): Int32 =>
  val s: S = mk(1)
  val r: R = { "s": s, "n": 1 }
  val arr: S[] = [s, s]
  val f = (k: Int32): Int32 => k + length(describe(s))
  val x = boom(n)
  print(describe(r["s"]))
  return x + f(1) + length(arr)

// 52_loop_local_and_captured
val run52 = (n: Int32): Int32 =>
  val s: S = mk(1)
  var t = 0
  range(0, 4).for(i =>
    val local: S = mk(i)
    t = t + length(describe(local)) + length(describe(s))
    if i == 2 then
      t = t + boom(n)
  )
  return t

// 53_returned_after_fault
val keep53 = (s: S, n: Int32): S =>
  val x = boom(n)
  return if x > 5 then mk(9) else s
val run53 = (n: Int32): Int32 =>
  val a: S = mk(1)
  val b = keep53(a, n)
  return length(describe(a)) + length(describe(b))

// 55_borrowed_node_and_record
val callee55 = (s: S, r: R, n: Int32): Int32 =>
  val x = boom(n)
  return x + length(describe(s)) + length(describe(r["s"]))
val run55 = (n: Int32): Int32 =>
  val s: S = mk(1)
  val r: R = { "s": mk(2), "n": 1 }
  return callee55(s, r, n) + callee55(mk(3), r, 0)

// 56_match_arm_with_second_node
val run56 = (n: Int32): Int32 =>
  val s: S = mk(1)
  val t: S = mk(2)
  return match s
    is A => boom(n)
    is B =>
      val u = describe(t)
      boom(n) + length(u) + length(s["xs"])

// 39_callback
val apply39 = (f: (S) => Int32, s: S): Int32 =>
  return f(s)
val run39 = (n: Int32): Int32 =>
  return apply39(s => boom(n) + length(describe(s)), mk(1))

// 45_fault_in_lock_callback
val run45 = (n: Int32): Int32 =>
  val sh = shared(mk(1))
  val keep: S = mk(2)
  val r = sh.withLock(s => boom(n) + length(describe(s)))
  print(describe(keep))
  return r

// 58_partial_application
val withPartial58 = (n: Int32, s: S): Int32 =>
  val x = boom(n)
  return x + length(describe(s))
val run58 = (n: Int32): Int32 =>
  val f = withPartial58(n,)
  return f(mk(1))
// 27_tail_call
val loop27 = (s: S, i: Int32, n: Int32): Int32 =>
  if i == 0 then
    return boom(n) + length(describe(s))
  return loop27(mk(i), i - 1, n)
val run27 = (n: Int32): Int32 =>
  return loop27(mk(1), 5, n)

// 54_tail_call_two_slots
val spin54 = (s: S, t: S, i: Int32, n: Int32): Int32 =>
  if i == 0 then
    return boom(n) + length(describe(s)) + length(describe(t))
  return spin54(t, mk(i), i - 1, n)
val run54 = (n: Int32): Int32 =>
  return spin54(mk(1), mk(2), 6, n)
"###;

/// [`SUM_FAULT_FUNCTIONS`] with one pair of thunks per function, and a line `cN <faulting> <not faulting>` for each.
pub(crate) fn sum_fault_matrix() -> String {
    let mut src = SUM_FAULT_FUNCTIONS.to_string();
    for i in SUM_FAULT_CASES {
        src.push_str(&format!(
            "val p{i} = async(() => run{i}(9))\nval q{i} = async(() => run{i}(0))\nprint(\"c{i} ${{if await(p{i}) is Error then \"error\" else \"ok\"}} ${{if await(q{i}) is Error then \"error\" else \"ok\"}}\")\n"
        ));
    }
    return src;
}

#[test]
fn test_sum_array_push_keeps_one_node_shared_by_every_holder() {
    let src = sum_array_src(SUM_ARRAY_SHARE);
    let expected = run(&src);
    assert_eq!(
        expected,
        vec![
            r#"a42 a42 "#,
            r#"a42"#,
            r#"a42 a42 byy2 "#,
            r#"byy2"#,
        ]
    );
    assert_eq!(run_rc_exact(&src), expected);
}

#[test]
fn test_sum_array_node_written_through_an_anyval_view_is_seen_by_every_holder() {
    let src = sum_array_src(SUM_ARRAY_VIEW);
    let expected = run(&src);
    assert_eq!(
        expected,
        vec![
            r#"a42 a42 "#,
            r#"a42"#,
            r#"a42 a42 bww1 "#,
            r#"bww1"#,
            r#"a7 a7 bww1 "#,
            r#"a7"#,
            r#"a7 a7 bww1 c "#,
            r#"4"#,
            r#"a7 a7 bww1 a100 "#,
            r#"c a7 bww1 a100 "#,
            r#"a7"#,
        ]
    );
    assert_eq!(run_rc_exact(&src), expected);
}

#[test]
fn test_sum_array_push_grows_and_pushes_into_empty_literals() {
    let src = sum_array_src(SUM_ARRAY_GROW);
    let expected = run(&src);
    assert_eq!(
        expected,
        vec![
            r#"100"#,
            r#"a0"#,
            r#"bs12"#,
            r#"c"#,
            r#"a99"#,
            r#"1782"#,
            r#"c a3 a4 "#,
            r#"c "#,
        ]
    );
    assert_eq!(run_rc_exact(&src), expected);
}

#[test]
fn test_sum_array_derived_arrays_and_index_assignment_keep_their_elements() {
    let src = sum_array_src(SUM_ARRAY_OPS);
    let expected = run(&src);
    assert_eq!(
        expected,
        vec![
            r#"bq1 c "#,
            r#"a5 bq1 c a2 bq1 c "#,
            r#"a5 bq1 c a2 "#,
            r#"a5 a2 "#,
            r#"c a5 a2 bq1 "#,
            r#"c bq1 c a2 "#,
            r#"c a77 c a2 "#,
            r#"bq1 c "#,
            r#"a5 bq1 c a2 "#,
            r#"c a77 c a77 "#,
            r#"a77 c a77 c "#,
        ]
    );
    assert_eq!(run_rc_exact(&src), expected);
}

#[test]
fn test_sum_array_nullable_elements_and_arrays_held_by_records_and_maps() {
    let src = sum_array_src(SUM_ARRAY_NULLABLE);
    let expected = run(&src);
    assert_eq!(
        expected,
        vec![
            r#"a1 null c "#,
            r#"a9 bz0 "#,
            r#"1"#,
        ]
    );
    assert_eq!(run_rc_exact(&src), expected);
}

#[test]
fn test_sum_array_of_a_recursive_sum_pushes_shared_trees() {
    let src = SUM_ARRAY_REC.to_string();
    let expected = run(&src);
    assert_eq!(
        expected,
        vec![
            r#"384"#,
            r#"40"#,
        ]
    );
    assert_eq!(run_rc_exact(&src), expected);
}

#[test]
fn test_sum_array_holding_values_pushed_through_an_anyval_view_drops_them() {
    let src = sum_array_src(SUM_ARRAY_DROPVIEW);
    let expected = run(&src);
    assert_eq!(
        expected,
        vec![
            r#"4"#,
            r#"bkeep3"#,
            r#"a8"#,
            r#"2"#,
            r#"80"#,
        ]
    );
    assert_eq!(run_rc_exact(&src), expected);
}

#[test]
fn test_sum_array_is_sent_to_another_thread_and_frozen() {
    let src = sum_array_src(SUM_ARRAY_THREAD);
    let expected = run(&src);
    assert_eq!(
        expected,
        vec![
            r#"585"#,
            r#"bt01 c a0 bt11 "#,
            r#"90"#,
            r#"bt01 c a0 c "#,
            r#"90"#,
        ]
    );
    assert_eq!(run_rc_exact(&src), expected);
}

#[test]
fn test_sum_array_fault_part_way_through_building_in_a_thread() {
    let src = sum_array_src(SUM_ARRAY_FAULT);
    let expected = run(&src);
    assert_eq!(
        expected,
        vec![
            r#"a-ok"#,
            r#"b-error"#,
            r#"done"#,
        ]
    );
    assert_eq!(run_rc_exact(&src), expected);
}

#[test]
fn test_payloadless_variants_of_an_unwritten_sum_are_shared_and_a_written_sum_keeps_its_own() {
    let shared = r##"import { print } from "std/io"
import { push, length } from "std/array"
import { range, for } from "std/iter"
type L = { "k": "l" }
type R = { "k": "r" }
type N = { "k": "n", "v": Int32 }
type T = L | R | N
val name = (x: T): String =>
  return match x
    is L => "l"
    is R => "r"
    is N => "n${x["v"]}"
val mk = (i: Int32): T =>
  return if i % 3 == 0 then { "k": "l" } else if i % 3 == 1 then { "k": "r" } else { "k": "n", "v": i }
val arr: T[] = []
range(0, 9).for(i => push(arr, mk(i)))
val a: T = { "k": "l" }
val b: T = { "k": "l" }
push(arr, a)
push(arr, b)
var out = ""
arr.for(x => out = "${out}${name(x)} ")
print(out)
print(a == b)
print(a == arr[0])
print(arr[0] == arr[1])
"##;
    let expected = run(shared);
    assert_eq!(expected, vec!["l r n2 l r n5 l r n8 l l ", "true", "true", "false"]);
    assert_eq!(run_rc_exact(shared), expected);

    let written = r##"import { print } from "std/io"
import { push } from "std/array"
type P = { "k": "p" }
type Q = { "k": "q" }
type PQ = P | Q
val name = (x: PQ): String =>
  return match x
    is P => "p"
    is Q => "q"
val arr: PQ[] = []
push(arr, { "k": "p" })
push(arr, { "k": "p" })
val view: AnyVal = arr
view[0]["k"] = "q"
print(name(arr[0]))
print(name(arr[1]))
"##;
    let expected = run(written);
    assert_eq!(expected, vec!["q", "p"]);
    assert_eq!(run_rc_exact(written), expected);
}

#[test]
fn test_sum_array_element_written_by_index_assignment_is_one_shared_node() {
    let src = sum_array_src(
        r#"val arr: S[] = [{ "k": "a", "v": 1 }]
arr[0] = { "k": "a", "v": 41 }
val other: S[] = [arr[0]]
val ov: AnyVal = other
ov[0]["v"] = 73
print(describe(arr[0]))
val av: AnyVal = arr
av[0]["v"] = 80
print(describe(other[0]))
val pushed: S[] = []
push(pushed, { "k": "b", "s": "x", "xs": [1] })
pushed[0] = { "k": "a", "v": 5 }
val mapped = pushed.map(x => x)
val mv: AnyVal = mapped
mv[0]["v"] = 71
print(describe(pushed[0]))
"#,
    );
    let expected = run(&src);
    assert_eq!(expected, vec!["a73", "a80", "a71"]);
    assert_eq!(run_rc_exact(&src), expected);
}

#[test]
fn test_sort_of_a_sum_array_shares_its_elements_like_a_record_array() {
    let src = r##"import { print } from "std/io"
import { sort } from "std/array"
type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "s": String }
type S = A | B
type R = { "k": String, "v": Int32 }
val cmpS = (x: S, y: S): Int32 => 0
val main = (): Null =>
  val u: S[] = [{ "k": "a", "v": 1 }, { "k": "a", "v": 2 }]
  val us = sort(u, (x, y) => 0)
  val vu: AnyVal = us
  vu[0]["v"] = 99
  val named: S[] = [{ "k": "a", "v": 1 }, { "k": "a", "v": 2 }]
  val ns = sort(named, cmpS)
  val vn: AnyVal = ns
  vn[1]["v"] = 98
  val r: R[] = [{ "k": "a", "v": 1 }, { "k": "a", "v": 2 }]
  val rs = sort(r, (x, y) => 0)
  val vr: AnyVal = rs
  vr[0]["v"] = 99
  print("union: ${u[0]["v"]}  named: ${named[1]["v"]}  record: ${r[0]["v"]}")
  return null
main()
"##;
    assert_eq!(run(src), vec!["union: 99  named: 98  record: 99"]);
}

#[test]
fn test_array_functions_share_the_elements_of_a_sum_array() {
    let src = r##"import { print } from "std/io"
import { sort, sortBy, reverse, slice, unique, partition, groupBy } from "std/array"
import { filter, concat, take, drop, map } from "std/iter"
type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "s": String }
type S = A | B
val check = (name: String, make: (S[]) => AnyVal): Null =>
  val u: S[] = [{ "k": "a", "v": 1 }, { "k": "a", "v": 2 }]
  val r = make(u)
  r[0]["v"] = 99
  print("${name} ${if u[0]["v"] == 99 || u[1]["v"] == 99 then "shared" else "copied"}")
  return null
val cmp = (x: S, y: S): Int32 => 0
val part = (u: S[]): S[] =>
  val g: S[] = partition(u, (p, i) => i == 0)[0]
  return g
val same = (u: S[]): S[] =>
  val g: S[] = map(u, p => p)
  return g
val grp = (u: S[]): S[] =>
  val g: S[] = groupBy(u, p => "g")["g"] ?? []
  return g
check("sort", u => sort(u, cmp))
check("sortBy", u => sortBy(u, p => 0))
check("reverse", u => reverse(u))
check("filter", u => filter(u, p => true))
check("slice", u => slice(u, 0, 2))
check("concat", u => concat(u, u))
check("unique", u => unique(u))
check("partition", part)
check("groupBy", grp)
check("take", u => take(u, 2))
check("drop", u => drop(u, 0))
check("map", same)
"##;
    let want: Vec<String> = ["sort", "sortBy", "reverse", "filter", "slice", "concat", "unique", "partition", "groupBy", "take", "drop", "map"]
        .iter()
        .map(|n| format!("{n} shared"))
        .collect();
    assert_eq!(run(src), want);
}

#[test]
fn test_push_of_an_optional_sum_value_into_a_sum_array_is_refused() {
    let src = r#"import { push } from "std/array"
type Shape = { "k": "c", "r": Float64 } | { "k": "r", "w": Float64 }
val m: { String: Shape } = { "a": { "k": "c", "r": 2.0 } }
val out: Shape[] = []
push(out, m["a"])
"#;
    let (ok, msg) = check_source(src);
    assert!(!ok, "expected a compile error");
    assert!(msg.contains("which cannot hold null"), "{msg}");
}

// An object pattern whose literal is on the discriminant of a sum is decided by the node's tag alone;
// patterns the tag cannot decide (another literal, a nullable or undeclared key) still read the value.
#[test]
fn test_object_patterns_on_a_sum() {
    let src = r#"import { print } from "std/io"
import { range, for, map } from "std/iter"

type Circle = { "kind": "circle", "r": Int32 }
type Rect = { "kind": "rect", "w": Int32, "h": Int32 }
type Tag = { "kind": "tag", "label": String, "note": String | Null }
type Shape = Circle | Rect | Tag

val shapes: Shape[] = [
  { "kind": "circle", "r": 3 },
  { "kind": "rect", "w": 0, "h": 5 },
  { "kind": "rect", "w": 2, "h": 5 },
  { "kind": "tag", "label": "héllo", "note": null },
  { "kind": "tag", "label": "x", "note": "n" }
]

val has_ = (s: Shape): String =>
  match s
    has { "kind": "circle", "r": r } => return "circle ${r}"
    has { "kind": "rect", "w": 0 } => return "flat"
    has { "kind": "rect", "w": w, "h": h } when w > 1 => return "rect ${w * h}"
    has { "kind": "tag", "note": n } => return "noted ${n}"
    has { "kind": "tag", "label": l } => return "tag ${l}"
    else => return "other"

val is_ = (s: Shape): String =>
  match s
    is { "kind": "circle", "r": r } => return "circle ${r}"
    is { "kind": "tag", "label": l, "note": n } => return "tag ${l} ${n}"
    is { "kind": "rect", "h": h } => return "rect ${h}"
    else => return "other"

val loose = (s: Shape | Null): String =>
  match s
    has { "r": r } => return "r ${r}"
    has { "kind": "circle", "w": w } => return "never ${w}"
    has { "kind": "rect", "h": h } => return "h ${h}"
    is Null => return "null"
    else => return "else"

range(0, 5).for(i =>
  val s = shapes[i]
  print("${has_(s)} / ${is_(s)} / ${loose(s)} / ${s has { "kind": "rect" }} ${s has { "kind": "circle", "r": _ }}"))
print(loose(null))
"#;
    assert_eq!(
        run(src),
        [
            "circle 3 / circle 3 / r 3 / false true",
            "flat / rect 5 / h 5 / true false",
            "rect 10 / rect 5 / h 5 / true false",
            "noted null / tag héllo null / else / false false",
            "noted n / tag x n / else / false false",
            "null",
        ]
    );
}

const UNION_FROM_ANYVAL: &str = r##"import { print } from "std/io"
import { push } from "std/array"
import { for } from "std/iter"
import { async, await } from "std/async"
type In = { "n": Int32 }
type C = { "kind": "c", "r": Int32, "in": In }
type Q = { "kind": "q", "w": Int32 }
type S = C | Q
type Ss = S[]
type Ns = (C | Q | Null)[]
type B = { "items": Ss }
val setS = (s: S): Null =>
  match s
    is C => s["r"] = 9
    is Q => s["w"] = 9
val row = (): AnyVal => { "kind": "c", "r": 1, "in": { "n": 1 } }
"##;

// #1196: a union value read from parsed data is a copy of it, so writing it faults.
#[test]
fn test_a_write_to_a_union_element_of_an_anyval_list_faults() {
    let cases = [
        "val f = (l: Ss): Null => setS(l[0])\nval v: AnyVal = [row()]\nif v is Ss then f(v)",
        "val f = (l: Ss): Null => l.for(e => setS(e))\nval v: AnyVal = [row()]\nif v is Ss then f(v)",
        "val f = (l: Ss): Null =>\n  val s = l[0]\n  match s\n    is C => s[\"in\"][\"n\"] = 7\n    else => print(0)\nval v: AnyVal = [row()]\nif v is Ss then f(v)",
        "val f = (l: Ns): Null =>\n  val s = l[0]\n  if s != null then setS(s)\nval v: AnyVal = [row(), null]\nif v is Ns then f(v)",
        "val f = (b: B): Null => setS(b[\"items\"][0])\nval v: AnyVal = { \"items\": [row()] }\nif v is B then f(v)",
        "val v: AnyVal = [row()]\nval l: Ss = v\nsetS(l[0])",
        "val v: AnyVal = [{ \"kind\": \"c\", \"r\": 1, \"in\": { \"n\": 1 } }]\nval l: Ss = v\nsetS(l[0])",
    ];
    for case in cases {
        let out = run_expect_err(&format!("{UNION_FROM_ANYVAL}{case}\n"));
        assert!(out.contains("this record was copied"), "{case}: {out}");
    }
}

// Viewing the list changes nothing for its AnyVal holders, elements pushed by typed code stay
// writable, and `fromJson` gives writable elements.
#[test]
fn test_an_anyval_list_read_as_a_union_list_stays_as_it_was() {
    let src = format!(
        r##"{UNION_FROM_ANYVAL}val f = (l: Ss): Null =>
  l.push({{ "kind": "q", "w": 2 }})
  setS(l[1])
  print(l)
val v: AnyVal = [row()]
if v is Ss then f(v)
print(v)
val d = Ss.fromJson(v)
if d is Ss then
  setS(d[0])
  print(d[0])
v[0]["z"] = 2
v[0]["r"] = "x"
print(v[0])
val t: AnyVal = [row()]
val g = (): Null =>
  print(await(async(() =>
    val m: Ss = t
    return m[0]
  )))
g()
print(t)
"##
    );
    let want = [
        r#"[{"kind": "c", "r": 1, "in": {"n": 1}}, {"kind": "q", "w": 9}]"#,
        r#"[{"kind": "c", "r": 1, "in": {"n": 1}}, {"kind": "q", "w": 9}]"#,
        r#"{"kind": "c", "r": 9, "in": {"n": 1}}"#,
        r#"{"kind": "c", "r": "x", "in": {"n": 1}, "z": 2}"#,
        r#"{"kind": "c", "r": 1, "in": {"n": 1}}"#,
        r#"[{"kind": "c", "r": 1, "in": {"n": 1}}]"#,
    ];
    if let Some(out) = run_asan_case(&src, false, false) {
        assert_eq!(out, want);
    }
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, want);
    }
}

// #1197: a map holds the union value itself, so a write to the value read from it reaches the map.
#[test]
fn test_a_write_to_a_union_value_read_from_a_map_is_kept() {
    let src = r##"import { print } from "std/io"
import { keys } from "std/object"
import { async, await } from "std/async"
type C = { "kind": "c", "r": Int32, "name": String }
type Q = { "kind": "q", "w": Int32 }
type S = C | Q
type M = { String: S }
type N = { Int32: S }
type Mn = { String: S | Null }
type Deep = { String: M }
val setS = (s: S): Null =>
  match s
    is C => s["r"] = 9
    is Q => s["w"] = 9
val mk = (): S => { "kind": "c", "r": 1, "name": "x" }
val get = (m: M, k: String): Null =>
  val s = m[k]
  if s != null then setS(s)
val f = (m: M): Null =>
  get(m, "a")
  get(m, "b")
  m["c"] = mk()
  get(m, "c")
  m["d"] = { "kind": "q", "w": 1 }
  get(m, "d")
  val key = "e"
  val l: M = { [key]: { "kind": "c", "r": 1, "name": "computed" } }
  get(l, key)
  print(m)
  print(l)
  print(m.keys())
f({ "a": { "kind": "c", "r": 1, "name": "literal" }, "b": mk() })
val n: N = { 1: mk() }
val g = (m: N): Null =>
  val s = m[1]
  if s != null then setS(s)
  m[2] = mk()
  val u = m[2]
  if u != null then setS(u)
  print(m)
g(n)
val h = (m: Mn): Null =>
  val s = m["a"]
  if s != null then setS(s)
  m["b"] = mk()
  val y = m["b"]
  if y != null then setS(y)
  print(m)
h({ "a": mk(), "z": null })
val deep = (d: Deep): Null =>
  val m = d["o"]
  if m != null then get(m, "a")
  print(d)
deep({ "o": { "a": mk() } })
val decoded = M.fromJson({ "a": { "kind": "c", "r": 1, "name": "json" } })
if decoded is M then
  get(decoded, "a")
  print(decoded)
print(await(async(() =>
  val t: M = { "a": mk() }
  get(t, "a")
  return t
)))
"##;
    let c = |r: u32, name: &str| format!(r#"{{"kind": "c", "r": {r}, "name": "{name}"}}"#);
    let want = [
        format!(r#"{{"a": {}, "b": {}, "c": {}, "d": {{"kind": "q", "w": 9}}}}"#, c(9, "literal"), c(9, "x"), c(9, "x")),
        format!(r#"{{"e": {}}}"#, c(9, "computed")),
        r#"["a", "b", "c", "d"]"#.to_string(),
        format!(r#"{{"1": {}, "2": {}}}"#, c(9, "x"), c(9, "x")),
        format!(r#"{{"a": {}, "z": null, "b": {}}}"#, c(9, "x"), c(9, "x")),
        format!(r#"{{"o": {{"a": {}}}}}"#, c(9, "x")),
        format!(r#"{{"a": {}}}"#, c(9, "json")),
        format!(r#"{{"a": {}}}"#, c(9, "x")),
    ];
    if let Some(out) = run_asan_case(src, false, false) {
        assert_eq!(out, want);
    }
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_a_tuple_holds_a_union_value_itself() {
    let src = r##"import { print } from "std/io"
import { push } from "std/array"
import { values, entries } from "std/object"
import { for } from "std/iter"
type C = { "kind": "c", "r": Int32 }
type Q = { "kind": "q", "w": Int32 }
type S = C | Q
val set = (s: S | Null, n: Int32): Null =>
  if s is Q then s["w"] = n
val s: S = { "kind": "q", "w": 1 }
val t: [String, S] = ["a", s]
set(t[1], 2)
print(s)
var u: [String, S] = ["a", { "kind": "q", "w": 1 }]
u[1] = s
set(u[1], 3)
print(t)
type M = { String: S }
val m: M = { "k": { "kind": "q", "w": 1 } }
val es = m.entries()
val e = es[0]
set(e[1], 4)
print(es)
print(m)
m.entries(([k, v]) => set(v, 5))
print(m)
m.values().for(v => set(v, 6))
print(m)
m.entries().for(x => set(x[1], 7))
print(m)
"##;
    let want = [
        r#"{"kind": "q", "w": 2}"#,
        r#"["a", {"kind": "q", "w": 3}]"#,
        r#"[["k", {"kind": "q", "w": 4}]]"#,
        r#"{"k": {"kind": "q", "w": 4}}"#,
        r#"{"k": {"kind": "q", "w": 5}}"#,
        r#"{"k": {"kind": "q", "w": 6}}"#,
        r#"{"k": {"kind": "q", "w": 7}}"#,
    ];
    if let Some(out) = run_asan_case(src, false, false) {
        assert_eq!(out, want);
    }
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

// #1214: a merge of nothing but `null` literals is the null pointer, whatever union it is typed as.
#[test]
fn test_a_merge_of_only_null_constants_compiles() {
    let src = r##"import { print } from "std/io"
import { length, push } from "std/array"
import { for, range } from "std/iter"
type W = { "x": Int32 }
type C = { "kind": "c", "r": Int32 }
type Q = { "kind": "q", "w": Int32 }
type N = { "v": Int32, "next": N | Null }
val show = (w: W | Null): Null => print(w)
val zz = (p: W | Null): Null =>
  val flag = length([1, 2, 3]) > 2
  val v0: W | Null = null
  val v1: W | Null = if flag then v0 else v0
  var t2: W | Null = v1
  val v2: W | Null = t2
  print(v2)
  val m: W | Null = match flag
    is Boolean => v0
    else => v0
  print(m)
  show(m)
  val nest: W | Null = if flag then (if flag then v0 else v0) else v1
  print(nest)
  t2 = p
  print(t2)
  val l: (W | Null)[] = []
  l.push(if flag then v0 else v0)
  print(l)
  val s0: C | Q | Null = null
  val s1: C | Q | Null = if flag then s0 else s0
  var s2: C | Q | Null = s1
  print(s2)
  if flag then s2 = { "kind": "q", "w": 1 }
  print(s2)
  val n0: N | Null = null
  val n1: N | Null = if flag then n0 else n0
  print(n1)
  val j: AnyVal = if flag then v0 else v0
  print(j)
  val r: { "g": W | Null } = { "g": if flag then v0 else v0 }
  print(r)
  if v1 != null then print(v1["x"]) else print("none")
  range(0, 3).for(i =>
    var a: W | Null = if i > 1 then v0 else v0
    print(a)
    a = { "x": i }
    print(a)
  )
  val back = (): W | Null => if flag then v0 else v0
  print(back())
zz({ "x": 5 })
"##;
    let want = [
        r#"null"#,
        r#"null"#,
        r#"null"#,
        r#"null"#,
        r#"{"x": 5}"#,
        r#"[null]"#,
        r#"null"#,
        r#"{"kind": "q", "w": 1}"#,
        r#"null"#,
        r#"null"#,
        r#"{"g": null}"#,
        r#"none"#,
        r#"null"#,
        r#"{"x": 0}"#,
        r#"null"#,
        r#"{"x": 1}"#,
        r#"null"#,
        r#"{"x": 2}"#,
        r#"null"#,
    ];
    if let Some(out) = run_asan_case(src, false, false) {
        assert_eq!(out, want);
    }
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

// #1217
#[test]
fn test_a_tuple_slot_of_a_union_holds_a_literal_as_the_union() {
    let src = r##"import { print } from "std/io"
type C = { "kind": "c", "r": Int32 }
type Q = { "kind": "q", "w": Int32 }
type E = C | Q
type T = [E, Int32]
type H = { "t": T }
val set = (e: E | Null, n: Int32): Null =>
  if e is Q then e["w"] = n
val id = <X>(x: X): X => x
val mk = (): T => [{ "kind": "q", "w": 1 }, 1]
val direct: [E, Int32] = [{ "kind": "q", "w": 1 }, 1]
set(direct[0], 2)
print(direct)
val returned = mk()
set(returned[0], 3)
print(returned)
val h: H = { "t": [{ "kind": "q", "w": 1 }, 1] }
set(h["t"][0], 4)
print(h)
val l: T[] = [[{ "kind": "q", "w": 1 }, 1]]
set(l[0][0], 5)
print(l)
val m: { String: T } = { "k": [{ "kind": "q", "w": 1 }, 1] }
val got = m["k"]
if got != null then set(got[0], 6)
print(m)
val n: [E | Null, Int32] = [{ "kind": "q", "w": 1 }, 1]
set(n[0], 7)
print(n)
val g: T = id([{ "kind": "q", "w": 1 }, 1])
set(g[0], 8)
print(g)
"##;
    let want = [
        r#"[{"kind": "q", "w": 2}, 1]"#,
        r#"[{"kind": "q", "w": 3}, 1]"#,
        r#"{"t": [{"kind": "q", "w": 4}, 1]}"#,
        r#"[[{"kind": "q", "w": 5}, 1]]"#,
        r#"{"k": [{"kind": "q", "w": 6}, 1]}"#,
        r#"[{"kind": "q", "w": 7}, 1]"#,
        r#"[{"kind": "q", "w": 8}, 1]"#,
    ];
    if let Some(out) = run_asan_case(src, false, false) {
        assert_eq!(out, want);
    }
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

// #1219
#[test]
fn test_set_and_push_on_a_nested_list_of_a_union_store_the_union() {
    let src = r##"import { print } from "std/io"
import { set, push } from "std/array"
type C = { "kind": "c", "r": Int32 }
type Q = { "kind": "q", "w": Int32 }
type E = C | Q
type N = { "kind": "leaf", "w": Int32 } | { "kind": "node", "kids": N[] }
type H = { "list": E[], "deep": E[][] }
val setS = (v: E): Null =>
  match v
    is C => v["r"] = 9
    is Q => v["w"] = 9
val bump = (v: N): Null =>
  if v["kind"] == "leaf" then v["w"] = 9
val q = (n: Int32): E => { "kind": "q", "w": n }
val run = (): Null =>
  val xs: E[] = [q(1)]
  val g: E[][] = [xs]
  set(g[0], 0, { "kind": "q", "w": 2 })
  setS(xs[0])
  print("set literal ${xs}")
  val new: E = q(3)
  set(g[0], 0, new)
  setS(g[0][0])
  print("set declared ${xs} ${new}")
  push(g[0], { "kind": "q", "w": 4 })
  setS(g[0][1])
  print("push ${xs}")
  val h: H = { "list": [q(1)], "deep": [[q(1)]] }
  val l = h["list"]
  set(h["list"], 0, { "kind": "q", "w": 5 })
  setS(l[0])
  print("field set ${l}")
  push(h["deep"][0], q(6))
  setS(h["deep"][0][1])
  print("deep push ${h["deep"]}")
  val m: { String: E[] } = { "k": [q(1)] }
  val ml = m["k"]
  if ml != null then
    push(ml, q(7))
    setS(ml[1])
  print("map ${m}")
  val ks: N[] = [{ "kind": "leaf", "w": 1 }]
  val kk: N[][] = [ks]
  push(kk[0], { "kind": "leaf", "w": 2 })
  bump(kk[0][1])
  print("recursive ${ks}")

run()
"##;
    let want = [
        r#"set literal [{"kind": "q", "w": 9}]"#,
        r#"set declared [{"kind": "q", "w": 9}] {"kind": "q", "w": 9}"#,
        r#"push [{"kind": "q", "w": 9}, {"kind": "q", "w": 9}]"#,
        r#"field set [{"kind": "q", "w": 9}]"#,
        r#"deep push [[{"kind": "q", "w": 1}, {"kind": "q", "w": 9}]]"#,
        r#"map {"k": [{"kind": "q", "w": 1}, {"kind": "q", "w": 9}]}"#,
        r#"recursive [{"kind": "leaf", "w": 1}, {"kind": "leaf", "w": 9}]"#,
    ];
    if let Some(out) = run_asan_case(src, false, false) {
        assert_eq!(out, want);
    }
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

// #1227: a variant's recursive field is at the offset that variant's own layout gives it.
#[test]
fn test_a_recursive_field_at_a_different_offset_in_each_variant_is_kept() {
    let src = include_str!("../fixtures/sum_child_offsets.lin");
    let want: Vec<String> = include_str!("../fixtures/sum_child_offsets.out").lines().map(String::from).collect();
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_fields_shared_by_union_members_are_read_at_each_members_offset() {
    let src = include_str!("../fixtures/union_shared_fields.lin");
    let want: Vec<String> = include_str!("../fixtures/union_shared_fields.out").lines().map(String::from).collect();
    assert_eq!(run(src), want);
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

// #1231: a tag is not a field of the packed variant, so reading it takes it from the node's tag.
#[test]
fn test_the_tag_of_a_narrowed_tagged_union_reads_as_its_literal() {
    let src = include_str!("../fixtures/sum_tag_reads.lin");
    let want: Vec<String> = include_str!("../fixtures/sum_tag_reads.out").lines().map(String::from).collect();
    // Under the ASan leg `run` would build the ASan binary a second time.
    if std::env::var_os("LIN_SANITIZE").is_none() {
        assert_eq!(run(src), want);
    }
    if let Some(out) = run_asan_case(src, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_a_tag_is_read_through_patterns_computed_keys_and_narrowing() {
    for (src, want) in [(TAG_THROUGH_PATTERNS, &[r#"pat a a"#, r#"key a"#, r#"narrowed a 1"#, r#"two a"#, r#"a"#, r#"pat b b"#, r#"other b b"#, r#"two b"#, r#"b"#, r#"pat c c"#, r#"other c c"#, r#"c"#, r#"["a", "b", "c"]"#] as &[&str]), (INTEGER_TAGS, &[r#"true false 1"#, r#"1"#, r#"[1]"#, r#"took 1"#, r#"true false 2"#, r#"2"#, r#"[2]"#, r#"took 2"#, r#"true false 3"#, r#"3"#, r#"[3]"#, r#"took 3"#])] {
        assert_eq!(run(src), want);
        if let Some(out) = run_asan_case(src, true, true) {
            assert_eq!(out, want);
        }
    }
}

const TAG_THROUGH_PATTERNS: &str = r##"import { print } from "std/io"
import { map, for } from "std/iter"
type MA = { "t": "a", "n": Int32 }
type MB = { "t": "b", "s": String }
type MC = { "t": "c", "f": Float64 }
type T = MA | MB | MC
val tagOf = (v: T): String => v["t"]
val f = (v: T): Null =>
  match v
    has { "t": t } => print("pat ${t} ${tagOf(v)}")
    else => print("none")
  val key = "t"
  match v
    is MA => print("key ${v[key]}")
    else => print("other ${v["t"]} ${v[key]}")
  if v["t"] == "a" then
    print("narrowed ${v["t"]} ${v["n"]}")
  if v is MA || v is MB then
    print("two ${v["t"]}")
  val { "t": d } = v
  print(d)
  return null
val all: T[] = [{ "t": "a", "n": 1 }, { "t": "b", "s": "x" }, { "t": "c", "f": 1.5 }]
all.for(x => f(x))
print(all.map((x: T) => x["t"]))
"##;

const INTEGER_TAGS: &str = r##"import { print } from "std/io"
import { toString } from "std/string"
import { toJson } from "std/json"
type A = { "t": 1, "n": Int32 }
type B = { "t": 2, "s": String }
type C = { "t": 3, "f": Float64 }
type T = A | B | C
val takes = (i: Int32): String => "took ${i}"
val f = (v: T): Null =>
  match v
    is A =>
      print("${v["t"] == 1} ${v["t"] != 1} ${v["t"]}")
      print(toJson(v["t"]))
      print(toString([v["t"]]))
      print(takes(v["t"]))
    is B =>
      print("${v["t"] == 2} ${v["t"] != 2} ${v["t"]}")
      print(toJson(v["t"]))
      print(toString([v["t"]]))
      print(takes(v["t"]))
    is C =>
      print("${v["t"] == 3} ${v["t"] != 3} ${v["t"]}")
      print(toJson(v["t"]))
      print(toString([v["t"]]))
      print(takes(v["t"]))
  return null
f({ "t": 1, "n": 1 })
f({ "t": 2, "s": "x" })
f({ "t": 3, "f": 1.5 })
"##;

// #1230: a tag says which member a value is, not whether the fields a narrower type asks for hold.
const NARROWER_IS: &str = r#"
import { print } from "std/io"
type P1 = { "t": "p", "k": Q | Null }
type P2 = { "t": "q", "z": Int32 }
type Q = P1 | P2
type W = { "t": "p", "k": Null }
type W2 = { "t": "p", "k": { "t": "q", "z": Int32 } | Null }
type Same = { "t": "p", "k": Q | Null }
type Wider = { "t": "p" }
val deep: Q = { "t": "p", "k": { "t": "p", "k": { "t": "q", "z": 1 } } }
val shallow: Q = { "t": "p", "k": { "t": "q", "z": 2 } }
val leaf: Q = { "t": "p", "k": null }
val show = (q: Q): Null =>
  print("${q is W} ${q is W2} ${q is Same} ${q is Wider} ${q is P2}")
  if q is W2 then
    val k = q["k"]
    if k != null then print("z ${k["z"]}")
  else
    print("not W2 ${q}")
  match q
    is W => print("W")
    is W2 => print("W2")
    else => print("else ${q}")
  return null
show(deep)
show(shallow)
show(leaf)
"#;

#[test]
fn test_is_with_narrower_fields_tests_more_than_the_tag() {
    let deep = r#"{"t": "p", "k": {"t": "p", "k": {"t": "q", "z": 1}}}"#;
    let want = [
        "false false true true false".to_string(),
        format!("not W2 {deep}"),
        format!("else {deep}"),
        "false true true true false".to_string(),
        "z 2".to_string(),
        "W2".to_string(),
        "true true true true false".to_string(),
        "W".to_string(),
    ];
    assert_eq!(run(NARROWER_IS), want);
    if let Some(out) = run_asan_case(NARROWER_IS, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_a_narrower_type_does_not_cover_its_member() {
    let (ok, out) = check_source(
        r#"
type P1 = { "t": "p", "k": Int32 | Null }
type P2 = { "t": "q", "z": Int32 }
type Q = P1 | P2
type W = { "t": "p", "k": Null }
val f = (q: Q): Int32 =>
  match q
    is W => return 1
    is P2 => return 2
"#,
    );
    assert!(!ok && out.contains("non-exhaustive"), "{out}");
}

#[test]
fn test_a_tag_is_passed_where_its_literal_type_is_wanted() {
    let want = [r#"one a true"#, r#"some a false"#, r#"all A"#, r#"wide a"#, r#"all A"#, r#"wide a"#, r#"a ["a"]"#, r#"some b true"#, r#"all B"#, r#"all B"#, r#"wide b"#, r#"b ["b"]"#, r#"all C"#, r#"all C"#, r#"wide c"#, r#"c ["c"]"#];
    assert_eq!(run(TAG_AS_LITERAL), want);
    if let Some(out) = run_asan_case(TAG_AS_LITERAL, true, true) {
        assert_eq!(out, want);
    }
}

const TAG_AS_LITERAL: &str = r##"import { print } from "std/io"
import { toString } from "std/string"
type MA = { "t": "a", "n": Int32 }
type MB = { "t": "b", "s": String }
type MC = { "t": "c", "f": Float64 }
type T = MA | MB | MC
val one = (t: "a"): String => "one ${t} ${t == "a"}"
val some = (t: "a" | "b"): String => "some ${t} ${t == "b"}"
val all = (t: "a" | "b" | "c"): String =>
  match t
    is "a" => return "all A"
    is "b" => return "all B"
    else => return "all C"
val wide = (s: String | Int32): String => "wide ${s}"
val f = (v: T): Null =>
  match v
    is MA =>
      print(one(v["t"]))
      print(some(v["t"]))
      print(all(v["t"]))
      print(wide(v["t"]))
    is MB =>
      print(some(v["t"]))
      print(all(v["t"]))
    else => print(all(v["t"]))
  print(all(v["t"]))
  print(wide(v["t"]))
  val kept: "a" | "b" | "c" = v["t"]
  print("${kept} ${toString([kept])}")
  return null
f({ "t": "a", "n": 1 })
f({ "t": "b", "s": "x" })
f({ "t": "c", "f": 1.5 })
"##;

const NARROWER_LITERALS: &str = r#"
import { print } from "std/io"
type Op = "+" | "-" | "*"
type Code = 0 | 1 | 2
type Num = { "kind": "num", "value": Int32 }
type Bin = { "kind": "bin", "op": Op, "code": Code, "left": Ast, "right": Ast }
type Ast = Num | Bin
type Plus = { "kind": "bin", "op": "+" | "-", "code": Code, "left": Ast, "right": Ast }
type Low = { "kind": "bin", "op": Op, "code": 0 | 1, "left": Ast, "right": Ast }
val n: Ast = { "kind": "num", "value": 1 }
val times: Ast = { "kind": "bin", "op": "*", "code": 2, "left": n, "right": n }
val plus: Ast = { "kind": "bin", "op": "+", "code": 1, "left": n, "right": n }
val test = (a: Ast): String => "${a is Plus} ${a is Low} ${a is Bin}"
val arm = (a: Ast): String =>
  match a
    is Plus => return "plus"
    is Low => return "low"
    is Bin => return "bin"
    else => return "num"
print(test(times))
print(test(plus))
print(test(n))
print("${arm(times)} ${arm(plus)} ${arm(n)}")
"#;

#[test]
fn test_is_with_narrower_literal_unions_tests_the_values() {
    let want = ["false false true", "true true true", "false false false", "bin plus num"];
    assert_eq!(run(NARROWER_LITERALS), want);
    if let Some(out) = run_asan_case(NARROWER_LITERALS, true, true) {
        assert_eq!(out, want);
    }
}

#[test]
fn test_is_member_of_a_sum_with_literal_union_fields_reads_the_tag_only() {
    let ir = build_ir(
        r#"
import { print } from "std/io"
type Op = "+" | "-"
type Code = 0 | 1
type Num = { "kind": "num", "value": Int32 }
type Bin = { "kind": "bin", "op": Op, "code": Code, "left": Ast, "right": Ast }
type Ast = Num | Bin
val eval = (a: Ast): Int32 =>
  match a
    is Num => return a["value"]
    is Bin => return eval(a["left"]) + eval(a["right"])
val n: Ast = { "kind": "num", "value": 1 }
print("${eval({ "kind": "bin", "op": "+", "code": 0, "left": n, "right": n })} ${n is Bin}")
"#,
    );
    assert!(!ir.contains("call i8 @lin_matches_schema"), "a member test walked the schema");
}

const NULLABLE_POINTER_TESTS: &str = r##"import { print } from "std/io"
import { range, for, map, reduce, filter, while } from "std/iter"
import { length } from "std/array"
type R = { "n": Int32 }
type N = { "v": Int32, "next": N | Null }
type A = { "type": "a", "x": Int32 }
type B = { "type": "b", "y": Int32 }
type S = A | B

val rs: (R | Null)[] = range(0, 9).map((i: Int32): R | Null => if i % 3 == 0 then null else { "n": i })
val ss: (S | Null)[] = range(0, 9).map((i: Int32): S | Null =>
  if i % 3 == 0 then null else if i % 3 == 1 then { "type": "a", "x": i } else { "type": "b", "y": i })
val getR = (i: Int32): R | Null => rs[i]
val getS = (i: Int32): S | Null => ss[i]
val chain = (n: Int32): N | Null => if n == 0 then null else { "v": n, "next": chain(n - 1) }

val kindM = (v: S | Null): Int32 =>
  return match v
    is S => 1
    is Null => 100
    else => 10000
val kindN = (v: S | Null): Int32 =>
  return match v
    is Null => 100
    is S => 1
    else => 10000
val kindR = (v: R | Null): Int32 =>
  return match v
    is R => v["n"]
    else => 100
val val1 = (v: S | Null): Int32 =>
  return match v
    is A => v["x"]
    is B => v["y"] * 10
    else => 1000

var a = 0
var b = 0
var c = 0
var d = 0
var e = 0
var f = 0
range(0, 9).for((i: Int32) =>
  val r = getR(i)
  val s = getS(i)
  if r is Null then a = a + 1 else a = a + 100
  if !(s is Null) then b = b + 1 else b = b + 100
  if r is R && r["n"] > 4 then c = c + r["n"] else c = c + 0
  if s is S then d = d + val1(s) else d = d + 5000
  if !(s is Null) && !(r is Null) then e = e + r["n"] + val1(s) else e = e + 0
  f = f + kindM(s) * 1 + kindN(s) * 1 + kindR(r))
print("${a} ${b} ${c} ${d} ${e} ${f}")

var cur = chain(5)
var total = 0
range(0, 100).while((i: Int32) =>
  if cur is Null then
    return false
  total = total * 10 + cur["v"]
  cur = cur["next"]
  return true)
print("${total}")

var cur2 = getS(1)
var k = 1
var seen = 0
range(0, 100).while((i: Int32) =>
  if cur2 is Null then
    return false
  seen = seen * 100 + val1(cur2)
  k = k + 1
  cur2 = getS(k)
  return true)
print("${seen} ${k}")
print("${ss.filter(x => x is S).length()} ${ss.filter(x => x is Null).length()} ${rs.filter(x => x is R).length()} ${chain(3) is N} ${chain(0) is N}")
"##;

/// A type test on a nullable record or sum held as a pointer answers as the boxed test did.
#[test]
fn test_type_tests_on_nullable_pointers() {
    if let Some(out) = run_asan_case_full(NULLABLE_POINTER_TESTS, None, true, true, true) {
        assert_eq!(out, ["603 306 20 15162 189 939", "54321", "120 3", "6 3 6 true false"]);
    }
}

#[test]
fn test_type_tests_on_nullable_pointers_do_not_box() {
    let ir = build_ir(
        r#"import { print } from "std/io"
type A = { "type": "a", "x": Int32 }
type B = { "type": "b", "y": Int32 }
type S = A | B
type R = { "n": Int32 }
val sum_null = (v: S | Null): Boolean => v is Null
val sum_whole = (v: S | Null): Boolean => v is S
val sum_arms = (v: S | Null): Int32 =>
  return match v
    is S => 1
    else => 2
val record_whole = (v: R | Null): Boolean => v is R
val record_null = (v: R | Null): Boolean => !(v is Null)
val variant = (v: S | Null): Boolean => v is B
print("${sum_null(null)} ${sum_whole(null)} ${sum_arms(null)} ${record_whole(null)} ${record_null(null)} ${variant(null)}")
"#,
    );
    for name in ["sum_null", "sum_whole", "sum_arms", "record_whole", "record_null", "variant"] {
        let body = ir_function(&ir, name);
        assert!(!body.contains("lin_box") && !body.contains("lin_summat"), "{name} boxes its operand:\n{body}");
    }
}

/// `is` one variant of a sum that may be null reads the tag off the node.
#[test]
fn test_variant_test_on_a_nullable_sum() {
    let src = r##"import { print } from "std/io"
import { range, for } from "std/iter"
type A = { "type": "a", "x": Int32 }
type B = { "type": "b", "s": String }
type S = A | B
val make = (i: Int32): S | Null =>
  if i % 3 == 0 then null
  else if i % 3 == 1 then { "type": "a", "x": i }
  else { "type": "b", "s": "s${i}" }
val read = (v: S | Null): String =>
  if v is A && v["x"] > 0 then
    return "x${v["x"]}"
  if !(v is B) then
    return "-"
  return "b"
range(0, 6).for(i =>
  val v = make(i)
  print("${v is A} ${v is B} ${v is Null} ${read(v)}"))
"##;
    if let Some(out) = run_asan_case_full(src, None, true, true, true) {
        assert_eq!(out, [
            "false false true -",
            "true false false x1",
            "false true false b",
            "false false true -",
            "true false false x4",
            "false true false b",
        ]);
    }
}

#[test]
fn test_a_failed_narrower_test_keeps_the_member() {
    let types = r#"
import { while } from "std/iter"
type Opt = { "t": "o", "s": String | Null }
type OptN = { "t": "o", "s": String }
type Z = { "t": "z", "n": Int32 }
type Y = { "t": "y", "n": Int32 }
type V = Opt | Z
val isZ = (z: Z): Boolean => true
"#;
    let bodies = [
        "val f = (v: V): Int32 =>\n  if v is OptN then\n    return 1\n  else\n    val z: Z = v\n    return z[\"n\"]\n",
        "val f = (v: V): Int32 =>\n  if !(v is OptN) then\n    val z: Z = v\n    return z[\"n\"]\n  return 1\n",
        "val f = (v: V): Int32 =>\n  if v is OptN then\n    return 1\n  val z: Z = v\n  return z[\"n\"]\n",
        "val f = (v: V): Boolean => v is OptN || isZ(v)\n",
        "val f = (v: V): Int32 =>\n  match v\n    is OptN => return 1\n    else =>\n      val z: Z = v\n      return z[\"n\"]\n",
        "val f = (v: V): Null =>\n  while(() =>\n    if v is OptN then\n      return false\n    val z: Z = v\n    return false\n  )\n",
        "val f = (v: Opt | Z | Y): Int32 =>\n  if v is OptN then\n    return 1\n  val z: Z | Y = v\n  return z[\"n\"]\n",
    ];
    for body in bodies {
        let (ok, out) = check_source(&format!("{types}{body}"));
        let refused = out.contains("Expected type Z") || out.contains("expected Z");
        assert!(!ok && refused, "the member was dropped:\n{body}\n{out}");
    }
}

#[test]
fn test_a_failed_exact_member_test_drops_the_member() {
    let (ok, out) = check_source(
        r#"
type Opt = { "t": "o", "s": String | Null }
type Z = { "t": "z", "n": Int32 }
type V = Opt | Z
val f = (v: V): Int32 =>
  if v is Opt then
    return 1
  val z: Z = v
  return z["n"]
"#,
    );
    assert!(ok, "{out}");
}

const NARROWED_PARTS: &str = r##"
import { print } from "std/io"
import { length, push } from "std/array"
type Opt = { "t": "o", "in": { "in": { "q": Float64 | Null } }, "l": (Int32 | String)[], "m": { String: Int32 | String }, "tu": [String | Int32, Int32], "n": Int32 | String }
type Nar = { "t": "o", "in": { "in": { "q": Float64 } }, "l": Int32[], "m": { String: Int32 }, "tu": [String, Int32], "n": Int32 }
type Z = { "t": "z" }
val mk = (): Opt => { "t": "o", "in": { "in": { "q": 2.5 } }, "l": [1, 2], "m": { "a": 3 }, "tu": ["s", 4], "n": 7 }
val show = (n: Nar): String => "${n}"
val k = (v: Opt | Z): String =>
  match v
    is Nar =>
      val f = () => v["in"]["in"]["q"]
      return "${v["in"]["in"]["q"] + 1.0} ${v["l"][1] + 1} ${v["m"]["a"]} ${v["tu"][0].length()} ${v["n"] + 1} ${f()} ${show(v)}"
    else => return "no"
print(k(mk()))
print(k({ "t": "z" }))
"##;

const NARROWED_RECURSIVE: &str = r##"
import { print } from "std/io"
import { length, push } from "std/array"
type Opt = { "t": "o", "in": { "in": { "q": Float64 | Null } }, "l": (Int32 | String)[], "m": { String: Int32 | String }, "tu": [String | Int32, Int32], "n": Int32 | String }
type Nar = { "t": "o", "in": { "in": { "q": Float64 } }, "l": Int32[], "m": { String: Int32 }, "tu": [String, Int32], "n": Int32 }
type Z = { "t": "z" }
val mk = (): Opt => { "t": "o", "in": { "in": { "q": 2.5 } }, "l": [1, 2], "m": { "a": 3 }, "tu": ["s", 4], "n": 7 }
type Node = { "t": "n", "v": Int32 | String, "next": Node | Null }
type IntNode = { "t": "n", "v": Int32, "next": IntNode | Null }
val r = (x: Node | Z): Int32 =>
  match x
    is IntNode =>
      var sum = x["v"]
      var cur = x["next"]
      if cur != null then sum = sum + cur["v"]
      return sum
    else => return -1
print(r({ "t": "n", "v": 1, "next": { "t": "n", "v": 2, "next": null } }))
print(r({ "t": "n", "v": 1, "next": { "t": "n", "v": "x", "next": null } }))
"##;

const NARROWED_GUARD: &str = r##"
import { print } from "std/io"
import { length, push } from "std/array"
type Opt = { "t": "o", "in": { "in": { "q": Float64 | Null } }, "l": (Int32 | String)[], "m": { String: Int32 | String }, "tu": [String | Int32, Int32], "n": Int32 | String }
type Nar = { "t": "o", "in": { "in": { "q": Float64 } }, "l": Int32[], "m": { String: Int32 }, "tu": [String, Int32], "n": Int32 }
type Z = { "t": "z" }
val mk = (): Opt => { "t": "o", "in": { "in": { "q": 2.5 } }, "l": [1, 2], "m": { "a": 3 }, "tu": ["s", 4], "n": 7 }
val g = (start: Opt | Z): String =>
  var v: Opt | Z = start
  match v
    is Nar when v["in"]["in"]["q"] > 1.0 =>
      val q = v["in"]["in"]["q"]
      v = { "t": "z" }
      return "guard ${q} ${v}"
    else => return "no"
print(g(mk()))
"##;

const NARROWED_UNTAGGED: &str = r##"
import { print } from "std/io"
import { length, push } from "std/array"
type Opt = { "t": "o", "in": { "in": { "q": Float64 | Null } }, "l": (Int32 | String)[], "m": { String: Int32 | String }, "tu": [String | Int32, Int32], "n": Int32 | String }
type Nar = { "t": "o", "in": { "in": { "q": Float64 } }, "l": Int32[], "m": { String: Int32 }, "tu": [String, Int32], "n": Int32 }
type Z = { "t": "z" }
val mk = (): Opt => { "t": "o", "in": { "in": { "q": 2.5 } }, "l": [1, 2], "m": { "a": 3 }, "tu": ["s", 4], "n": 7 }
type P = { "p": { "q": Int32 | String } }
type PN = { "p": { "q": Int32 } }
val b = (v: P | Int32): Int32 =>
  match v
    is PN => return v["p"]["q"] + 1
    else => return 0
val pp: P = { "p": { "q": 41 } }
print(b(pp))
print(b(3))
"##;

const NARROWED_CAPTURE: &str = r##"
import { print } from "std/io"
type Opt = { "t": "o", "n": Int32 | String }
type Nar = { "t": "o", "n": Int32 }
type Z = { "t": "z" }
val k = (v: Opt | Z): String =>
  match v
    is Nar =>
      val f = () => v["n"]
      return "x ${f()}"
    else => return "no"
print(k({ "t": "o", "n": 7 }))
"##;

const NARROWED_WIDER: &str = r##"
import { print } from "std/io"
import { toString } from "std/string"
import { length } from "std/array"
type F = { "f": Int32 }
type Q = { "t": "q", "f": F | Null }
type P = { "t": "p" }
type W = { "t": "q", "f": F | Null | String }
val v: P | Q = { "t": "q", "f": { "f": 10 } }
match v
  is W => print(toString(v["f"]))
  else => print("p")
"##;

#[test]
fn test_a_narrowed_union_member_is_read_at_the_tested_type() {
    let shown = r#"3.5 3 3 1 8 2.5 {"t": "o", "in": {"in": {"q": 2.5}}, "l": [1, 2], "m": {"a": 3}, "tu": ["s", 4], "n": 7}"#;
    let cases: [(&str, &[&str]); 6] = [
        (NARROWED_PARTS, &[shown, "no"]),
        (NARROWED_RECURSIVE, &["3", "-1"]),
        (NARROWED_GUARD, &[r#"guard 2.5 {"t": "z"}"#]),
        (NARROWED_UNTAGGED, &["42", "0"]),
        (NARROWED_CAPTURE, &["x 7"]),
        (NARROWED_WIDER, &[r#"{"f": 10}"#]),
    ];
    for (source, want) in cases {
        let want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
        assert_eq!(run(source), want, "{source}");
        if let Some(out) = run_asan_case(source, true, true) {
            assert_eq!(out, want, "{source}");
        }
    }
}

const NARROWED_WRITES: &str = r#"
import { print } from "std/io"
type Wide = { "t": "a", "x": Int32 | String, "in": { "q": Int32 | String } }
type Narrow = { "t": "a", "x": Int32, "in": { "q": Int32 } }
type B = { "t": "b", "y": String }
type U = Wide | B
val w: Wide = { "t": "a", "x": 1, "in": { "q": 2 } }
val u: U = w
"#;

#[test]
fn test_a_nested_write_to_a_narrowed_copy_is_refused_or_faults() {
    let write = "u[\"in\"][\"q\"] = 7";
    let (ok, out) = check_source(&format!("{NARROWED_WRITES}match u\n  is Narrow =>\n    {write}\n  else => print(\"no\")\n"));
    assert!(!ok && out.contains("cannot write to a nested place of a tagged-union value"), "{out}");
    let through_a_name = format!("{NARROWED_WRITES}match u\n  is Narrow =>\n    val i = u[\"in\"]\n    i[\"q\"] = 7\n  else => print(\"no\")\n");
    let out = run_failing_binary(&through_a_name);
    assert!(out.contains("copied"), "{out}");
}

const NARROWED_DIRECT_WRITES: &str = r##"
import { print } from "std/io"
import { length, push } from "std/array"
import { for, range } from "std/iter"
type Wide = { "t": "a", "n": Int32 | String, "s": String, "l": (Int32 | String)[], "r": { "q": Int32 | Float64 }, "z": Int32 | Null, "d": Int32[][] }
type Narrow = { "t": "a", "n": Int32, "s": String, "l": Int32[], "r": { "q": Float64 }, "z": Int32, "d": Int32[][] }
type B = { "t": "b" }
type U = Wide | B
val u: U = { "t": "a", "n": 1, "s": "x", "l": [1], "r": { "q": 1.5 }, "z": 1, "d": [] }
val d: Int32[][] = [[3]]
val bump = (): Null =>
  if u is Wide then u["n"] = 100
  return null
val arm = (): Null =>
  match u
    is Narrow when u["n"] > 0 =>
      u["n"] = 5
      print("${u["n"] + 1} ${u}")
      u["s"] = "new"
      u["l"] = [7, 8]
      print("${u["l"][1] + 1} ${u["s"]}")
      u["r"] = { "q": 9.5 }
      u["d"] = d
      u["z"] = 4
      push(d, [5])
      print("${u["r"]["q"]} ${u["d"]} ${u["z"] + 1}")
      range(0, 3).for(i => u["n"] = u["n"] + i)
      bump()
      print("${u["n"]}")
      u["n"] = 2
      bump()
      u["z"] = u["n"]
      print("${u["n"]} ${u["z"]}")
    else => print("no")
  return null
arm()
print(u)
var v: U = { "t": "a", "n": 1, "s": "x", "l": [1], "r": { "q": 1.5 }, "z": 1, "d": [] }
match v
  is Narrow =>
    v["n"] = 3
    print("${v["n"] + 1}")
  else => print("no")
print(v)
type M = { String: Int32 | String }
type Ms = { String: Int32 }
type Is = Int32[]
type L = (Int32 | String)[]
type Z = { "t": "z" }
val list = (x: L | Z): Null =>
  match x
    is Is =>
      x[0] = 100
      print("${x} ${x[0] + 1}")
    else => print("no")
  return null
val l: L = [1, 2]
list(l)
print(l)
val map = (x: M | Int32): Null =>
  match x
    is Ms =>
      x["x"] = 100
      print("${x}")
    else => print("no")
  return null
val m: M = { "y": 1 }
map(m)
print(m)
"##;

const NARROWED_DIRECT_WRITES_OUTPUT: &str = r##"6 {"t": "a", "n": 5, "s": "x", "l": [1], "r": {"q": 1.5}, "z": 1, "d": []}
9 new
9.5 [[3], [5]] 5
100
100 100
{"t": "a", "n": 100, "s": "new", "l": [7, 8], "r": {"q": 9.5}, "z": 100, "d": [[3], [5]]}
4
{"t": "a", "n": 3, "s": "x", "l": [1], "r": {"q": 1.5}, "z": 1, "d": []}
[100, 2] 101
[100, 2]
{"y": 1, "x": 100}
{"y": 1, "x": 100}
"##;

#[test]
fn test_a_direct_write_to_a_narrowed_copy_reaches_the_value() {
    assert_eq!(run(NARROWED_DIRECT_WRITES).join("\n"), NARROWED_DIRECT_WRITES_OUTPUT.trim_end());
}

#[test]
fn test_a_wider_value_written_to_a_narrowed_copy_is_refused() {
    let (ok, out) = check_source(
        r#"
type G = { "f": Int32 }
type Wide = { "t": "a", "g": G }
type Test = { "t": "a", "g": G | Null }
type B = { "t": "b" }
val f = (u: Wide | B): Null =>
  match u
    is Test => u["g"] = null
    else => null
"#,
    );
    assert!(!ok && out.contains("holds") && out.contains("there"), "{out}");
}

#[test]
fn test_an_annotation_of_the_narrowed_type_does_not_ask_for_a_copy() {
    let prelude = "type P = { \"t\": \"p\" }\ntype Q = { \"t\": \"q\", \"z\": Int32 }\n";
    for body in [
        "  match v\n    is Q =>\n      val w: Q = v\n      w[\"z\"] = 2\n    else => null\n",
        "  if v is Q then\n    val w: Q = v\n    w[\"z\"] = 2\n",
    ] {
        let (ok, out) = check_source(&format!("{prelude}val f = (v: P | Q): Null =>\n{body}  return null\n"));
        assert!(!ok && out.contains("this writes to a copy"), "{out}");
    }
    let shared = format!(
        "import {{ print }} from \"std/io\"\n{prelude}val f = (v: Q | Int32): Null =>\n  match v\n    is Q =>\n      val w: Q = v\n      w[\"z\"] = 4\n    else => null\n  print(v)\n  return null\nf({{ \"t\": \"q\", \"z\": 1 }})\n"
    );
    assert_eq!(run(&shared).join("\n"), "{\"t\": \"q\", \"z\": 4}");
}

const JOINED_UNION_VALUES: &str = r##"import { print } from "std/io"
import { range, for, map, reduce, filter, while, find } from "std/iter"
import { length, push, at } from "std/array"
import { toString, join } from "std/string"
import { async, await } from "std/async"

val xs: String[] = range(0, 8).map(i => "s${i}")
val keep = (s: String | Null): String | Null => s
val show = (s: String | Null): String => if s == null then "-" else s

val carried = (n: Int32): String =>
  var cur: String | Null = null
  var out = ""
  range(0, n).for(i =>
    val prev = cur
    cur = if i % 3 == 0 then null else "c${i}"
    out = "${out}${show(prev)}>${show(cur)};")
  return "${out}${show(cur)}"

val carriedBefore = (n: Int32): String =>
  var cur: String | Null = null
  var out = ""
  range(0, n).for(i =>
    val next: String | Null = if i % 2 == 0 then "n${i}" else null
    out = "${out}${show(cur)},"
    cur = next)
  return out

val last = (n: Int32): String | Null =>
  var best: String | Null = null
  range(0, n).for(i =>
    best = if i % 2 == 0 then xs[i % 8] else best)
  return best

val kept = (n: Int32): String =>
  val into: (String | Null)[] = []
  val objs: { "s": String | Null }[] = []
  range(0, n).for(i =>
    val v: String | Null = if i % 2 == 0 then "k${i}" else null
    into.push(v)
    val w: String | Null = if i % 2 == 0 then "o${i}" else null
    objs.push({ "s": w })
  )
  return "${into.map(show).join("|")} ${objs.map(o => show(o["s"])).join("|")}"

val closures = (n: Int32): String =>
  val fs: (() => String)[] = []
  range(0, n).for(i =>
    val v: String | Null = if i % 2 == 0 then "f${i}" else null
    fs.push(() => show(v)))
  return fs.map(f => f()).join("|")

val scalars = (i: Int32): String =>
  val a: Int32 | String = if i % 2 == 0 then 0 - i else "x${i}"
  val b: Boolean | Null = if i % 3 == 0 then null else i % 3 == 1
  val c: Float64 | String = if i % 2 == 0 then 1.5 else "y"
  val d: Int64 | Null = if i % 2 == 0 then 9000000000 else null
  val e: Int32[] | Null = if i % 2 == 0 then [i, i] else null
  val f: { String: Int32 } | Null = if i % 2 == 0 then { "k": i } else null
  return "${a} ${b} ${c} ${d} ${e} ${f}"

val asyncs = (i: Int32): String =>
  val v: String | Null = if i % 2 == 0 then "a${i}" else null
  val p = async(() => "${show(v)}!")
  val got = await(p)
  return "${got}${show(v)}"

val chainq = (i: Int32): String =>
  val v: String | Null = if i % 2 == 0 then xs.at(i) else "odd"
  val w: String | Null = if i % 3 == 0 then v else null
  val z = w ?? v ?? "none"
  return "${z} ${show(keep(v))} ${show(w)}"

var held: String | Null = null
val hold = (s: String | Null): Null =>
  held = s
  return null
val stored = (n: Int32): String =>
  var out = ""
  range(0, n).for(i =>
    val v: String | Null = if i % 2 == 0 then "h${i}" else held
    hold(v)
    val w: String | Null = if i % 3 == 0 then "w${i}" else null
    out = "${out}${show(held)}/${show(w)};")
  return out
print(stored(7))
print(carried(7))
print(carriedBefore(6))
print(show(last(7)))
print(show(last(0)))
print(kept(5))
print(closures(5))
range(0, 4).for(i => print(scalars(i)))
range(0, 4).for(i => print(asyncs(i)))
range(0, 12).for(i => print(chainq(i)))
print(show(xs.find(s => s == "s5")))
print(show(xs.find(s => s == "zz")))
var t = 0
range(0, 100000).for(i =>
  t = (t + length(carried(5)) + length(carriedBefore(5)) + length(show(last(5)))) % 1000)
print("${t}")
"##;

/// Values boxed into a join are held on the stack only while nothing can read an earlier one from the
/// same slot: loop-carried, stored, captured, returned and async uses answer as heap boxes did.
#[test]
fn test_joined_union_values() {
    if let Some(out) = run_asan_case_full(JOINED_UNION_VALUES, None, true, true, true) {
        assert_eq!(out, [
            "h0/w0;h0/-;h2/-;h2/w3;h4/-;h4/-;h6/w6;",
            "->-;->c1;c1>c2;c2>-;->c4;c4>c5;c5>-;-",
            "-,n0,-,n2,-,n4,",
            "s6",
            "-",
            "k0|-|k2|-|k4 o0|-|o2|-|o4",
            "f0|-|f2|-|f4",
            "0 null 1.5 9000000000 [0, 0] {\"k\": 0}",
            "x1 true y null null null",
            "-2 false 1.5 9000000000 [2, 2] {\"k\": 2}",
            "x3 null y null null null",
            "a0!a0",
            "-!-",
            "a2!a2",
            "-!-",
            "s0 s0 s0",
            "odd odd -",
            "s2 s2 -",
            "odd odd odd",
            "s4 s4 -",
            "odd odd -",
            "s6 s6 s6",
            "odd odd -",
            "none - -",
            "odd odd odd",
            "none - -",
            "odd odd -",
            "s5",
            "-",
            "0",
        ]);
    }
}

#[test]
fn test_joined_union_value_read_in_place_does_not_allocate() {
    let ir = build_ir(
        r#"import { print } from "std/io"
import { length } from "std/array"
val f = (s: String, c: Boolean): Int32 =>
  val v: String | Null = if c then s else null
  return if v == null then 0 else length(v)
print("${f("ab", true)}")
"#,
    );
    let body = ir_function(&ir, "f");
    assert!(!body.contains("lin_box_str"), "the joined value is boxed on the heap:\n{body}");
}

#[test]
fn test_a_narrowed_read_of_a_field_the_other_variant_holds_as_another_type() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type P = { "t": "p", "g": String }
type Q = { "t": "q", "g": Int32 }
val f = (u: P | Q): Null =>
  if !(u is Q) then
    return null
  print("q")
  val g: Int32 = u["g"]
  print(toString(g))
  return null
val h = (u: P | Q): Null =>
  if !(u is P) then
    return null
  print("p")
  print(u["g"])
  return null
f({ "t": "q", "g": 7 })
f({ "t": "p", "g": "s" })
h({ "t": "q", "g": 7 })
h({ "t": "p", "g": "s" })
"#);
    assert_eq!(out, ["q", "7", "p", "s"]);
}

#[test]
fn test_a_narrowed_read_whose_type_no_other_variant_field_converts_to() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type S = { "t": "s", "f": Int32, "k": S[] }
type F = { "h": Boolean }
type Q = { "t": "q", "f": F }
val chained = (u: S | Q): Null =>
  if u is Q then
    val h: Boolean = u["f"]["h"]
    print(toString(h))
  return null
type P = { "t": "p", "g": F | Null }
type M = { "t": "m", "g": { String: Int32 } }
val mapped = (u: P | M): Null =>
  if u is M then
    val g: { String: Int32 } = u["g"]
    print(toString(g))
  return null
chained({ "t": "q", "f": { "h": true } })
chained({ "t": "s", "f": 1, "k": [] })
mapped({ "t": "m", "g": { "z": 1 } })
mapped({ "t": "p", "g": { "h": false } })
mapped({ "t": "p", "g": null })
"#);
    assert_eq!(out, ["true", "{\"z\": 1}"]);
}

#[test]
fn test_a_nested_read_after_narrowing_past_a_variant_with_another_record_in_the_field() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type N1 = { "t": "p", "g": { "h": Int32 } | Null }
type N3 = { "t": "q", "g": { "f": Int32 } }
val f = (u: N1 | N3): Null =>
  if u is N3 then
    print(toString(u["g"]["f"]))
  return null
f({ "t": "q", "g": { "f": 7 } })
f({ "t": "p", "g": null })
f({ "t": "p", "g": { "h": 1 } })
"#);
    assert_eq!(out, ["7"]);
}

#[test]
fn test_recursive_reads_of_a_sum_narrowed_by_early_returns() {
    let out = run(r#"import { print } from "std/io"
type Leaf = { "type": "leaf", "n": Int32 }
type Node = { "type": "node", "left": Tree | Null, "right": Tree | Null }
type Tree = Leaf | Node
val count = (t: Tree | Null): Int32 =>
  if t is Node then
    return 100 + count(t["left"]) + count(t["right"])
  if t is Leaf then
    return t["n"]
  return 1
val tree = (d: Int32): Tree | Null =>
  if d == 0 then null
  else if d % 2 == 0 then { "type": "leaf", "n": d }
  else { "type": "node", "left": tree(d - 1), "right": tree(d - 2 + d % 2) }
print("${count(tree(3))}")
"#);
    assert_eq!(out, ["104"]);
}

#[test]
fn test_a_nullable_sum_narrowed_to_one_variant_or_null() {
    let out = run(r#"import { print } from "std/io"
import { toString } from "std/string"
type Leaf = { "type": "leaf", "n": Int32 }
type Node = { "type": "node", "left": Tree | Null, "right": Tree | Null }
type Tree = Leaf | Node
val value = (l: Leaf | Null): Int32 => if l is Leaf then l["n"] else 1
val passed = (t: Tree | Null): Int32 =>
  if t is Node then
    return 100
  return value(t)
val bound = (t: Tree | Null): Null =>
  if t is Node then
    return null
  val w: Leaf | Null = t
  print(toString(w))
  return null
val leaf: Tree | Null = { "type": "leaf", "n": 4 }
val nothing: Tree | Null = null
print(toString(passed(leaf)))
print(toString(passed(nothing)))
bound(leaf)
bound(nothing)
"#);
    assert_eq!(out, ["4", "1", "{\"type\": \"leaf\", \"n\": 4}", "null"]);
}

#[test]
fn test_nested_type_tests_on_a_nullable_recursive_sum() {
    let out = run(r#"import { print } from "std/io"
type Q = { "t": "q" }
type N = { "t": "p", "k": UN | Null, "n": Int32 }
type UN = N | Q
val see = (x: UN | Null): String =>
  if x != null && x is N then
    val k = x["k"]
    if k != null && k is N then
      return "${x["n"]}/${k["n"]}"
    return "${x["n"]}"
  return "-"
val a: N = { "t": "p", "k": null, "n": 5 }
val b: N = { "t": "p", "k": a, "n": 7 }
print(see(b))
print(see(a))
print(see(null))
"#);
    assert_eq!(out, ["7/5", "5", "-"]);
}

#[test]
fn test_variant_tests_in_either_order_after_early_returns() {
    let program = |first: &str, extra: &str, rest: &str| {
        let leaf = "  if t is Leaf then\n    return t[\"n\"]\n";
        let node = "  if t is Node then\n    return 100 + f(t[\"left\"])\n";
        let (a, b) = if first == "Leaf" { (leaf, node) } else { (node, leaf) };
        format!(
            r#"import {{ print }} from "std/io"
type Leaf = {{ "type": "leaf", "n": Int32 }}
type Node = {{ "type": "node", "left": Tree | {extra} }}
type Tree = Leaf | Node
val f = (t: Tree | {extra}): Int32 =>
{a}{b}  return 1
print("${{f({{ "type": "node", "left": {{ "type": "leaf", "n": 3 }} }})}}")
print("${{f({rest})}}")
"#
        )
    };
    for first in ["Leaf", "Node"] {
        assert_eq!(run(&program(first, "Null", "null")), ["103", "1"], "{first} first");
        assert_eq!(run(&program(first, "Int32", "9")), ["103", "1"], "{first} first, Int32");
    }
}

const SHARED_NODE: &str = r##"import { print } from "std/io"
type Lit = { "k": "lit", "v": Int32 }
type Neg = { "k": "neg", "of": E }
type E = Lit | Neg
val bump = (x: E | Int32): Null =>
  if x is Lit then x["v"] = x["v"] + 1
  return null
val poke = (x: AnyVal, k: String, v: AnyVal): Null =>
  x[k] = v
  return null
val e: E = { "k": "lit", "v": 1 }
"##;

#[test]
fn test_a_sum_held_in_a_wider_union_is_the_same_node() {
    let src = format!(
        r##"{SHARED_NODE}bump(e)
print(e)
poke(e, "v", 100)
print(e)
val views: AnyVal[] = [e]
val wide: (E | Null)[] = [e]
if e is Lit then e["v"] = 7
print(views)
print(wide)
print(e == {{ "k": "lit", "v": 7 }})
val outer: E = {{ "k": "neg", "of": e }}
val any: AnyVal = outer
any["of"]["v"] = 8
print(outer)
"##
    );
    let want = vec![
        r#"{"k": "lit", "v": 2}"#,
        r#"{"k": "lit", "v": 100}"#,
        r#"[{"k": "lit", "v": 7}]"#,
        r#"[{"k": "lit", "v": 7}]"#,
        "true",
        r#"{"k": "neg", "of": {"k": "lit", "v": 8}}"#,
    ];
    assert_eq!(run(&src), want);
    assert_eq!(run_rc_exact(&src), want);
}

#[test]
fn test_a_write_through_a_wider_view_cannot_leave_the_variant() {
    for (key, value) in [
        ("v", r#""text""#),
        ("v", "null"),
        ("v", "3000000000"),
        ("v", "2.5"),
        ("k", r#""neg""#),
        ("k", r#""zz""#),
        ("zz", "1"),
    ] {
        let out = run_failing_binary(&format!("{SHARED_NODE}poke(e, \"{key}\", {value})\nprint(e)\n"));
        assert!(out.contains("rror"), "{key} = {value}: {out}");
    }
}

#[test]
fn test_the_tag_of_a_payloadless_sum_may_only_change_to_another_of_its_tags() {
    const SETUP: &str = r##"import { print } from "std/io"
type P = { "k": "p" }
type Q = { "k": "q" }
type PQ = P | Q
val a: PQ = { "k": "p" }
val x: AnyVal = a
"##;
    let out = run(&format!("{SETUP}x[\"k\"] = \"q\"\nprint(a)\n"));
    assert_eq!(out, [r#"{"k": "q"}"#]);
    for value in [r#""zz""#, "5", "null"] {
        for write in [format!("x[\"k\"] = {value}"), format!("if x is P then x[\"k\"] = {value}")] {
            let out = run_failing_binary(&format!("{SETUP}{write}\nprint(a)\n"));
            assert!(out.contains("Type error"), "{write}: {out}");
        }
    }
}

#[test]
fn test_a_sum_converted_to_another_sum_may_not_be_written() {
    let out = run_failing_binary(
        r##"type A = { "t": "a", "n": Int32 }
type N = { "t": "n", "of": S }
type B = { "t": "b", "n": Int32 }
type S = A | N | B
type C = { "t": "c", "n": Int32 }
type T = A | B | C
type Sub = A | B
val bump = (s: Sub): Null =>
  if s is A then s["n"] = 100
  return null
val a: T = { "t": "a", "n": 1 }
val x: AnyVal = a
if x is Sub then bump(x)
"##,
    );
    assert!(out.contains("copied"), "{out}");
}

#[test]
fn test_a_sum_literal_in_a_record_field_shares_the_values_it_holds() {
    let out = run(r#"import { print } from "std/io"
type Leaf = { "type": "leaf", "n": Int32, "s": String }
type Node = { "type": "node", "left": Tree | Null, "right": Tree | Null, "n": Int32 }
type Tree = Leaf | Node
val bump = (t: Tree | Null): Null =>
  if t != null then
    if t is Leaf then t["n"] = t["n"] + 100
  return null
val leaf: Tree = { "type": "leaf", "n": 3, "s": "text" }
val wrap: { "t": Tree } = { "t": { "type": "node", "left": leaf, "right": null, "n": 1 } }
val tree: Tree = { "type": "node", "left": leaf, "right": { "type": "node", "left": null, "right": leaf, "n": 10 }, "n": 100 }
if tree is Node then
  val inner = tree["right"]
  if inner != null then
    if inner is Node then bump(inner["right"])
print(leaf)
print(wrap)
"#);
    assert_eq!(
        out,
        [
            "{\"type\": \"leaf\", \"n\": 103, \"s\": \"text\"}",
            "{\"t\": {\"type\": \"node\", \"left\": {\"type\": \"leaf\", \"n\": 103, \"s\": \"text\"}, \"right\": null, \"n\": 1}}",
        ]
    );
}

#[test]
fn test_a_sum_read_from_a_record_field_narrows_and_reads_its_children() {
    let out = run(
        r#"
import { print } from "std/io"
type E = { "k": "n", "v": Int32 } | { "k": "add", "l": E, "r": E }
type H = { "g": E }
val eval = (e: E): Int32 => if e["k"] == "n" then e["v"] else eval(e["l"]) + eval(e["r"])
val h: H = { "g": { "k": "add", "l": { "k": "n", "v": 2 }, "r": { "k": "n", "v": 4 } } }
val a = h["g"]
if a["k"] == "add" then
  val c: H[] = [{ "g": a["l"] }]
  c[0] = { "g": a["r"] }
  val d: E | Null = a["l"]
  if d != null then print(eval(d))
  print(eval(c[0]["g"]))
"#,
    );
    assert_eq!(out, vec!["2", "4"]);
}

// #1274: a sum node is laid out as the widest sum that has its variants, so binding a sub-union to
// the whole union shares it, whichever variants the sub-union takes.
#[test]
fn test_a_sub_union_bound_to_the_whole_union_is_the_same_node() {
    let src = r#"import { print } from "std/io"
import { push } from "std/array"
import { map, for, range } from "std/iter"
type A = { "t": "a", "v": Int32, "w": Int32 }
type B = { "t": "b", "v": Int32, "name": String }
type C = { "t": "c", "v": String, "w": Int64, "xs": Int32[] }
type D = { "t": "d", "flag": Boolean }
type S = A | B | C | D
type Sub = A | B
type Other = B | D
val get = (x: Sub): Int32 => x["v"]
val tag = (x: Sub): String => x["t"]
val run = (): Null =>
  val subs: Sub[] = [{ "t": "a", "v": 1, "w": 2 }, { "t": "b", "v": 3, "name": "n${1}" }]
  val all: S[] = []
  subs.for(x => push(all, x))
  all.for(x => if x is B then x["name"] = "z${2}")
  push(all, { "t": "c", "v": "s", "w": 9, "xs": [1] })
  push(all, { "t": "d", "flag": true })
  print(subs)
  print(all)
  print(subs.map(get))
  print(subs.map(tag))
  print(subs.map(x => x["w"]))
  print(subs[0] == all[0])
  val first = subs[0]
  match first
    is A => print("A ${first["w"]}")
    is B => print("B ${first["name"]}")
  val o: Other = { "t": "d", "flag": false }
  val os: S = o
  if os is D then os["flag"] = true
  print(o)
  return null
type Sparse = A | C
val k: Sparse = { "t": "c", "v": "s", "w": 1, "xs": [] }
val big: S = k
if k is C then k["v"] = "changed"
print(big)
run()
run()
"#;
    let run = [
        r#"[{"t": "a", "v": 1, "w": 2}, {"t": "b", "v": 3, "name": "z2"}]"#,
        r#"[{"t": "a", "v": 1, "w": 2}, {"t": "b", "v": 3, "name": "z2"}, {"t": "c", "v": "s", "w": 9, "xs": [1]}, {"t": "d", "flag": true}]"#,
        "[1, 3]",
        r#"["a", "b"]"#,
        "[2, null]",
        "true",
        "A 2",
        r#"{"t": "d", "flag": true}"#,
    ];
    let mut want = vec![r#"{"t": "c", "v": "changed", "w": 1, "xs": []}"#];
    want.extend(run);
    want.extend(run);
    assert_union_case(src, &want);
}

/// A tested variant of a sum held beside other members is stored as the sum's node wherever the slot
/// can hold it, so a write through that slot reaches the original (#1265).
#[test]
fn test_a_tested_variant_beside_other_members_is_stored_as_its_node() {
    for other in ["Null", "Int32", "Error"] {
        for next in ["", ", \"next\": T | Null"] {
            let value = if next.is_empty() { "" } else { ", \"next\": null" };
            let src = format!(
                r#"import {{ print }} from "std/io"
type L = {{ "type": "l", "n": Int32 }}
type T = L | R
type R = {{ "type": "r", "u": Int32{next} }}
type Holder = {{ "x": AnyVal }}
val store = (a: AnyVal): Null =>
  a["u"] = a["u"] + 1
  return null
val give = (g: T | {other}): AnyVal =>
  if g is R then return g
  return 0
val h: T | {other} = {{ "type": "r", "u": 0{value} }}
val g = h
if g is R then
  val e: AnyVal = g
  e["u"] = 1
  if e is R then e["u"] = e["u"] + 1
  val xs: AnyVal[] = [g]
  val x = xs[0]
  x["u"] = x["u"] + 1
  val r: Holder = {{ "x": g }}
  val y = r["x"]
  y["u"] = y["u"] + 1
  val m: {{ String: AnyVal }} = {{ "k": g }}
  val z = m["k"]
  if z != null then z["u"] = z["u"] + 1
  store(g)
  val w = give(g)
  w["u"] = w["u"] + 1
match g
  is R =>
    val e: AnyVal[] = [g]
    val d = e[0]
    d["u"] = d["u"] + 1
  else => null
print(h)
"#
            );
            assert_eq!(run(&src), vec![format!("{{\"type\": \"r\", \"u\": 8{value}}}")], "{other} {next}\n{src}");
            run_asan_case(&src, true, true);
        }
    }
}

/// A generic call takes a sum variable an `is` test narrowed as the variant, in either declaration
/// order of the sum and the variant (#1326).
#[test]
fn test_a_generic_call_takes_the_tested_variant_of_a_sum() {
    let sum = "type T = L | R\n";
    let variant = "type R = { \"type\": \"r\", \"u\": Int32, \"next\": T | Null }\n";
    for decls in [[sum, variant], [variant, sum]] {
        let src = format!(
            r#"import {{ print }} from "std/io"
import {{ push, set }} from "std/array"
type L = {{ "type": "l", "n": Int32 }}
{}{}val one = <E>(x: E): E[] => [x]
val two = <E>(x: E, xs: E[]): E[] => [...xs, x]
val write = (g: T): Null =>
  if g is R then
    val e: R[] = []
    e.push(g)
    val f: R[] = one(g)
    val s: R[] = [g]
    s.set(0, g)
    print(e)
    print(f)
    print(s)
    print(two(g, e))
  return null
val h: T = {{ "type": "r", "u": 1, "next": null }}
write(h)
val g = h
match g
  is R =>
    val e: R[] = []
    e.push(g)
    print(e)
  else => print("other")
if g is L then
  print("l")
else
  val e: R[] = one(g)
  print(e)
"#,
            decls[0], decls[1]
        );
        let r = r#"{"type": "r", "u": 1, "next": null}"#;
        let (one, two) = (format!("[{r}]"), format!("[{r}, {r}]"));
        let printed = vec![one.clone(), one.clone(), one.clone(), two, one.clone(), one];
        assert_eq!(run(&src), printed);
        run_asan_case(&src, true, true);
    }
}

/// Where nothing else says the type, a generic call takes a tested sum variable as the whole sum, so
/// the result still takes the sum's other variants (#1326).
#[test]
fn test_a_generic_call_of_a_tested_variable_alone_keeps_the_whole_sum() {
    let src = r#"import { print } from "std/io"
import { push } from "std/array"
type L = { "type": "l", "n": Int32 }
type R = { "type": "r", "u": Int32 }
type T = L | R
val one = <E>(x: E): E[] => [x]
val both = <E>(a: E, b: E): E[] => [a, b]
val h: T = { "type": "r", "u": 1 }
val g = h
if g is R then
  val o: R = { "type": "r", "u": 2 }
  val xs = one(g)
  xs.push({ "type": "l", "n": 3 })
  print(xs)
  val ys = both(g, o)
  ys.push({ "type": "l", "n": 4 })
  print(ys)
"#;
    assert_eq!(
        run(src),
        vec![
            r#"[{"type": "r", "u": 1}, {"type": "l", "n": 3}]"#,
            r#"[{"type": "r", "u": 1}, {"type": "r", "u": 2}, {"type": "l", "n": 4}]"#,
        ]
    );
    run_asan_case(src, true, true);
}

/// A union's variant may be declared after the union: a nested literal of that variant is still
/// read against its tag.
#[test]
fn test_a_nested_variant_literal_is_accepted_in_every_declaration_order() {
    let decls = [
        r#"type Tree = Leaf | Node"#,
        r#"type Node = { "type": "node", "f": Tree | Null, "n": Int32 }"#,
        r#"type Leaf = { "type": "leaf", "n": Int32 }"#,
    ];
    let node = |n: u32| format!(r#"{{ "type": "node", "f": {{ "type": "node", "f": null, "n": 4 }}, "n": {n} }}"#);
    let shown = |n: u32| format!(r#"{{"type": "node", "f": {{"type": "node", "f": null, "n": 4}}, "n": {n}}}"#);
    for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
        let decls = order.map(|i| decls[i]).join("\n");
        let src = format!(
            r#"import {{ print }} from "std/io"
import {{ push }} from "std/array"
{decls}
val leaf: Leaf = {{ "type": "leaf", "n": 0 }}
val a: Node = {}
val b: Tree = {}
val xs: Tree[] = [leaf]
xs[0] = {}
xs.push({})
val m: {{ String: Tree }} = {{}}
m["k"] = {}
print(a)
print(b)
print(xs)
print(m)
"#,
            node(1), node(2), node(3), node(5), node(6),
        );
        let want = [
            shown(1),
            shown(2),
            format!("[{}, {}]", shown(3), shown(5)),
            format!(r#"{{"k": {}}}"#, shown(6)),
        ];
        assert_eq!(run(&src), want, "{src}");
    }
}

/// A list a generic callee returns holding its argument is not the argument: growing it or setting
/// an element writes nothing of the argument, while a write through a read element does.
#[test]
fn test_writing_the_list_that_holds_a_copy_is_not_writing_the_copy() {
    let program = |body: &str| {
        format!(
            r#"import {{ print }} from "std/io"
import {{ push }} from "std/array"
type L = {{ "k": "l", "n": Int32 }}
type R = {{ "k": "r", "s": String }}
type T = L | R
val wrap = <X>(x: X): X[] => [x]
val one = <X>(x: X): X[] => wrap(x)
val r1: R = {{ "k": "r", "s": "a" }}
val f = (g: T): Null =>
  if g is R then
{body}
f(r1)
"#
        )
    };
    let pushed = program("    val xs = one(g)\n    xs.push(r1)\n    print(xs)");
    assert_eq!(run(&pushed), [r#"[{"k": "r", "s": "a"}, {"k": "r", "s": "a"}]"#]);
    let set = program("    val r: R = g\n    val xs = one(r)\n    xs[0] = r1\n    print(xs)");
    assert_eq!(run(&set), [r#"[{"k": "r", "s": "a"}]"#]);
    let through = program("    val r: R = g\n    val xs = one(r)\n    xs[0][\"s\"] = \"new\"");
    let (ok, out) = check_source(&through);
    assert!(!ok && out.contains("this writes to a copy"), "{out}");
    let other = program("    val xs = one(g)\n    val l1: L = { \"k\": \"l\", \"n\": 1 }\n    xs.push(l1)\n    print(xs)");
    assert_eq!(run(&other), [r#"[{"k": "r", "s": "a"}, {"k": "l", "n": 1}]"#]);
}

/// A closure reads a top-level `val` at its stored type, which may hold more than the variant the
/// test proved: the read builds, whatever else that type holds beside the sum (#1329).
#[test]
fn test_a_closure_reads_a_variant_narrowed_from_a_sum_beside_other_members() {
    let sum = "type T = L | R\n";
    let variant = "type R = { \"type\": \"r\", \"u\": Int32, \"s\": String, \"next\": T | Null }\n";
    for decls in [[sum, variant], [variant, sum]] {
        for other in ["| Null", "| Int32", "| Error", "| Q", ""] {
            let src = format!(
                r#"import {{ print }} from "std/io"
import {{ async, await }} from "std/async"
type L = {{ "type": "l", "n": Int32 }}
type Q = {{ "type": "q", "w": Int32 }}
{}{}val h: T {other} = {{ "type": "r", "u": 1, "s": "a", "next": null }}
val g = h
if g is R then
  val f = (): Null =>
    print(g["u"])
    print(g["s"])
    print(g["type"])
    print(g["next"])
    return null
  f()
  val outer = (): Int32 =>
    val inner = (): Int32 => g["u"] + 1
    return inner()
  print(outer())
  print(async(() => g["u"] + 2).await())
match g
  is R =>
    val f = (): Int32 => g["u"] + 3
    print(f())
  else => null
print(h)
"#,
                decls[0], decls[1]
            );
            let record = r#"{"type": "r", "u": 1, "s": "a", "next": null}"#;
            assert_eq!(run(&src), vec!["1", "a", "r", "null", "2", "3", "4", record], "{src}");
            run_asan_case(&src, true, true);
        }
    }
}

/// A generic call given a tested variant and another of the sum's variants takes the whole sum, in
/// either argument order, and a write through its result reaches the original (#1326).
#[test]
fn test_a_generic_call_given_two_variants_of_a_sum_takes_the_sum() {
    let sum = "type T = L | R\n";
    let variant = "type R = { \"type\": \"r\", \"u\": Int32 }\n";
    for decls in [[sum, variant], [variant, sum]] {
        for other in ["| Null", "| Int32", "| Error", ""] {
            // Beside another boxed member the sum is read out as a copy, so only the others are written.
            let write = if other == "| Null" || other.is_empty() { "  if w is R then w[\"u\"] = w[\"u\"] + 1\n" } else { "" };
            let u = if write.is_empty() { 1 } else { 2 };
            let src = format!(
                r#"import {{ print }} from "std/io"
type L = {{ "type": "l", "n": Int32 }}
{}{}val choose = <E>(a: E, b: E): E => a
val both = <E>(a: E, b: E): E[] => [a, b]
val h: T {other} = {{ "type": "r", "u": 1 }}
val g = h
if g is R then
  val o: L = {{ "type": "l", "n": 2 }}
  val w = choose(g, {{ "type": "l", "n": 3 }})
{}  val xs = both(g, {{ "type": "l", "n": 3 }})
  print(xs)
  print(choose({{ "type": "l", "n": 3 }}, g))
  print(both(o, g))
  print(choose(g, o))
print(h)
"#,
                decls[0], decls[1], write
            );
            assert_eq!(
                run(&src),
                vec![
                    format!(r#"[{{"type": "r", "u": {u}}}, {{"type": "l", "n": 3}}]"#).as_str(),
                    r#"{"type": "l", "n": 3}"#,
                    format!(r#"[{{"type": "l", "n": 2}}, {{"type": "r", "u": {u}}}]"#).as_str(),
                    format!(r#"{{"type": "r", "u": {u}}}"#).as_str(),
                    format!(r#"{{"type": "r", "u": {u}}}"#).as_str(),
                ],
                "{src}"
            );
            run_asan_case(&src, true, true);
        }
    }
}

/// A recursive sum whose variant has a literal-union field is held boxed, by the checks as by
/// lowering, so a write to its records arrives and is not refused (#1330).
#[test]
fn test_a_recursive_sum_with_a_literal_union_field_is_shared() {
    for (field, first, second) in [(r#"1 | 2"#, "1", "2"), (r#""x" | "y""#, r#""x""#, r#""y""#)] {
        let head = format!(
            r#"import {{ print }} from "std/io"
type L = {{ "type": "l", "n": Int32 }}
type R = {{ "type": "r", "u": {field}, "next": T | Null }}
type T = L | R
val h: T = {{ "type": "r", "u": {first}, "next": null }}
"#
        );
        let written = format!(r#"{{"type": "r", "u": {second}, "next": null}}"#);
        let stored = format!(
            r#"{head}val g = h
match g
  is R =>
    val e: R[] = [{{ "type": "r", "u": {first}, "next": null }}]
    e[0] = g
    e[0]["u"] = {second}
  else => null
print(h)
"#
        );
        assert_eq!(run(&stored), [written.clone()]);
        let narrowed = format!(
            r#"{head}val g: T | Null = h
if g is L then
  print("l")
else
  g["u"] = {second}
print(h)
"#
        );
        let (ok, out) = check_source(&narrowed);
        assert!(ok, "{out}");
        assert_eq!(run(&narrowed), [written]);
        run_asan_case(&narrowed, true, true);
    }
}

/// A packed node bound from a name narrowed to a nullable variant was read as a box and crashed
/// (#1334).
#[test]
fn test_a_nullable_variant_narrowed_from_a_packed_sum_is_bound_and_tested() {
    for (sum_first, recursive) in [(true, false), (false, false), (true, true), (false, true)] {
        let sum = "type T = L | R";
        let (next, lit) = if recursive { (r#", "next": T | Null"#, r#", "next": null"#) } else { ("", "") };
        let variant = format!(r#"type R = {{ "type": "r", "u": Int32{next} }}"#);
        let (first, second) = if sum_first { (sum, variant.as_str()) } else { (variant.as_str(), sum) };
        let written = format!(r#"{{"type": "r", "u": 2{lit}}}"#);
        for test in ["g is L || g == null", "g == null || g is L"] {
            for in_match in [false, true] {
                let body = |pad: &str| {
                    format!(
                        "val e: T | Null = g\n{pad}if e is R then\n{pad}  e[\"u\"] = 2\n{pad}print(e)\n"
                    )
                };
                let narrow = if in_match {
                    format!(
                        "match g\n  is L => print(\"l\")\n  is Null => print(\"null\")\n  else =>\n    {}",
                        body("    ")
                    )
                } else {
                    format!("if {test} then\n  print(\"l\")\nelse\n  {}", body("  "))
                };
                let src = format!(
                    r#"import {{ print }} from "std/io"
type L = {{ "type": "l", "n": Int32 }}
{first}
{second}
val h: T = {{ "type": "r", "u": 1{lit} }}
val g: T | Null = h
{narrow}print(h)
"#
                );
                assert_eq!(run(&src), [written.clone(), written.clone()], "{src}");
                run_asan_case(&src, true, true);
            }
        }
    }
}

/// A union holding the whole of a sum, as `T | E` holds `T`, holds its node as it is.
#[test]
fn test_a_sum_narrowed_out_of_a_wider_union_is_not_refused() {
    let src = r#"import { print } from "std/io"
type A = { "k": "a", "v": Int32 }
type B = { "k": "b", "l": S | Null }
type TA = { "k": "a", "v": Int32 | String }
type TB = { "k": "b", "l": T | Null }
type S = A | B
type T = TA | TB
val leaf: S = { "k": "a", "v": 5 }
val make = (): T | Error => leaf
val r = make()
if r is Error then print("err")
else
  val w: T = r
  if w is TA then
    w["v"] = "text"
  if w is TA then print(w["v"])
if leaf is A then print("leaf ${leaf["v"] + 1}")
"#;
    assert_eq!(run(src), ["text", "leaf 6"]);
    run_asan_case(src, true, true);
}

#[test]
fn test_writing_a_variant_narrowed_from_a_boxed_recursive_sum_is_not_warned_about() {
    let l = r#"type L = { "type": "l", "n": Int32 }"#;
    let t = "type T = L | R";
    let r = r#"type R = { "type": "r", "u": 1 | 2, "next": T | Null }"#;
    for (first, second) in [(t, r), (r, t)] {
        let src = format!(
            r#"import {{ print }} from "std/io"
{l}
{first}
{second}
val h: T = {{ "type": "r", "u": 1, "next": null }}
val g = h
if g is R then
  val e: R = g
  e["u"] = 2
print(h)
"#
        );
        let (ok, out) = check_source(&src);
        assert!(ok && !out.contains("to a copy"), "{src}\n{out}");
        assert_eq!(run(&src), [r#"{"type": "r", "u": 2, "next": null}"#], "{src}");
    }
}

#[test]
fn test_writing_what_reduce_returns_of_a_narrowed_nullable_variant_reaches_it() {
    let l = r#"type L = { "type": "l", "n": Int32 }"#;
    let t = "type T = L | R";
    let r = r#"type R = { "type": "r", "u": Int32, "next": T | Null }"#;
    let src = format!(
        r#"import {{ print }} from "std/io"
import {{ reduce }} from "std/iter"
{l}
{t}
{r}
val h: T | Null = {{ "type": "r", "u": 1, "next": null }}
val g = h
if g is L || g == null then
  print("l")
else
  val e = [g].reduce(g, (a, x) => x)
  e["u"] = 2
print(h)
"#
    );
    assert_eq!(run(&src), [r#"{"type": "r", "u": 2, "next": null}"#]);
    run_asan_case(&src, true, true);
}

// A box built in the frame for a `T | Null` or `T | U` join must go to the heap once something may
// keep or release it. A generic over its specialisation budget takes its argument as a type variable,
// so the call converts the box without changing it.
#[test]
fn test_a_joined_value_passed_on_is_not_released_from_the_frame() {
    let src = r#"import { print } from "std/io"
import { find, findMap, for } from "std/iter"
import { at, push, findLast } from "std/array"
import { toString } from "std/string"

val show = <U>(x: U): Null => print(toString(x))
val dyn = (x: AnyVal): Null => print(toString(x))
val same = <U>(x: U): U => x

val joins = <T>(a: T, b: T, c: Boolean): T | Null =>
  val xs: T[] = [a, b]
  val m: { String: T } = {}
  m["k"] = a
  val found = if c then xs.find(x => true) else xs.find(x => false)
  val last = if c then xs.findLast(x => true) else xs.at(5)
  val mapped = if c then xs.findMap(x => x) else null
  val read = if c then m["k"] else null
  val picked = if c then a else null
  val either = if c then a else b
  show(xs.at(1))
  val kept: (T | Null)[] = []
  show(found)
  show(last)
  show(mapped)
  show(read)
  show(picked)
  show(either)
  dyn(found)
  dyn(either)
  push(kept, found)
  push(kept, either)
  show(kept)
  show(same(mapped))
  show(same(either))
  return found

val mixed = (c: Boolean): Int32 | String =>
  val xs: (Int32 | String)[] = [1, "u"]
  val found = if c then xs.find(x => true) else xs.find(x => false)
  val either: Int32 | String = if c then 2 else "v"
  show(found)
  show(either)
  dyn(either)
  show(same(either))
  val kept: (Int32 | String | Null)[] = [found, either]
  show(kept)
  return either

show(true)
[true, false].for(c =>
  show(joins(5, 6, c))
  show(joins(2.5, 3.5, c))
  show(joins(true, false, c))
  show(joins("s", "t", c))
  show(joins({ "n": 1 }, { "n": 2 }, c))
  show(mixed(c))
)
"#
    ;
    let want = run(&src);
    assert_eq!(&want[..3], ["true", "6", "5"], "{want:?}");
    for budget in ["1", "50"] {
        let env = [("LIN_SPEC_BUDGET", budget)];
        for asan in [false, true] {
            if let Some(out) = run_asan_case_full_env(&src, None, asan, asan, true, &env) {
                assert_eq!(out, want, "budget {budget}, asan {asan}");
            }
        }
        if let Some((live, _)) = leak_counts_with_leak_runtime_env(&src, "stack_join", &env) {
            assert!(live < 16, "budget {budget}: live_allocs={live}");
        }
    }
}

/// A field that can only hold a string is compared, and matched, as a `String`: no box is made of
/// it, whichever variant of a union it is read from.
#[test]
fn test_string_field_of_records_is_compared_without_a_box() {
    let src = r#"import { print } from "std/io"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { readJson, writeFile } from "std/fs"

type A = { "kind": "a", "n": Int32, "tag": "x" | "y", "name": String, "odd": Int32 }
type B = { "kind": "b", "tag": "z", "name": "bee", "odd": String }
type C = { "kind": "a", "s": String, "tag": String, "name": String }
type S = A | B | C
type P = A | B
type Box = { "v": S }

val third: C = { "kind": "a", "s": "see", "tag": "q", "name": "cat" }
val items: S[] = [
  { "kind": "a", "n": 1, "tag": "x", "name": "ann", "odd": 5 },
  { "kind": "b", "tag": "z", "name": "bee", "odd": "o" },
  third
]
val pair: P[] = [
  { "kind": "a", "n": 2, "tag": "y", "name": "dan", "odd": 7 },
  { "kind": "b", "tag": "z", "name": "bee", "odd": "p" }
]

var calls = 0
val pick = (i: Int32): S =>
  calls = calls + 1
  return items[i]

val word = (s: S): String =>
  return match s["kind"]
    is "a" => "A"
    is "b" => "B"

val tagged = (s: S): String =>
  return match s["tag"]
    is "x" => "X"
    is "z" => "Z"
    else => "-"

val maybe = (s: S | Null): Boolean => s != null && s["kind"] == "a"

val show = (s: S, wanted: String): String =>
  val e = s["kind"] == "a"
  val ne = s["kind"] != "a"
  val rev = "b" == s["kind"]
  val absent = s["kind"] == "nothing"
  val absentNe = s["kind"] != "nothing"
  val v = s["tag"] == wanted
  val n = s["name"] == "bee"
  return "${e} ${ne} ${rev} ${absent} ${absentNe} ${v} ${n}"

range(0, 3).for(r =>
  items.for(s => print("${show(s, "z")} ${word(s)} ${tagged(s)} ${maybe(s)}"))
  pair.for(p =>
    if p["kind"] == "a" then print("n ${p["n"]} ${p["tag"] == p["kind"]} ${p["odd"] == 7}")
    else print("odd ${p["odd"]} ${p["name"] == p["tag"]} ${p["odd"] == "p"}")))
print("${maybe(null)}")
print("${pick(0)["kind"] == "a"} ${calls}")
print("${pick(1)["kind"] != pick(2)["kind"]} ${calls}")
val held: Box[] = [{ "v": items[1] }]
print("${held[0]["v"]["kind"] == "b"} ${held[0]["v"]["tag"] == "z"}")

writeFile("@JSON@", "[{\"kind\":\"a\",\"n\":3,\"tag\":\"x\",\"name\":\"e\",\"odd\":1},{\"kind\":\"b\",\"tag\":\"z\",\"name\":\"bee\",\"odd\":\"k\"}]")
val loaded: P[] | Error = readJson("@JSON@")
if loaded is Error then print("load failed") else
  loaded.for(p => print("${p["kind"] == "a"} ${p["tag"] != "x"} ${word(p)}"))
val dyn: AnyVal = items
match dyn
  is S[] => dyn.for(p => print("${p["kind"] == "a"} ${tagged(p)}"))
  else => print("not S")

type On = { "id": Int32, "mode": "on" | "off" }
type Off = { "mode": "off" | "idle", "label": String, "id": Int32 }
type M = On | Off
val modes: M[] = [{ "id": 1, "mode": "on" }, { "mode": "idle", "label": "l", "id": 2 }]
val one: On = { "id": 3, "mode": "off" }
val power = (o: On): String =>
  return match o["mode"]
    is "on" => "up"
    else => "down"
modes.for(m => print("${m["mode"] == "on"} ${m["mode"] != "idle"} ${m["mode"] == m["mode"]} ${m["mode"] == one["mode"]}"))
print("${power(one)} ${one["mode"] == "off"}")

val some = (s: S | Null): String => "${s["kind"] == "a"} ${s["kind"] != "a"} ${s["kind"] == null}"
print("${some(null)} ${some(items[0])}")
val anything: AnyVal = "a"
items.for(s =>
  if s["kind"] == "b" && s["name"] == "bee" then print("bee ${s["odd"]}")
  else if s["kind"] != "b" && s["name"] == "ann" then print("ann")
  else print("other ${s["kind"] == anything}"))
pair.for(p => if p["kind"] == "a" && p["n"] > 1 then print("big ${p["n"]}") else print("no"))

type Leaf = { "k": "leaf", "v": Int32 }
type Node = { "k": "node", "l": Tree, "r": Tree }
type Tree = Leaf | Node
val leaves = (t: Tree): Int32 =>
  if t["k"] == "leaf" then return 1
  return leaves(t["l"]) + leaves(t["r"])
print("${leaves({ "k": "node", "l": { "k": "leaf", "v": 1 }, "r": { "k": "node", "l": { "k": "leaf", "v": 2 }, "r": { "k": "leaf", "v": 3 } } })}")
"#;
    let json = std::env::temp_dir().join(format!("lin_string_read_{}.json", std::process::id()));
    let src = src.replace("@JSON@", json.to_str().unwrap());
    let expected = [
        "true false false false true false false A X true",
        "false true true false true true true B Z false",
        "true false false false true false false A - true",
        "n 2 false true",
        "odd p false true",
        "true false false false true false false A X true",
        "false true true false true true true B Z false",
        "true false false false true false false A - true",
        "n 2 false true",
        "odd p false true",
        "true false false false true false false A X true",
        "false true true false true true true B Z false",
        "true false false false true false false A - true",
        "n 2 false true",
        "odd p false true",
        "false",
        "true 1",
        "true 3",
        "true true",
        "true false A",
        "false true B",
        "true X",
        "false Z",
        "true -",
        "true true true false",
        "false false true false",
        "down true",
        "false true true true false false",
        "ann",
        "bee o",
        "other true",
        "big 2",
        "no",
        "3",
    ];
    assert_eq!(run(&src), expected);
    if let Some(out) = run_asan_case(&src, true, true) {
        assert_eq!(out, expected);
    }
    let _ = std::fs::remove_file(&json);

    let ir = build_ir(
        r#"import { print } from "std/io"
type Busy = { "kind": "busy", "job": Int32 }
type Done = { "kind": "done" }
type State = Busy | Done
val over = (s: State, word: String): Boolean =>
  val named = match s["kind"]
    is "done" => true
    else => false
  return named || s["kind"] == "done" || s["kind"] != word
print("${over({ "kind": "done" }, "x")}")
"#,
    );
    let body = ir.split("\ndefine ").find(|f| f.split('(').next().unwrap().ends_with("@over")).expect("over is not defined");
    let body = body.split("\n}").next().unwrap();
    assert!(!body.contains("@lin_tagged_") && !body.contains("@lin_unbox_"), "the field is boxed: {body}");
}

#[test]
fn test_a_type_test_over_a_union_answers_the_same_however_the_record_was_made() {
    let source = r##"
import { print } from "std/io"
import { map, for } from "std/iter"
import { async, await, frozen } from "std/async"
import { parseBody } from "std/http"

type Named = { "name": String }
type Aged = { "age": Int32 }
type Person = Named & Aged
type Fail = { "type": "error", "message": String }
type Wrap = { "inner": { "k": Int32 }, "tag": "w" }
type Maybe = { "note": String | Null, "id": Int32 }
type U = Person | Fail | Wrap | Maybe
type N = String | Null

val kind = (v: U): String =>
  return match v
    is Fail => "fail ${v["message"]}"
    is { "tag": "w", "inner": { "k": k } } => "wrap ${k}"
    is { "note": n, "id": i } => "maybe ${n} ${i}"
    is Person => "person ${v["name"]} ${v["age"]}"
    else => "other"

val shape = (v: U): String =>
  return match v
    has { "type": "error", "message": m } => "fail ${m}"
    has { "tag": "w" } => "wrap"
    has { "note": n } when n != null => "note ${n}"
    has { "name": name } => "name ${name}"
    else => "other"

val loose = (v: U): String =>
  return match v
    is { "type": "error", "message": String } => "E"
    is { "note": N, "id": Int32 } => "M"
    is { "name": String, "age": Int32 } => "P"
    else => "W"

val person: Person = { "name": "a", "age": 3 }
val extra: Person = { "name": "b", "age": 4, "type": "error", "message": "extra" }
val fail: Fail = { "type": "error", "message": "boom" }
val wrap: Wrap = { "inner": { "k": 9 }, "tag": "w" }
val none: Maybe = { "note": null, "id": 1 }
val some: Maybe = { "note": "x", "id": 2 }
val all: U[] = [person, extra, fail, wrap, none, some]
val show = (v: U): String => "${kind(v)}; ${shape(v)}; ${loose(v)}"
all.map(show).for(print)
val cold: U[] = frozen(all)
cold.map(show).for(print)
print(async(() => all.map(show)).await())
all.map(v => async(() => v).await()).map(show).for(print)
val bodies = ["{\"message\":\"m\",\"type\":\"error\"}", "{\"type\":\"error\"}", "{\"age\":1,\"name\":\"j\"}", "{\"id\":3}", "{\"note\":null,\"id\":3}", "{\"tag\":\"w\",\"inner\":{\"k\":1}}"]
bodies.for(b =>
  val parsed = parseBody({ "body": b })
  if parsed is Fail then print("parsed fail ${parsed["message"]}")
  else if parsed is Person then print("parsed ${show(parsed)}")
  else if parsed is Maybe then print("parsed ${show(parsed)}")
  else if parsed is Wrap then print("parsed ${show(parsed)}")
  else print("parsed neither")
)
"##;
    let want = [
        r#"person a 3; name a; P"#,
        r#"person b 4; name b; P"#,
        r#"fail boom; fail boom; E"#,
        r#"wrap 9; wrap; W"#,
        r#"maybe null 1; other; M"#,
        r#"maybe x 2; note x; M"#,
        r#"person a 3; name a; P"#,
        r#"person b 4; name b; P"#,
        r#"fail boom; fail boom; E"#,
        r#"wrap 9; wrap; W"#,
        r#"maybe null 1; other; M"#,
        r#"maybe x 2; note x; M"#,
        r#"["person a 3; name a; P", "person b 4; name b; P", "fail boom; fail boom; E", "wrap 9; wrap; W", "maybe null 1; other; M", "maybe x 2; note x; M"]"#,
        r#"person a 3; name a; P"#,
        r#"person b 4; name b; P"#,
        r#"fail boom; fail boom; E"#,
        r#"wrap 9; wrap; W"#,
        r#"maybe null 1; other; M"#,
        r#"maybe x 2; note x; M"#,
        r#"parsed fail m"#,
        r#"parsed neither"#,
        r#"parsed person j 1; name j; P"#,
        r#"parsed maybe null 3; other; M"#,
        r#"parsed maybe null 3; other; M"#,
        r#"parsed wrap 1; wrap; W"#,
    ];
    assert_eq!(run_env(source, &[("LIN_VERIFY_RC", "exact")]), want);
}

/// #1310: a map of a tagged union written through `AnyVal`, whole or one entry at a time, takes only
/// members of the union.
#[test]
fn test_a_map_of_a_tagged_union_written_through_anyval_takes_only_its_members() {
    let program = |ty: &str, store: &str, initial: &str| {
        format!(
            r#"
import {{ print }} from "std/io"
type A = {{ "k": "a", "v": Int32 }}
type B = {{ "k": "b" }}
type E = A | B
type R = {ty}
val w = (x: AnyVal): Null =>
  {store}
  return null
val r: R = {initial}
w(r)
print(r)
"#
        )
    };
    let bad = r#"{ "k": "a", "v": "text" }"#;
    let routes = [
        (r#"{ "e": { String: E } }"#, format!(r#"x["e"] = {{ "q": {bad} }}"#), r#"{ "e": {} }"#),
        (r#"{ "e": { String: E } | Null }"#, format!(r#"x["e"] = {{ "q": {bad} }}"#), r#"{ "e": null }"#),
        (r#"{ "e": { String: { String: E } } }"#, format!(r#"x["e"] = {{ "z": {{ "q": {bad} }} }}"#), r#"{ "e": {} }"#),
        (r#"{ String: E }"#, format!(r#"x["q"] = {bad}"#), "{}"),
        (r#"{ String: { String: E } }"#, format!(r#"x["e"] = {{ "q": {bad} }}"#), "{}"),
        (r#"{ String: E }[]"#, format!(r#"if x is AnyVal then x[0] = {{ "q": {bad} }}"#), "[{}]"),
    ];
    for (ty, store, initial) in &routes {
        let out = run_expect_err(&program(ty, store, initial));
        assert!(out.contains("matched none of the expected variants"), "{ty}: {out}");
    }
}

#[test]
fn test_a_map_of_a_tagged_union_written_through_anyval_keeps_its_members() {
    let source = r#"
import { print } from "std/io"
type A = { "k": "a", "v": Float64 }
type B = { "k": "b", "l": Int32[] }
type E = A | B
type R = { "e": { String: E } }
val w = (x: AnyVal, y: AnyVal): Null =>
  x["e"] = y
  return null
val r: R = { "e": {} }
w(r, { "q": { "k": "a", "v": 2 }, "s": { "k": "b", "l": [1] } })
val q = r["e"]["q"]
if q != null then
  match q
    is A => print(q["v"] + 1.5)
    is B => print("B")
val o: R = { "e": { "z": { "k": "b", "l": [2] } } }
w(r, o["e"])
val z = r["e"]["z"]
if z != null then
  match z
    is A => print("A")
    is B => print(z["l"])
"#;
    assert_eq!(run_rc_exact(source), vec!["3.5", "[2]"]);
}

/// A union of records returned from a function, used along every route a value can take.
const RECORD_UNION_ROUTES: &str = r#"
import { print } from "std/io"
import { for, range, map } from "std/iter"
import { push } from "std/array"
import { error } from "std/object"

type Acc = { "id": Int32, "bal": Int64 }
type Cust = { "name": String }

val find = (pool: Acc[], i: Int32): Acc | Error =>
  if i >= 3 then
    return error("no ${i}")
  return pool[i]

val relay = (pool: Acc[], i: Int32): Acc | Error => find(pool, i)
val either = (i: Int32): Acc | Cust => if i % 2 == 0 then { "id": i, "bal": 1 } else { "name": "c${i}" }
val three = (i: Int32): Acc | Cust | Null =>
  if i % 3 == 0 then
    return null
  return either(i)
val mixed = (i: Int32): Cust | { String: Int32 } | Int32[] | String =>
  match i % 4
    is 0 => { "name": "n" }
    is 1 =>
      var m: { String: Int32 } = {}
      m["k"] = i
      return m
    is 2 => [i]
    else => "s${i}"

val show = (v: Acc | Error): String =>
  match v
    is Error => v["message"]
    is Acc => "acc ${v["id"]} ${v["bal"]}"

val passOn = (pool: Acc[], i: Int32): Int64 | Error =>
  val a = relay(pool, i)
  if a is Error then
    return a
  return a["bal"]

val widen = (pool: Acc[], i: Int32): Cust | Error =>
  val a = relay(pool, i)
  if a is Error then
    return a
  return { "name": "ok" }

val loop = (pool: Acc[], i: Int32, n: Int32): Acc | Error =>
  if n == 0 then
    return find(pool, i)
  return loop(pool, i, n - 1)

val pick = <T>(a: T, b: T, first: Boolean): T => if first then a else b

val pool: Acc[] = [{ "id": 0, "bal": 10 }, { "id": 1, "bal": 20 }, { "id": 2, "bal": 30 }]

val hit = find(pool, 0)
if hit is Acc then
  hit["bal"] = 11
print(pool[0]["bal"])

var list: (Acc | Error)[] = []
list.push(find(pool, 1))
var byKey: { String: Acc | Error } = {}
byKey["a"] = relay(pool, 1)
val box = { "f": find(pool, 1) }
val kept = find(pool, 1)
val get = () => kept
val viaValue = find
val fromValue = viaValue(pool, 1)
val g = get()
if g is Acc then
  g["bal"] = g["bal"] + 1
if fromValue is Acc then
  fromValue["bal"] = fromValue["bal"] + 1
print(show(list[0]))
print(show(box["f"]))
print(show(byKey["a"] ?? error("gone")))
print(show(find(pool, 9)))
print(show(loop(pool, 2, 5)))
print(show(pick(find(pool, 2), find(pool, 7), true)))
print(show(pick(find(pool, 2), find(pool, 7), false)))
print(passOn(pool, 2))
print(passOn(pool, 5))
print(widen(pool, 0))
print(widen(pool, 4))
range(0, 6).for(i => print(three(i)))
range(0, 4).for(i => print(mixed(i)))
range(0, 3).map(i => find(pool, i)).for(v => print(show(v)))
"#;

const RECORD_UNION_ROUTES_OUTPUT: &[&str] = &[
    "11",
    "acc 1 22", "acc 1 22", "acc 1 22", "no 9", "acc 2 30", "acc 2 30", "no 7",
    "30", r#"{"type": "error", "message": "no 5"}"#,
    r#"{"name": "ok"}"#, r#"{"type": "error", "message": "no 4"}"#,
    "null", r#"{"name": "c1"}"#, r#"{"id": 2, "bal": 1}"#, "null", r#"{"id": 4, "bal": 1}"#, r#"{"name": "c5"}"#,
    r#"{"name": "n"}"#, r#"{"k": 1}"#, "[2]", "s3",
    "acc 0 11", "acc 1 22", "acc 2 30",
];

#[test]
fn test_record_union_returns_keep_identity_on_every_route() {
    assert_eq!(run_rc_exact(RECORD_UNION_ROUTES), RECORD_UNION_ROUTES_OUTPUT);
}

#[test]
fn test_record_union_return_allocates_no_box() {
    let ir = build_ir(
        r#"
import { print } from "std/io"
type Acc = { "bal": Int64 }
type Cust = { "name": String }
val pick = (a: Acc, c: Cust, n: Int64): Acc | Cust => if n > 0 then a else c
val v = pick({ "bal": 1 }, { "name": "x" }, 1)
if v is Acc then
  print(v["bal"])
"#,
    );
    assert!(!ir.contains("call ptr @lin_box_record"), "a returned record was boxed:\n{ir}");
}

#[test]
fn test_record_union_returns_do_not_leak() {
    let prog = |n: u32| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ for, range }} from "std/iter"
import {{ push }} from "std/array"
import {{ error }} from "std/object"
type Acc = {{ "id": Int32, "tag": String }}
val make = (i: Int32): Acc | Error => if i % 3 == 0 then error("e${{i}}") else {{ "id": i, "tag": "t${{i}}" }}
val relay = (i: Int32): Acc | Error => make(i)
val pass = (i: Int32): Int32 | Error =>
  val a = relay(i)
  if a is Error then
    return a
  return a["id"]
var n = 0
var keep: (Acc | Error)[] = []
range(0, {n}).for(i =>
  relay(i)
  val a = relay(i)
  if a is Acc then
    n = n + a["id"]
  keep = [relay(i)]
  val p = pass(i)
  if p is Error then
    n = n - 1
)
print(n)
"#
        )
    };
    assert_no_per_call_leak(prog, "record_union_return");
}

#[test]
fn test_record_union_returned_across_modules_and_async() {
    let dir = scratch("record_union_modules");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("lib.lin"),
        r#"import { error } from "std/object"
export type Acc = { "id": Int32 }
export val find = (i: Int32): Acc | Error => if i < 0 then error("neg") else { "id": i }
export val twice = (i: Int32): Acc | Error => find(i * 2)
"#,
    )
    .unwrap();
    let main = r#"
import { print } from "std/io"
import { async, await } from "std/async"
import { Acc, find, twice } from "lib"
val show = (v: Acc | Error): Null =>
  if v is Error then
    print(v["message"])
  else
    print(v["id"])
  return null
show(twice(3))
show(find(0 - 1))
val f = twice
show(f(4))
val p = async(() => find(5))
val r = await(p)
if r is Acc then
  print(r["id"])
"#;
    std::fs::write(dir.join("main.lin"), main).unwrap();
    let bin = dir.join("main_bin");
    let out = lin_cmd()
        .env("LIN_VERIFY_RC", "exact")
        .args(["build", dir.join("main.lin").to_str().unwrap(), "-o", bin.to_str().unwrap()])
        .output()
        .expect("failed to invoke lin");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = Command::new(&bin).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().collect::<Vec<_>>(), vec!["6", "neg", "8", "5"]);
}

/// What a write through a value passed on into another union reaches: the original, or a trimmed copy.
const UNION_PASS_ON_WRITES: &str = r#"
import { print } from "std/io"
import { push } from "std/array"

type A = { "id": Int32 }
type B = { "other": Int32 }
type F = { "code": Int32, "why": String }
type W = { "code": Int32, "why": String, "extra": Int32 }
type N = { "in": F, "n": Int32 }

val exactSrc = (s: A | F): A | F => s

val exactRet = (s: A | F): B | F =>
  val x = exactSrc(s)
  if x is F then return x
  return { "other": 1 }

val exactIf = (s: A | F): B | F | Null =>
  val x = exactSrc(s)
  return if x is F then x else null

val exactMatch = (s: A | F): B | F =>
  val x = exactSrc(s)
  return match x
    is F => x
    else => { "other": 1 }

val exactVal = (s: A | F): B | F =>
  val x = exactSrc(s)
  if x is F then
    val z: B | F = x
    return z
  return { "other": 1 }

val exactKeep = (u: B | F): B | F => u

val exactArg = (s: A | F): B | F =>
  val x = exactSrc(s)
  if x is F then return exactKeep(x)
  return { "other": 1 }

val wideSrc = (s: A | F): A | F => s

val wideRet = (s: A | F): B | F =>
  val x = wideSrc(s)
  if x is F then return x
  return { "other": 1 }

val wideIf = (s: A | F): B | F | Null =>
  val x = wideSrc(s)
  return if x is F then x else null

val wideMatch = (s: A | F): B | F =>
  val x = wideSrc(s)
  return match x
    is F => x
    else => { "other": 1 }

val wideVal = (s: A | F): B | F =>
  val x = wideSrc(s)
  if x is F then
    val z: B | F = x
    return z
  return { "other": 1 }

val wideKeep = (u: B | F): B | F => u

val wideArg = (s: A | F): B | F =>
  val x = wideSrc(s)
  if x is F then return wideKeep(x)
  return { "other": 1 }

val errSrc = (s: A | Error): A | Error => s

val errRet = (s: A | Error): B | Error =>
  val x = errSrc(s)
  if x is Error then return x
  return { "other": 1 }

val errIf = (s: A | Error): B | Error | Null =>
  val x = errSrc(s)
  return if x is Error then x else null

val errMatch = (s: A | Error): B | Error =>
  val x = errSrc(s)
  return match x
    is Error => x
    else => { "other": 1 }

val errVal = (s: A | Error): B | Error =>
  val x = errSrc(s)
  if x is Error then
    val z: B | Error = x
    return z
  return { "other": 1 }

val errKeep = (u: B | Error): B | Error => u

val errArg = (s: A | Error): B | Error =>
  val x = errSrc(s)
  if x is Error then return errKeep(x)
  return { "other": 1 }

val listSrc = (s: A | Int32[]): A | Int32[] => s

val listRet = (s: A | Int32[]): B | Int32[] =>
  val x = listSrc(s)
  if x is Int32[] then return x
  return { "other": 1 }

val listIf = (s: A | Int32[]): B | Int32[] | Null =>
  val x = listSrc(s)
  return if x is Int32[] then x else null

val listMatch = (s: A | Int32[]): B | Int32[] =>
  val x = listSrc(s)
  return match x
    is Int32[] => x
    else => { "other": 1 }

val listVal = (s: A | Int32[]): B | Int32[] =>
  val x = listSrc(s)
  if x is Int32[] then
    val z: B | Int32[] = x
    return z
  return { "other": 1 }

val listKeep = (u: B | Int32[]): B | Int32[] => u

val listArg = (s: A | Int32[]): B | Int32[] =>
  val x = listSrc(s)
  if x is Int32[] then return listKeep(x)
  return { "other": 1 }

val nestSrc = (s: A | N): A | N => s

val nestRet = (s: A | N): B | N =>
  val x = nestSrc(s)
  if x is N then return x
  return { "other": 1 }

val nestIf = (s: A | N): B | N | Null =>
  val x = nestSrc(s)
  return if x is N then x else null

val nestMatch = (s: A | N): B | N =>
  val x = nestSrc(s)
  return match x
    is N => x
    else => { "other": 1 }

val nestVal = (s: A | N): B | N =>
  val x = nestSrc(s)
  if x is N then
    val z: B | N = x
    return z
  return { "other": 1 }

val nestKeep = (u: B | N): B | N => u

val nestArg = (s: A | N): B | N =>
  val x = nestSrc(s)
  if x is N then return nestKeep(x)
  return { "other": 1 }

val wideinSrc = (s: A | N): A | N => s

val wideinRet = (s: A | N): B | N =>
  val x = wideinSrc(s)
  if x is N then return x
  return { "other": 1 }

val wideinIf = (s: A | N): B | N | Null =>
  val x = wideinSrc(s)
  return if x is N then x else null

val wideinMatch = (s: A | N): B | N =>
  val x = wideinSrc(s)
  return match x
    is N => x
    else => { "other": 1 }

val wideinVal = (s: A | N): B | N =>
  val x = wideinSrc(s)
  if x is N then
    val z: B | N = x
    return z
  return { "other": 1 }

val wideinKeep = (u: B | N): B | N => u

val wideinArg = (s: A | N): B | N =>
  val x = wideinSrc(s)
  if x is N then return wideinKeep(x)
  return { "other": 1 }

val widenestSrc = (s: A | N): A | N => s

val widenestRet = (s: A | N): B | N =>
  val x = widenestSrc(s)
  if x is N then return x
  return { "other": 1 }

val widenestIf = (s: A | N): B | N | Null =>
  val x = widenestSrc(s)
  return if x is N then x else null

val widenestMatch = (s: A | N): B | N =>
  val x = widenestSrc(s)
  return match x
    is N => x
    else => { "other": 1 }

val widenestVal = (s: A | N): B | N =>
  val x = widenestSrc(s)
  if x is N then
    val z: B | N = x
    return z
  return { "other": 1 }

val widenestKeep = (u: B | N): B | N => u

val widenestArg = (s: A | N): B | N =>
  val x = widenestSrc(s)
  if x is N then return widenestKeep(x)
  return { "other": 1 }

val exactRetShow = (): Null =>
  val o: F = { "code": 1, "why": "x" }
  val s: A | F = o
  val r = exactRet(s)
  if r is F then
    r["code"] = 5
  print("exactRet ${o} ${s} ${r}")

exactRetShow()

val exactIfShow = (): Null =>
  val o: F = { "code": 1, "why": "x" }
  val s: A | F = o
  val r = exactIf(s)
  if r is F then
    r["code"] = 5
  print("exactIf ${o} ${s} ${r}")

exactIfShow()

val exactMatchShow = (): Null =>
  val o: F = { "code": 1, "why": "x" }
  val s: A | F = o
  val r = exactMatch(s)
  if r is F then
    r["code"] = 5
  print("exactMatch ${o} ${s} ${r}")

exactMatchShow()

val exactValShow = (): Null =>
  val o: F = { "code": 1, "why": "x" }
  val s: A | F = o
  val r = exactVal(s)
  if r is F then
    r["code"] = 5
  print("exactVal ${o} ${s} ${r}")

exactValShow()

val exactArgShow = (): Null =>
  val o: F = { "code": 1, "why": "x" }
  val s: A | F = o
  val r = exactArg(s)
  if r is F then
    r["code"] = 5
  print("exactArg ${o} ${s} ${r}")

exactArgShow()

val wideRetShow = (): Null =>
  val o: W = { "code": 1, "why": "x", "extra": 9 }
  val s: A | F = o
  val r = wideRet(s)
  if r is F then
    r["code"] = 5
  print("wideRet ${o} ${s} ${r}")

wideRetShow()

val wideIfShow = (): Null =>
  val o: W = { "code": 1, "why": "x", "extra": 9 }
  val s: A | F = o
  val r = wideIf(s)
  if r is F then
    r["code"] = 5
  print("wideIf ${o} ${s} ${r}")

wideIfShow()

val wideMatchShow = (): Null =>
  val o: W = { "code": 1, "why": "x", "extra": 9 }
  val s: A | F = o
  val r = wideMatch(s)
  if r is F then
    r["code"] = 5
  print("wideMatch ${o} ${s} ${r}")

wideMatchShow()

val wideValShow = (): Null =>
  val o: W = { "code": 1, "why": "x", "extra": 9 }
  val s: A | F = o
  val r = wideVal(s)
  if r is F then
    r["code"] = 5
  print("wideVal ${o} ${s} ${r}")

wideValShow()

val wideArgShow = (): Null =>
  val o: W = { "code": 1, "why": "x", "extra": 9 }
  val s: A | F = o
  val r = wideArg(s)
  if r is F then
    r["code"] = 5
  print("wideArg ${o} ${s} ${r}")

wideArgShow()

val errRetShow = (): Null =>
  val o: A | Error = { "type": "error", "message": "m", "line": 7 }
  val s: A | Error = o
  val r = errRet(s)
  if r is Error then
    r["message"] = "changed"
  print("errRet ${o} ${s} ${r}")

errRetShow()

val errIfShow = (): Null =>
  val o: A | Error = { "type": "error", "message": "m", "line": 7 }
  val s: A | Error = o
  val r = errIf(s)
  if r is Error then
    r["message"] = "changed"
  print("errIf ${o} ${s} ${r}")

errIfShow()

val errMatchShow = (): Null =>
  val o: A | Error = { "type": "error", "message": "m", "line": 7 }
  val s: A | Error = o
  val r = errMatch(s)
  if r is Error then
    r["message"] = "changed"
  print("errMatch ${o} ${s} ${r}")

errMatchShow()

val errValShow = (): Null =>
  val o: A | Error = { "type": "error", "message": "m", "line": 7 }
  val s: A | Error = o
  val r = errVal(s)
  if r is Error then
    r["message"] = "changed"
  print("errVal ${o} ${s} ${r}")

errValShow()

val errArgShow = (): Null =>
  val o: A | Error = { "type": "error", "message": "m", "line": 7 }
  val s: A | Error = o
  val r = errArg(s)
  if r is Error then
    r["message"] = "changed"
  print("errArg ${o} ${s} ${r}")

errArgShow()

val listRetShow = (): Null =>
  val o = [1, 2]
  val s: A | Int32[] = o
  val r = listRet(s)
  if r is Int32[] then
    r.push(3)
  print("listRet ${o} ${s} ${r}")

listRetShow()

val listIfShow = (): Null =>
  val o = [1, 2]
  val s: A | Int32[] = o
  val r = listIf(s)
  if r is Int32[] then
    r.push(3)
  print("listIf ${o} ${s} ${r}")

listIfShow()

val listMatchShow = (): Null =>
  val o = [1, 2]
  val s: A | Int32[] = o
  val r = listMatch(s)
  if r is Int32[] then
    r.push(3)
  print("listMatch ${o} ${s} ${r}")

listMatchShow()

val listValShow = (): Null =>
  val o = [1, 2]
  val s: A | Int32[] = o
  val r = listVal(s)
  if r is Int32[] then
    r.push(3)
  print("listVal ${o} ${s} ${r}")

listValShow()

val listArgShow = (): Null =>
  val o = [1, 2]
  val s: A | Int32[] = o
  val r = listArg(s)
  if r is Int32[] then
    r.push(3)
  print("listArg ${o} ${s} ${r}")

listArgShow()

val nestRetShow = (): Null =>
  val o: N = { "in": { "code": 1, "why": "x" }, "n": 1 }
  val s: A | N = o
  val r = nestRet(s)
  if r is N then
    r["in"]["code"] = 5
  print("nestRet ${o} ${s} ${r}")

nestRetShow()

val nestIfShow = (): Null =>
  val o: N = { "in": { "code": 1, "why": "x" }, "n": 1 }
  val s: A | N = o
  val r = nestIf(s)
  if r is N then
    r["in"]["code"] = 5
  print("nestIf ${o} ${s} ${r}")

nestIfShow()

val nestMatchShow = (): Null =>
  val o: N = { "in": { "code": 1, "why": "x" }, "n": 1 }
  val s: A | N = o
  val r = nestMatch(s)
  if r is N then
    r["in"]["code"] = 5
  print("nestMatch ${o} ${s} ${r}")

nestMatchShow()

val nestValShow = (): Null =>
  val o: N = { "in": { "code": 1, "why": "x" }, "n": 1 }
  val s: A | N = o
  val r = nestVal(s)
  if r is N then
    r["in"]["code"] = 5
  print("nestVal ${o} ${s} ${r}")

nestValShow()

val nestArgShow = (): Null =>
  val o: N = { "in": { "code": 1, "why": "x" }, "n": 1 }
  val s: A | N = o
  val r = nestArg(s)
  if r is N then
    r["in"]["code"] = 5
  print("nestArg ${o} ${s} ${r}")

nestArgShow()

val wideinRetShow = (): Null =>
  val w: W = { "code": 1, "why": "x", "extra": 9 }
  val o: N = { "in": w, "n": 1 }
  val s: A | N = o
  val r = wideinRet(s)
  if r is N then
    r["in"]["code"] = 5
  print("wideinRet ${w} ${s} ${r}")

wideinRetShow()

val wideinIfShow = (): Null =>
  val w: W = { "code": 1, "why": "x", "extra": 9 }
  val o: N = { "in": w, "n": 1 }
  val s: A | N = o
  val r = wideinIf(s)
  if r is N then
    r["in"]["code"] = 5
  print("wideinIf ${w} ${s} ${r}")

wideinIfShow()

val wideinMatchShow = (): Null =>
  val w: W = { "code": 1, "why": "x", "extra": 9 }
  val o: N = { "in": w, "n": 1 }
  val s: A | N = o
  val r = wideinMatch(s)
  if r is N then
    r["in"]["code"] = 5
  print("wideinMatch ${w} ${s} ${r}")

wideinMatchShow()

val wideinValShow = (): Null =>
  val w: W = { "code": 1, "why": "x", "extra": 9 }
  val o: N = { "in": w, "n": 1 }
  val s: A | N = o
  val r = wideinVal(s)
  if r is N then
    r["in"]["code"] = 5
  print("wideinVal ${w} ${s} ${r}")

wideinValShow()

val wideinArgShow = (): Null =>
  val w: W = { "code": 1, "why": "x", "extra": 9 }
  val o: N = { "in": w, "n": 1 }
  val s: A | N = o
  val r = wideinArg(s)
  if r is N then
    r["in"]["code"] = 5
  print("wideinArg ${w} ${s} ${r}")

wideinArgShow()

val widenestRetShow = (): Null =>
  val o = { "in": { "code": 1, "why": "x" }, "n": 1, "extra": 9 }
  val s: A | N = o
  val r = widenestRet(s)
  if r is N then
    r["n"] = 5
  print("widenestRet ${o} ${s} ${r}")

widenestRetShow()

val widenestIfShow = (): Null =>
  val o = { "in": { "code": 1, "why": "x" }, "n": 1, "extra": 9 }
  val s: A | N = o
  val r = widenestIf(s)
  if r is N then
    r["n"] = 5
  print("widenestIf ${o} ${s} ${r}")

widenestIfShow()

val widenestMatchShow = (): Null =>
  val o = { "in": { "code": 1, "why": "x" }, "n": 1, "extra": 9 }
  val s: A | N = o
  val r = widenestMatch(s)
  if r is N then
    r["n"] = 5
  print("widenestMatch ${o} ${s} ${r}")

widenestMatchShow()

val widenestValShow = (): Null =>
  val o = { "in": { "code": 1, "why": "x" }, "n": 1, "extra": 9 }
  val s: A | N = o
  val r = widenestVal(s)
  if r is N then
    r["n"] = 5
  print("widenestVal ${o} ${s} ${r}")

widenestValShow()

val widenestArgShow = (): Null =>
  val o = { "in": { "code": 1, "why": "x" }, "n": 1, "extra": 9 }
  val s: A | N = o
  val r = widenestArg(s)
  if r is N then
    r["n"] = 5
  print("widenestArg ${o} ${s} ${r}")

widenestArgShow()
"#;

const UNION_PASS_ON_WRITES_OUTPUT: &[&str] = &[
    r#"exactRet {"code": 5, "why": "x"} {"code": 5, "why": "x"} {"code": 5, "why": "x"}"#,
    r#"exactIf {"code": 5, "why": "x"} {"code": 5, "why": "x"} {"code": 5, "why": "x"}"#,
    r#"exactMatch {"code": 5, "why": "x"} {"code": 5, "why": "x"} {"code": 5, "why": "x"}"#,
    r#"exactVal {"code": 5, "why": "x"} {"code": 5, "why": "x"} {"code": 5, "why": "x"}"#,
    r#"exactArg {"code": 5, "why": "x"} {"code": 5, "why": "x"} {"code": 5, "why": "x"}"#,
    r#"wideRet {"code": 1, "why": "x", "extra": 9} {"code": 1, "why": "x", "extra": 9} {"code": 5, "why": "x"}"#,
    r#"wideIf {"code": 1, "why": "x", "extra": 9} {"code": 1, "why": "x", "extra": 9} {"code": 5, "why": "x"}"#,
    r#"wideMatch {"code": 1, "why": "x", "extra": 9} {"code": 1, "why": "x", "extra": 9} {"code": 5, "why": "x"}"#,
    r#"wideVal {"code": 1, "why": "x", "extra": 9} {"code": 1, "why": "x", "extra": 9} {"code": 5, "why": "x"}"#,
    r#"wideArg {"code": 1, "why": "x", "extra": 9} {"code": 1, "why": "x", "extra": 9} {"code": 5, "why": "x"}"#,
    r#"errRet {"type": "error", "message": "changed", "line": 7} {"type": "error", "message": "changed", "line": 7} {"type": "error", "message": "changed", "line": 7}"#,
    r#"errIf {"type": "error", "message": "changed", "line": 7} {"type": "error", "message": "changed", "line": 7} {"type": "error", "message": "changed", "line": 7}"#,
    r#"errMatch {"type": "error", "message": "changed", "line": 7} {"type": "error", "message": "changed", "line": 7} {"type": "error", "message": "changed", "line": 7}"#,
    r#"errVal {"type": "error", "message": "changed", "line": 7} {"type": "error", "message": "changed", "line": 7} {"type": "error", "message": "changed", "line": 7}"#,
    r#"errArg {"type": "error", "message": "changed", "line": 7} {"type": "error", "message": "changed", "line": 7} {"type": "error", "message": "changed", "line": 7}"#,
    r#"listRet [1, 2, 3] [1, 2, 3] [1, 2, 3]"#,
    r#"listIf [1, 2, 3] [1, 2, 3] [1, 2, 3]"#,
    r#"listMatch [1, 2, 3] [1, 2, 3] [1, 2, 3]"#,
    r#"listVal [1, 2, 3] [1, 2, 3] [1, 2, 3]"#,
    r#"listArg [1, 2, 3] [1, 2, 3] [1, 2, 3]"#,
    r#"nestRet {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1}"#,
    r#"nestIf {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1}"#,
    r#"nestMatch {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1}"#,
    r#"nestVal {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1}"#,
    r#"nestArg {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1}"#,
    r#"wideinRet {"code": 1, "why": "x", "extra": 9} {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1}"#,
    r#"wideinIf {"code": 1, "why": "x", "extra": 9} {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1}"#,
    r#"wideinMatch {"code": 1, "why": "x", "extra": 9} {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1}"#,
    r#"wideinVal {"code": 1, "why": "x", "extra": 9} {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1}"#,
    r#"wideinArg {"code": 1, "why": "x", "extra": 9} {"in": {"code": 5, "why": "x"}, "n": 1} {"in": {"code": 5, "why": "x"}, "n": 1}"#,
    r#"widenestRet {"in": {"code": 1, "why": "x"}, "n": 1, "extra": 9} {"in": {"code": 1, "why": "x"}, "n": 1, "extra": 9} {"in": {"code": 1, "why": "x"}, "n": 5}"#,
    r#"widenestIf {"in": {"code": 1, "why": "x"}, "n": 1, "extra": 9} {"in": {"code": 1, "why": "x"}, "n": 1, "extra": 9} {"in": {"code": 1, "why": "x"}, "n": 5}"#,
    r#"widenestMatch {"in": {"code": 1, "why": "x"}, "n": 1, "extra": 9} {"in": {"code": 1, "why": "x"}, "n": 1, "extra": 9} {"in": {"code": 1, "why": "x"}, "n": 5}"#,
    r#"widenestVal {"in": {"code": 1, "why": "x"}, "n": 1, "extra": 9} {"in": {"code": 1, "why": "x"}, "n": 1, "extra": 9} {"in": {"code": 1, "why": "x"}, "n": 5}"#,
    r#"widenestArg {"in": {"code": 1, "why": "x"}, "n": 1, "extra": 9} {"in": {"code": 1, "why": "x"}, "n": 1, "extra": 9} {"in": {"code": 1, "why": "x"}, "n": 5}"#,
];

#[test]
fn test_union_pass_on_writes_reach_what_they_reached() {
    assert_eq!(run_rc_exact(UNION_PASS_ON_WRITES), UNION_PASS_ON_WRITES_OUTPUT);
    let mut cmd = lin_cmd();
    cmd.env("LIN_NO_OPT", "1");
    let bin_path = compiled(cmd, UNION_PASS_ON_WRITES)
        .unwrap_or_else(|out| panic!("unoptimised build failed:\n{}", String::from_utf8_lossy(&out.stderr)));
    let out = std::process::Command::new(&bin_path).output().expect("failed to run binary");
    assert!(out.status.success(), "binary failed: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().collect::<Vec<_>>(), UNION_PASS_ON_WRITES_OUTPUT);
}

#[test]
fn test_record_union_read_from_storage_is_returned_as_its_box() {
    let ir = build_ir(
        r#"
import { print } from "std/io"
type Acc = { "bal": Int64 }
type Cust = { "name": String }
val m: { String: Acc | Cust } = { "a": { "bal": 1 } }
val xs: (Acc | Cust)[] = [{ "bal": 2 }]
val fromMap = (k: String): Acc | Cust =>
  val v = m[k]
  if v == null then
    return { "bal": 0 }
  return v
val fromList = (i: Int32): Acc | Cust => xs[i]
val passedOn = (k: String): Acc | Cust => fromMap(k)
val built = (n: Int64): Acc | Cust => if n > 0 then { "bal": n } else { "name": "x" }
print(fromMap("a"))
print(fromList(0))
print(passedOn("a"))
print(built(1))
"#,
    );
    let returns = |name: &str| {
        ir.lines()
            .find(|l| l.starts_with("define") && l.contains(&format!("@{name}(")))
            .unwrap_or_else(|| panic!("no function {name}:\n{ir}"))
            .contains("{ i8, i64 }")
    };
    assert!(returns("built"), "a built record was not returned as a pair:\n{ir}");
    for name in ["fromMap", "fromList", "passedOn"] {
        assert!(!returns(name), "{name} empties a stored box into a pair:\n{ir}");
    }
}

// An object literal that returns, spreads or nests into a sum type is built as the node, never as a
// map that is converted afterwards.
#[test]
fn test_sum_literals_are_built_as_nodes_wherever_they_are_written() {
    let src = r##"import { print } from "std/io"
type Open = { "state": "open", "balance": Int64, "history": Int32 }
type Closed = { "state": "closed", "history": Int32 }
type Account = Open | Closed
type Noted = { "tag": "noted", "note": String | Null } | { "tag": "blank" }
type Holder = { "tag": "held", "inner": Account } | { "tag": "empty" }
type Plain = { "balance": Int64, "history": Int32 }

val f_ret = (i: Int64): Account =>
  return { "state": "open", "balance": i, "history": 0 }
val f_early = (i: Int64): Account =>
  if i > 0i64 then
    return { "state": "open", "balance": i, "history": 1 }
  return { "state": "closed", "history": 2 }
val f_orNull = (i: Int64): Account | Null =>
  if i > 0i64 then
    return { "state": "open", "balance": i, "history": 1 }
  return null
val f_omitted = (i: Int64): Noted =>
  return { "tag": "noted" }
val f_nested = (i: Int64): Holder =>
  return { "tag": "held", "inner": { "state": "open", "balance": i, "history": 0 } }
val f_list = (i: Int64): Account[] =>
  return [{ "state": "open", "balance": i, "history": 0 }]
val f_block = (i: Int64): Account =>
  return if i > 0i64 then
    val j = i + 1i64
    { "state": "open", "balance": j, "history": 0 }
  else { "state": "closed", "history": 2 }
val f_spread = (a: Account): Account =>
  return match a
    is Open => { ...a, "balance": a["balance"] + 1i64 }
    is Closed => { ...a, "history": a["history"] + 1 }
val f_retag = (a: Account): Account =>
  return match a
    is Open => { ...a, "state": "closed" }
    is Closed => a
val f_plain = (p: Plain): Account =>
  return { ...p, "state": "open" }

val o: Account = f_ret(5i64)
print(o)
print(f_early(1i64))
print(f_early(0i64))
print(f_orNull(3i64))
print(f_orNull(0i64))
print(f_nested(4i64))
print(f_omitted(1i64))
print(f_list(6i64))
print(f_block(1i64))
print(f_spread(o))
print(f_retag(o))
print(f_plain({ "balance": 9i64, "history": 3 }))
"##;
    assert_eq!(
        run(src),
        [
            r#"{"state": "open", "balance": 5, "history": 0}"#,
            r#"{"state": "open", "balance": 1, "history": 1}"#,
            r#"{"state": "closed", "history": 2}"#,
            r#"{"state": "open", "balance": 3, "history": 1}"#,
            "null",
            r#"{"tag": "held", "inner": {"state": "open", "balance": 4, "history": 0}}"#,
            r#"{"tag": "noted", "note": null}"#,
            r#"[{"state": "open", "balance": 6, "history": 0}]"#,
            r#"{"state": "open", "balance": 2, "history": 0}"#,
            r#"{"state": "open", "balance": 6, "history": 0}"#,
            r#"{"state": "closed", "history": 0}"#,
            r#"{"state": "open", "balance": 9, "history": 3}"#,
        ]
    );
    let ir = emitted_ir(src, "sumlit");
    for name in ["ret", "early", "orNull", "omitted", "nested", "list", "block", "spread", "retag", "plain"] {
        let at = ir.find(&format!("@f_{name}(")).unwrap_or_else(|| panic!("no f_{name}"));
        let body = &ir[at..];
        let body = &body[..body.find("\n}").unwrap_or(body.len())];
        assert!(!body.contains("@lin_map_alloc") && !body.contains("@lin_sumproj"), "f_{name} builds a map:\n{body}");
    }
}

// Random variant shapes, each built in return, tail, branch, block, annotated-binding, container and
// spread forms, against the text the value must print as.
#[test]
fn test_sum_literal_forms_agree_on_random_shapes() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut rand = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    // (type, the literal written for the field, the text it prints as); `x` is the argument.
    fn field(kind: u64, pick: u64, c: u64) -> (&'static str, String, String) {
        let inner = |c: u64| match c % 2 {
            0 => (format!(r#"{{ "t": "n", "v": {c} }}"#), format!(r#"{{"t": "n", "v": {c}}}"#)),
            _ => (format!(r#"{{ "t": "s", "v": "s{c}" }}"#), format!(r#"{{"t": "s", "v": "s{c}"}}"#)),
        };
        match kind {
            0 => ("Int64", format!("x + {c}i64"), (3 + c).to_string()),
            1 => ("Int32", format!("{c}"), c.to_string()),
            2 => ("String", format!("\"w{c}\""), format!("\"w{c}\"")),
            3 => ("Boolean", (c % 2 == 0).to_string(), (c % 2 == 0).to_string()),
            4 => match pick % 2 {
                0 => ("String | Null", "null".into(), "null".into()),
                _ => ("String | Null", format!("\"o{c}\""), format!("\"o{c}\"")),
            },
            5 => {
                let (lit, text) = inner(c);
                ("Inner", lit, text)
            }
            6 => {
                let ((a, at), (b, bt)) = (inner(c), inner(c + 1));
                ("Inner[]", format!("[{a}, {b}]"), format!("[{at}, {bt}]"))
            }
            7 => {
                let (lit, text) = inner(c);
                ("{ String: Inner }", format!(r#"{{ "z": {lit} }}"#), format!(r#"{{"z": {text}}}"#))
            }
            _ => match pick % 2 {
                0 => ("Inner | Null", "null".into(), "null".into()),
                _ => {
                    let (lit, text) = inner(c);
                    ("Inner | Null", lit, text)
                }
            },
        }
    }
    let mut src = String::from(
        "import { print } from \"std/io\"\ntype Inner = { \"t\": \"n\", \"v\": Int64 } | { \"t\": \"s\", \"v\": String }\n",
    );
    let mut calls = String::new();
    let mut expected: Vec<String> = Vec::new();
    for case in 0..24 {
        let variants = 2 + rand(2);
        let mut shapes = Vec::new();
        for v in 0..variants {
            let fields: Vec<_> = (0..1 + rand(4)).map(|_| field(rand(9), rand(6), rand(50))).collect();
            let decl: String = fields.iter().enumerate().map(|(i, f)| format!(", \"f{i}\": {}", f.0)).collect();
            src.push_str(&format!("type V{case}_{v} = {{ \"k\": \"v{v}\"{decl} }}\n"));
            shapes.push(fields);
        }
        let union: Vec<String> = (0..variants).map(|v| format!("V{case}_{v}")).collect();
        src.push_str(&format!("type S{case} = {}\n", union.join(" | ")));
        for (v, fields) in shapes.iter().enumerate() {
            let entries: String = fields.iter().enumerate().map(|(i, f)| format!(", \"f{i}\": {}", f.1)).collect();
            let lit = format!("{{ \"k\": \"v{v}\"{entries} }}");
            let text: String = fields.iter().enumerate().map(|(i, f)| format!(", \"f{i}\": {}", f.2)).collect();
            let text = format!("{{\"k\": \"v{v}\"{text}}}");
            let s = format!("S{case}");
            let n = format!("{case}_{v}");
            src.push_str(&format!(
                "val tail{n} = (x: Int64): {s} => {lit}\n\
                 val ret{n} = (x: Int64): {s} =>\n  return {lit}\n\
                 val early{n} = (x: Int64): {s} =>\n  if x > 0i64 then\n    return {lit}\n  return {lit}\n\
                 val cond{n} = (x: Int64): {s} =>\n  return if x > 0i64 then {lit} else {lit}\n\
                 val block{n} = (x: Int64): {s} =>\n  return if x > 0i64 then\n    val y = x\n    {lit}\n  else {lit}\n\
                 val arm{n} = (x: Int64): {s} =>\n  match x\n    is 3i64 =>\n      return {lit}\n    else => return {lit}\n\
                 val bound{n} = (x: Int64): {s} =>\n  val b: {s} = {lit}\n  return b\n\
                 val orNull{n} = (x: Int64): {s} | Null =>\n  return {lit}\n\
                 val list{n} = (x: Int64): {s}[] =>\n  return [{lit}]\n\
                 val spread{n} = (x: Int64): {s} =>\n  val base: V{n} = {lit}\n  return {{ ...base, \"k\": \"v{v}\" }}\n\
                 val again{n} = (b: {s}): {s} =>\n  return match b\n    is V{n} => {{ ...b, \"k\": \"v{v}\" }}\n    else => b\n",
            ));
            for form in ["tail", "ret", "early", "cond", "block", "arm", "bound", "orNull", "spread"] {
                calls.push_str(&format!("print({form}{n}(3i64))\n"));
                expected.push(text.clone());
            }
            calls.push_str(&format!("print(list{n}(3i64))\nprint(again{n}(ret{n}(3i64)))\n"));
            expected.push(format!("[{text}]"));
            expected.push(text.clone());
        }
    }
    src.push_str(&calls);
    let got = run(&src);
    assert_eq!(got.len(), expected.len());
    for (i, (g, e)) in got.iter().zip(&expected).enumerate() {
        assert_eq!(g, e, "line {i}");
    }
}

// Replacing the node in a list slot releases the one it held and keeps the list's own checks.
#[test]
fn test_sum_node_replaced_in_a_list() {
    let src = r#"import { print } from "std/io"
import { range, for } from "std/iter"
type S = { "k": "a", "name": String } | { "k": "b", "n": Int32 }
var kept: S[] = [{ "k": "b", "n": 0 }, { "k": "b", "n": 1 }]
range(0, 1000).for(i =>
  kept[i % 2] = { "k": "a", "name": "n${i}" }
)
val held = kept[0]
kept[0] = held
kept[1] = held
print(kept)
kept[2] = held
"#;
    let out = run_expect_err(src);
    assert!(out.contains("array index 2 out of bounds"), "{out}");
}

// Every place an object literal can be written, against every kind of slot that holds a sum, with the
// literal written out, spread from a known variant and chosen by an `if`.
#[test]
fn test_sum_literal_positions_by_slot_type() {
    let plain = r#"{ "state": "closed", "id": 8, "why": "n" }"#;
    let other = r#"{ "state": "closed", "id": 0, "why": "z" }"#;
    let v = r#"{"state": "closed", "id": 8, "why": "n"}"#;
    let slots = [("a", "A"), ("an", "A | Null"), ("as", "A | String"), ("ar", "A | R"), ("ans", "A | Null | String")];
    let cond = format!("if k > 0 then {plain} else {plain}");
    let forms = [("plain", plain), ("spread", r#"{ ...c, "id": 8 }"#), ("cond", cond.as_str())];
    let mut src = format!(
        r#"import {{ print }} from "std/io"
import {{ push }} from "std/array"
import {{ map }} from "std/iter"
type C = {{ "state": "closed", "id": Int32, "why": String }}
type D = {{ "state": "held", "id": Int32 }}
type A = C | D
type R = {{ "id": Int32 }}
val k = 1
val c: C = {plain}
"#
    );
    let mut calls = String::new();
    let mut expected: Vec<String> = Vec::new();
    let mut at: Vec<String> = Vec::new();
    for (s, t) in slots {
        src.push_str(&format!(
            "type W_{s} = {{ \"f\": {t} }}\ntype O_{s} = {{ \"tag\": \"o\", \"inner\": {t} }} | {{ \"tag\": \"e\" }}\nval take_{s} = (v: {t}): Null => print(v)\n"
        ));
        for (form, l) in forms {
            let p = if form == "cond" { format!("({l})") } else { l.to_string() };
            src.push_str(&format!("val ret_{s}_{form} = (): {t} =>\n  return {l}\n"));
            let list = format!("[{v}]");
            let keyed = |key: &str| format!("{{\"{key}\": {v}}}");
            let positions: [(&str, String, Vec<String>); 14] = [
                ("listlit", format!("val x: ({t})[] = [{p}]\n  print(x)"), vec![list.clone()]),
                ("index", format!("val x: ({t})[] = [{other}]\n  x[0] = {l}\n  print(x)"), vec![list.clone()]),
                ("push", format!("val x: ({t})[] = []\n  push(x, {p})\n  print(x)"), vec![list.clone()]),
                ("maplit", format!("val x: {{ String: {t} }} = {{ \"k\": {p} }}\n  print(x)"), vec![keyed("k")]),
                ("mapstore", format!("val x: {{ String: {t} }} = {{}}\n  x[\"k\"] = {l}\n  print(x)"), vec![keyed("k")]),
                ("reclit", format!("val x: W_{s} = {{ \"f\": {p} }}\n  print(x)"), vec![keyed("f")]),
                ("recstore", format!("val x: W_{s} = {{ \"f\": {other} }}\n  x[\"f\"] = {l}\n  print(x)"), vec![keyed("f")]),
                ("var", format!("var x: {t} = {l}\n  print(x)\n  x = {l}\n  print(x)"), vec![v.to_string(), v.to_string()]),
                ("arg", format!("take_{s}({p})"), vec![v.to_string()]),
                ("ret", format!("print(ret_{s}_{form}())"), vec![v.to_string()]),
                ("closure", format!("print([1, 2].map((i: Int32): {t} => {l}))"), vec![format!("[{v}, {v}]")]),
                ("marm", format!("val x: {t} = match k\n    is 1 => {l}\n    else => {l}\n  print(x)"), vec![v.to_string()]),
                ("iarm", format!("val x: {t} = if k > 0 then\n    {l}\n  else\n    {l}\n  print(x)"), vec![v.to_string()]),
                ("nested", format!("val x: O_{s} = {{ \"tag\": \"o\", \"inner\": {p} }}\n  print(x)"), vec![format!("{{\"tag\": \"o\", \"inner\": {v}}}")]),
            ];
            for (position, body, prints) in positions {
                calls.push_str(&format!("val t_{s}_{position}_{form} = (): Null =>\n  {body}\nt_{s}_{position}_{form}()\n"));
                for line in prints {
                    at.push(format!("{t} / {position} / {form}"));
                    expected.push(line);
                }
            }
        }
    }
    src.push_str(&calls);
    let got = run(&src);
    for (i, (g, e)) in got.iter().zip(&expected).enumerate() {
        assert_eq!(g, e, "{}", at[i]);
    }
    assert_eq!(got.len(), expected.len());
}

// A variant field typed as a sum or `Null` is a whole tagged slot of the node, whether the value is
// written as a literal or read from somewhere.
#[test]
fn test_variant_field_holding_a_sum_or_null_has_room_for_it() {
    let out = run(r#"import { print } from "std/io"
import { range, for } from "std/iter"
type C = { "state": "closed", "id": Int32, "why": String }
type D = { "state": "held", "id": Int32 }
type A = C | D
type O = { "tag": "o", "inner": A | Null, "after": String } | { "tag": "e" }
val c: C = { "state": "closed", "id": 8, "why": "n" }
range(0, 200).for(i =>
  val x: O = { "tag": "o", "inner": c, "after": "s${i}" }
  val y: O = { "tag": "o", "inner": { "state": "held", "id": i }, "after": "t${i}" }
  val z: O = { "tag": "o", "inner": null, "after": "u${i}" }
  if i == 199 then
    print(x)
    print(y)
    print(z)
)
"#);
    assert_eq!(
        out,
        [
            r#"{"tag": "o", "inner": {"state": "closed", "id": 8, "why": "n"}, "after": "s199"}"#,
            r#"{"tag": "o", "inner": {"state": "held", "id": 199}, "after": "t199"}"#,
            r#"{"tag": "o", "inner": null, "after": "u199"}"#,
        ]
    );
}

/// A `S | Null` field of a variant is read out of its slot as a fresh reference, which the reader releases.
#[test]
fn test_variant_field_holding_a_sum_or_null_is_read_without_leaking() {
    let got = run(r##"
import { toString } from "std/string"
import { print } from "std/io"
import { push } from "std/array"
import { range, for } from "std/iter"
import { async, await } from "std/async"

type Inner = { "t": "n", "v": Int64 } | { "t": "s", "v": String }
type V = { "k": "v0", "f1": Inner | Null, "f2": Inner }
type W = { "k": "v1", "n": Int32 }
type S = V | W

val mk = (x: Int64): S =>
  return { "k": "v0", "f1": { "t": "s", "v": "s${x}" }, "f2": { "t": "n", "v": x } }
val none = (x: Int64): S =>
  return { "k": "v0", "f1": null, "f2": { "t": "n", "v": x } }
val show = (i: Inner | Null): String =>
  return match i
    is Null => "null"
    else => toString(i)
val take = (b: S): Inner | Null =>
  return match b
    is V => b["f1"]
    else => null
val bound = (b: S): String =>
  match b
    is V =>
      val f = b["f1"]
      val g = b["f1"]
      return "${show(f)} ${show(g)}"
    else => return "w"
val kept = (b: S): (Inner | Null)[] =>
  val out: (Inner | Null)[] = []
  match b
    is V =>
      out.push(b["f1"])
      out.push(b["f1"])
    else => print("w")
  return out
val again = (b: S): S =>
  return match b
    is V => { ...b, "k": "v0" }
    else => b
val narrowed = (b: S): String =>
  match b
    is V =>
      val f = b["f1"]
      match f
        is Null => return "none"
        else => return "${f["t"]} ${f["v"]}"
    else => return "w"
val same = (a: S, b: S): Boolean =>
  return a == b
val all: S[] = []
range(0, 3).for(i =>
  all.push(mk(i))
  all.push(none(i))
)
all.for(s =>
  print(show(take(s)))
  print(bound(s))
  print(kept(s))
  print(again(s))
  print(narrowed(s))
  print(s)
  print(same(s, again(s)))
)
val far = async(() => again(mk(9)))
print(await(far))
"##);
    assert_eq!(got, vec![
        r#"{"t": "s", "v": "s0"}"#,
        r#"{"t": "s", "v": "s0"} {"t": "s", "v": "s0"}"#,
        r#"[{"t": "s", "v": "s0"}, {"t": "s", "v": "s0"}]"#,
        r#"{"k": "v0", "f1": {"t": "s", "v": "s0"}, "f2": {"t": "n", "v": 0}}"#,
        r#"s s0"#,
        r#"{"k": "v0", "f1": {"t": "s", "v": "s0"}, "f2": {"t": "n", "v": 0}}"#,
        r#"true"#,
        r#"null"#,
        r#"null null"#,
        r#"[null, null]"#,
        r#"{"k": "v0", "f1": null, "f2": {"t": "n", "v": 0}}"#,
        r#"none"#,
        r#"{"k": "v0", "f1": null, "f2": {"t": "n", "v": 0}}"#,
        r#"true"#,
        r#"{"t": "s", "v": "s1"}"#,
        r#"{"t": "s", "v": "s1"} {"t": "s", "v": "s1"}"#,
        r#"[{"t": "s", "v": "s1"}, {"t": "s", "v": "s1"}]"#,
        r#"{"k": "v0", "f1": {"t": "s", "v": "s1"}, "f2": {"t": "n", "v": 1}}"#,
        r#"s s1"#,
        r#"{"k": "v0", "f1": {"t": "s", "v": "s1"}, "f2": {"t": "n", "v": 1}}"#,
        r#"true"#,
        r#"null"#,
        r#"null null"#,
        r#"[null, null]"#,
        r#"{"k": "v0", "f1": null, "f2": {"t": "n", "v": 1}}"#,
        r#"none"#,
        r#"{"k": "v0", "f1": null, "f2": {"t": "n", "v": 1}}"#,
        r#"true"#,
        r#"{"t": "s", "v": "s2"}"#,
        r#"{"t": "s", "v": "s2"} {"t": "s", "v": "s2"}"#,
        r#"[{"t": "s", "v": "s2"}, {"t": "s", "v": "s2"}]"#,
        r#"{"k": "v0", "f1": {"t": "s", "v": "s2"}, "f2": {"t": "n", "v": 2}}"#,
        r#"s s2"#,
        r#"{"k": "v0", "f1": {"t": "s", "v": "s2"}, "f2": {"t": "n", "v": 2}}"#,
        r#"true"#,
        r#"null"#,
        r#"null null"#,
        r#"[null, null]"#,
        r#"{"k": "v0", "f1": null, "f2": {"t": "n", "v": 2}}"#,
        r#"none"#,
        r#"{"k": "v0", "f1": null, "f2": {"t": "n", "v": 2}}"#,
        r#"true"#,
        r#"{"k": "v0", "f1": {"t": "s", "v": "s9"}, "f2": {"t": "n", "v": 9}}"#,
    ]);
}

/// Narrowing a union value held as a map to a variant projects a fresh record, whose sum or Null
/// fields the record takes over.
#[test]
fn test_narrowed_variant_of_a_map_held_union_releases_its_sum_fields() {
    let got = run(r##"
import { print } from "std/io"
type Inner = { "t": "n", "v": Int64 } | { "t": "s", "v": String }
type R = { "a": String }
type V = { "k": "v0", "f1": Inner | Null, "r": R | Null, "q": R, "i": Inner, "s": String | Null, "l": Int32[] | Null, "m": { String: Int32 }, "u": R | String }
type W = { "k": "v1", "f1": Inner }
type S = V | W
val mk = (x: Int64): S =>
  return { "k": "v0", "f1": { "t": "s", "v": "s${x}" }, "r": { "a": "r${x}" }, "q": { "a": "q${x}" }, "i": { "t": "n", "v": x }, "s": "w${x}", "l": [1, 2], "m": { "z": 1 }, "u": "u${x}" }
val nulls = (x: Int64): S =>
  return { "k": "v0", "f1": null, "r": null, "q": { "a": "q${x}" }, "i": { "t": "n", "v": x }, "s": null, "l": null, "m": {}, "u": { "a": "uu${x}" } }
val again = (b: S): S =>
  return match b
    is V => { ...b }
    else => b
print(again(mk(3i64)))
print(again(nulls(4i64)))
"##);
    assert_eq!(got, vec![
        r#"{"k": "v0", "f1": {"t": "s", "v": "s3"}, "r": {"a": "r3"}, "q": {"a": "q3"}, "i": {"t": "n", "v": 3}, "s": "w3", "l": [1, 2], "m": {"z": 1}, "u": "u3"}"#,
        r#"{"k": "v0", "f1": null, "r": null, "q": {"a": "q4"}, "i": {"t": "n", "v": 4}, "s": null, "l": null, "m": {}, "u": {"a": "uu4"}}"#,
    ]);
}
