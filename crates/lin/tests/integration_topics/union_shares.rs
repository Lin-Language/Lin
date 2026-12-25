//! A record put into a union with a member of its own type is stored by pointer, whatever the union's
//! other members are.

use super::*;

const PRELUDE: &str = r#"import { print } from "std/io"
import { toString } from "std/string"
import { toJson } from "std/json"
import { push } from "std/array"
import { keys, values } from "std/object"
import { for } from "std/iter"
type SM = { String: String }
type User = { "name": String }
"#;

const UNIONS: [&str; 6] = [
    "SM | User",
    "User | SM",
    "User | Int32",
    "User | String",
    r#"{ "name": String, "age": Int32 } | User"#,
    "AnyVal",
];

// `(how the union `t` is built from `u`, how it is read back)`
const ROUTES: [(&str, &str); 9] = [
    ("val t: U = u", "t"),
    ("var t: U = u", "t"),
    ("val k = \"a\"\n  val t: { String: U } = { [k]: u }", "t[\"a\"]"),
    ("val t: U[] = [u]", "t[0]"),
    ("var t: U[] = []\n  t.push(u)", "t[0]"),
    ("var t: [Int32, U] = [1, u]", "t[1]"),
    ("val t: { \"f\": U } = { \"f\": u }", "t[\"f\"]"),
    ("val t = idN(u)", "t"),
    ("val t: U = if true then u else u", "t"),
];

#[test]
fn test_a_write_on_either_side_of_a_union_is_read_from_both() {
    let mut source = PRELUDE.to_string();
    let mut expected = Vec::new();
    for (i, union) in UNIONS.iter().enumerate() {
        source += &format!("type U{i} = {union}\nval id{i} = (x: User): U{i} => x\n");
        for (j, (make, read)) in ROUTES.iter().enumerate() {
            let make = make.replace("U[", &format!("U{i}[")).replace(": U ", &format!(": U{i} ")).replace(" U }", &format!(" U{i} }}")).replace(", U]", &format!(", U{i}]")).replace("idN", &format!("id{i}"));
            let write = if *union == "AnyVal" { "g[\"name\"] = \"q\"" } else { "if g is User then g[\"name\"] = \"q\"" };
            source += &format!(
                r#"val case{i}_{j} = (): Null =>
  val u: User = {{ "name": "a" }}
  {make}
  u["name"] = "z"
  val g = {read}
  val before = g.toString()
  {write}
  print("${{before}} ${{u["name"]}} ${{g.toString()}}")
  return null
case{i}_{j}()
"#
            );
            expected.push(r#"{"name": "z"} q {"name": "q"}"#.to_string());
        }
    }
    assert_eq!(run(&source), expected);
    if let Some(out) = run_asan_case(&source, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_a_shared_record_reads_as_a_map() {
    let source = format!(
        "{PRELUDE}{}",
        r#"type SU = SM | User
val show = (t: SU): Null =>
  if t is SM then
    print(t.keys())
    print(t.values())
    t.keys().for(k => print("${k}=${t[k]}"))
    val own: SM = { ...t }
    own["extra"] = "w"
    print(own)
    val same: SM = { "name": "z" }
    print(t == same)
    print(t.toString())
    print(t.toJson())
  return null
val u: User = { "name": "a" }
val t: SU = u
u["name"] = "z"
show(t)
print(u)
"#
    );
    let expected = [
        r#"["name"]"#,
        r#"["z"]"#,
        "name=z",
        r#"{"name": "z", "extra": "w"}"#,
        "true",
        r#"{"name": "z"}"#,
        r#"{"name":"z"}"#,
        r#"{"name": "z"}"#,
    ];
    assert_eq!(run(&source), expected);
    if let Some(out) = run_asan_case(&source, true, true) {
        assert_eq!(out, expected);
    }
}

#[test]
fn test_a_write_to_a_shared_record_read_as_a_map_faults() {
    let writes = [
        "t[\"name\"] = \"w\"",
        "t[\"extra\"] = \"w\"",
    ];
    for write in writes {
        let err = run_expecting_fault(&format!(
            "{PRELUDE}type SU = SM | User\nval w = (t: SU): Null =>\n  if t is SM then\n    {write}\n  return null\nval u: User = {{ \"name\": \"a\" }}\nw(u)\n"
        ));
        assert!(err.contains("copied to be read as a map"), "{write}: {err}");
    }
}

// #1303, #1253: an annotated destructuring converts its value as an annotated `val` does, so a write
// through a name of a wider type cannot reach the narrower value.
#[test]
fn test_annotated_destructuring_to_wider_types_copies_like_a_val() {
    assert_union_case(
        r##"import { print } from "std/io"
type Q = { "t": "q" }
type N = { "t": "p", "k": UN | Null, "n": Int32 }
type UN = N | Q
type W = { "t": "p", "k": UW | Null, "n": Int32 | String }
type UW = W | Q
type E = NE | L
type NE = { "k": "n", "v": Int32, "one": E | Null }
type L = { "k": "l", "v": Int32 }
type WE = WNE | WL
type WNE = { "k": "n", "v": Int32 | String, "one": WE | Null }
type WL = { "k": "l", "v": Int32 | String }
val num = (e: E): Int32 => if e is L then e["v"] + 1 else 0
val leaf: E = { "k": "l", "v": 5 }
val a: N = { "t": "p", "k": null, "n": 5 }
val obj: { "a": N } = { "a": a }
val { "a": w1 }: { "a": W } = obj
w1["n"] = "boom"
val tup: [N, Int32] = [a, 1]
val [w2, i]: [W, Int32] = tup
w2["n"] = "boom"
val deep: { "o": { "a": N } } = { "o": { "a": a } }
val { "o": { "a": w3 } }: { "o": { "a": W } } = deep
w3["n"] = "boom"
val two: { "a": N, "b": Int32 } = { "a": a, "b": 1 }
val { "b": b, ...rest }: { "a": W, "b": Int32 } = two
val w4 = rest["a"]
w4["n"] = "boom"
val es: { "e": E } = { "e": leaf }
val { "e": w5 }: { "e": WE } = es
if w5 is WL then w5["v"] = "changed text here"
val et: [E, Int32] = [leaf, 1]
val [w6, j]: [WE, Int32] = et
if w6 is WL then w6["v"] = "changed text here"
val f = (): Null =>
  val { "a": w }: { "a": W } = obj
  w["n"] = "boom"
  print("${w}")
f()
print("${a["n"] + 1} ${obj} ${num(leaf)} ${w1["n"]} ${w2["n"]} ${w3["n"]} ${w4["n"]} ${b} ${i} ${j}")
"##,
        &[
            r#"{"t": "p", "k": null, "n": "boom"}"#,
            r#"6 {"a": {"t": "p", "k": null, "n": 5}} 6 boom boom boom boom 1 1 1"#,
        ],
    );
}

#[test]
fn test_annotated_destructuring_to_the_same_types_shares() {
    assert_union_case(
        r##"import { print } from "std/io"
import { push } from "std/array"
type N = { "n": Int32 }
val a: N = { "n": 5 }
val xs: Int32[] = [1]
val s: { "a": N, "xs": Int32[], "more": Int32 } = { "a": a, "xs": xs, "more": 0 }
val { "a": x, "xs": ys }: { "a": N, "xs": Int32[] } = s
x["n"] = 9
ys.push(2)
val t: [N, Int32[]] = [a, xs]
val [y, zs]: [N, Int32[]] = t
zs.push(3)
print("${a} ${xs} ${y}")
"##,
        &[r#"{"n": 9} [1, 2, 3] {"n": 9}"#],
    );
}
