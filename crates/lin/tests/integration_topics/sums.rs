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
  match s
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
  if i % 2 == 0 then
    { "k": "c", "r": i }
  else
    { "k": "r", "w": i, "h": 2 }
val area = (s: Shape): Int32 =>
  match s
    is Circle => s["r"] * 3
    is Rect => s["w"] * s["h"]
val shapes: Shape[] = range(0, 10).map(mk)
val local = (n: Int32): Int32 =>
  val built: Shape[] = []
  range(0, n).for(i => push(built, mk(i)))
  var total = 0
  range(0, length(built)).for(i => total = total + area(built[i]))
  total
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
  match s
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
  match s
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
  acc + slots[1]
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
  if i % 2 == 0 then { "k": "c", "r": i * 1.0 } else { "k": "r", "w": i * 1.0, "h": 2.0, "name": "r${i}" }
val area = (s: Shape): Float64 =>
  match s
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
  match t
    is Null => 0
    is Leaf => 1
    is Bin => 1 + size(t["l"]) + size(t["r"])
val sizeNN = (t: Tr): Int32 => size(t)
val f = (t: Tr): Int32 =>
  match t
    is Bin => size(t)
    else => 0
val g = (t: Tr): Int32 =>
  match t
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
  if i % 2 == 0 then { "k": "c", "r": i * 1.0 } else { "k": "r", "w": i * 1.0, "h": 2.0, "name": "r${i}" }
val area = (s: Shape): Float64 =>
  match s
    is Circle => s["r"]
    is Rect => s["w"] * s["h"]
val label = (s: Shape): String =>
  match s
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
  match e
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
fn test_sum_shared_field_name_with_different_types() {
    let output = run(r#"import { print } from "std/io"

type A = { "type": "a", "v": Int32 }
type B = { "type": "b", "v": String }
type C = { "type": "c", "w": Float64, "v": Int64 }
type S = A | B | C

val show = (s: S): String =>
  match s
    has { "v": v } => "v=${v}"
    else => "none"

val x: S = { "type": "a", "v": 42 }
val y: S = { "type": "b", "v": "hi" }
val z: S = { "type": "c", "w": 1.5, "v": 7 }
print(show(x))
print(show(y))
print(show(z))
"#);
    assert_eq!(output, vec!["v=42", "v=hi", "v=7"]);
}

#[test]
fn test_sum_shared_field_same_type_at_different_offsets() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

type A = { "type": "a", "v": Int32 }
type C = { "type": "c", "w": Float64, "v": Int32 }
type S = A | C

val get = (s: S): Int32 => s["v"] + 1

val x: S = { "type": "a", "v": 41 }
val z: S = { "type": "c", "w": 1.5, "v": 99 }
print(toString(get(x)))
print(toString(get(z)))
"#);
    assert_eq!(output, vec!["42", "100"]);
}

