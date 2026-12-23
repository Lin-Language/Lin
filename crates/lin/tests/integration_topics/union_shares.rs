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
