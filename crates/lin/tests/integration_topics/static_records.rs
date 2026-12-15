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
  out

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