#[test]
fn test_sum_shared_field_array_and_recursive_child() {
    let output = run(r#"import { print } from "std/io"
import { toString } from "std/string"

type P = { "type": "p", "v": Int32[] }
type Q = { "type": "q", "v": String }
type R = P | Q
val show = (r: R): String =>
  match r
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
  match t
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
  x
val boxed = (s: S): { "w": Int32 | String } => { "w": s["v"] }
val capt = (s: S): () => Int32 | String =>
  val x = s["v"]
  () => x

val mk = (i: Int32): S =>
  if i % 2 == 0 then { "type": "a", "v": i } else { "type": "b", "v": "s${i}" }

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
  if r == 0 then { "k": "a", "label": if i % 2 == 0 then "L${i}" else null, "n": i }
  else if r == 1 then { "k": "b", "opt": if i % 3 == 0 then null else i, "f": if i % 2 == 0 then 1.5 else null }
  else if r == 2 then { "k": "c", "any": if i % 2 == 0 then ["a${i}", "b"] else if i % 3 == 0 then i else null, "tail": i }
  else { "k": "d", "u": if i % 2 == 0 then 7i64 else "s${i}", "name": "nm${i}" }

val mkF = (i: Int32): F =>
  if i % 2 == 0 then { "k": "e", "fn": (x: Int32) => x + i, "base": i } else { "k": "g", "n": i }

val showF = (f: F): String =>
  match f
    is E => "E ${f["fn"](10)} ${f["base"]}"
    is G => "G ${f["n"]}"

val show = (s: S): String =>
  match s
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
  match r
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
  if d == 0 then { "k": "leaf", "tag": if true then "t" else null, "v": d }
  else { "k": "node", "meta": [d], "l": build(d - 1), "r": if d % 2 == 0 then build(d - 1) else null }
val sum = (t: Tree): Int32 =>
  match t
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

// An un-narrowed read of a tagged field (`f["expected"]` on the whole sum) hands back an owned copy.
#[test]
fn test_sum_tagged_field_read_without_narrowing_is_owned() {
    let out = run(r##"import { print } from "std/io"
import { for } from "std/iter"
import { toJson } from "std/json"
type Pass = { "type": "pass" }
type Fail = { "type": "fail", "message": String, "expected": Int32 | String | Null, "actual": Int32 | String | Null }
type Assertion = Pass | Fail
val mk = (message: String, expected: Int32 | String | Null, actual: Int32 | String | Null): Assertion =>
  { "type": "fail", "message": message, "expected": expected, "actual": actual }
val a = mk("m", 3, "two")
val arr: Assertion[] = [a, { "type": "pass" }]
arr.for(f =>
  print("${toJson(f["expected"])} ${toJson(f["actual"])}")
)
print("${toJson(a["expected"])} ${toJson(a["actual"])}")
val passed: Assertion = { "type": "pass" }
print(toJson(passed["expected"]))
"##);
    assert_eq!(out, vec!["3 \"two\"", "null null", "3 \"two\"", "null"]);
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
  match s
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
  if d == 0 then {{ "k": "leaf", "v": d }}
  else {{ "k": "node", "meta": null, "l": build(d - 1), "r": null }}
val depth = (t: Tree): Int32 =>
  match t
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
  { "type": "success", "value": { "kind": "binop", "op": o, "left": { "kind": "num", "value": a }, "right": { "kind": "num", "value": b } } }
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
  match s
    is A => "A ${s["label"]} ${s["n"]}"
    is B => "B ${s["opt"]} ${s["g"]} ${s["s"]}"
    is W => "W ${s["f"](s["n"])} ${s["tail"]}"
    is P => "P(${show(s["a"])},${show(s["b"])})"
val wrap = (s: S): String =>
  match s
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
  match e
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
  match r
    is Ok => 1
    is Bad => 2
val first = (r: Res): String =>
  match r
    is Ok => "${{r["value"][0]["host"]}}:${{r["value"][1]["port"]}}:${{r["value"].length()}}"
    is Bad => r["error"]
{body}
range(0, 3).for(i =>
  val r = load([{{ "host": "h${{i}}", "port": i }}, {{ "host": "k", "port": i + 10 }}])
  val t = tag(r)
  print("${{t}} ${{first(r)}}")
)
"#);
    let construct = prog(r#"val load = (raw: AnyVal): Res =>
  val cfg = mk(raw)
  val c = check(cfg)
  if c == 0 then
    { "type": "success", "value": cfg }
  else
    { "type": "failure", "error": "bad" }"#);
    let projector = prog(r#"val load = (raw: AnyVal): Res =>
  val cfg = mk(raw)
  { "type": "success", "value": cfg }"#);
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
  if d <= 0 then { "k": "num", "v": 1 }
  else if d % 5 == 0 then { "k": "neg", "x": build(d - 1) }
  else { "k": "add", "l": build(d - 1), "r": build(d - 1) }
val evalOp = (e: Op): Int64 =>
  match e
    is Neg => 0 - eval(e["x"])
    is Add => eval(e["l"]) + eval(e["r"])
val eval = (e: Ex): Int64 =>
  match e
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
  match o
    is Null => 0
    else => evalOp(o)
val pick = (e: Ex): Op | Null =>
  match e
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
  if d == 0 then { "kind": "num", "value": 1 } else { "kind": "bin", "left": mk(d - 1), "right": mk(d - 1) }
val ev = (e: Ast): Int32 =>
  match e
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
  if d == 0 then { "kind": "num", "value": 1 } else { "kind": "bin", "l": mkAst(d - 1), "r": mkAst(d - 1) }
val ev = (e: Ast): Int32 =>
  match e
    is Num => e["value"]
    is Bin => ev(e["l"]) + ev(e["r"])
val showPQ = (x: PQ): String =>
  match x
    is P => "P${x["x"]}"
    is Q => "Q${x["y"]}"
val use = (m: Mix): String =>
  match m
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
  if d == 0 then { "k": "leaf", "v": 1 } else { "k": "node", "l": build(d - 1), "r": build(d - 1), "v": d }
val total = (a: Tr, acc: Int32): Int32 =>
  match a
    is Leaf => acc + a["v"]
    else => total(a["r"], total(a["l"], acc + a["v"]))
val lastLeaf = (a: Tr, acc: Tr | Null): Tr | Null =>
  match a
    is Leaf => a
    else => lastLeaf(a["r"], lastLeaf(a["l"], a))
val firstSeen = (a: Tr, acc: Tr | Null): Tr | Null =>
  match a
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
  if s == "bad" then { "type": "error", "message": "boom ${s}" } else { "x": 1, "name": s }
val g = (s: String): String | Error =>
  val r = f(s)
  if r is Error then r else r["name"]
val show = (r: P | Error): String =>
  match r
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
    match x
      is Nil => 0
      is Cons => 1 + lenL(x["rest"])
  lenL(q)
print(f(mk(5)))
val h = (q: Cons): Int32 =>
  val lenL = (x: L): Int32 =>
    match x
      is Nil => 0
      is Cons => 1 + lenL(x["rest"])
  1 + lenL(q["rest"])
print(h({ "k": "cons", "v": 1, "rest": mk(3) }))
val h2 = (q: L): Int32 =>
  val lenL = (x: L): Int32 =>
    match x
      is Nil => 0
      is Cons => 1 + lenL(x["rest"])
  match q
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
