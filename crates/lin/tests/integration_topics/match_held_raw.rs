//! `is` in a `match` arm over a value held as a raw record pointer while its type is a union (#1195).

use super::*;

#[test]
fn test_match_is_over_a_record_bound_to_a_union() {
    for decl in ["val u", "var u"] {
        for (pre, value) in [("", r#"{ "a": 1 }"#), ("  val p: P = { \"a\": 1 }\n", "p")] {
            for other in ["Null", "String", "Q"] {
                let source = format!(
                    r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
type P = {{ "a": Int32 }}
type Q = {{ "q": String }}
val setA = (x: P): Null =>
  x["a"] = 9
  return null
val go = (): Null =>
{pre}  {decl}: P | {other} = {value}
  match u
    is P => print("arm")
    else => print("else")
  match u
    is {other} => print("other")
    else => print("arm")
  match u
    is P when true => print("guarded")
    else => print("else")
  print(if u is P then "if" else "else")
  val w = {{ "f": u }}
  match w
    is {{ "f": P }} => print("nested")
    else => print("else")
  match u
    has {{ "a" }} => print("has")
    else => print("else")
  match u
    is P => setA(u)
    else => print("else")
  return print(u.toString())
go()
"#
                );
                let expected = ["arm", "arm", "guarded", "if", "nested", "has", r#"{"a": 9}"#];
                assert_eq!(run(&source), expected, "{decl} {other} {value}");
                if let Some(out) = run_asan_case(&source, true, true) {
                    assert_eq!(out, expected, "{decl} {other} {value}");
                }
            }
        }
    }
}

#[test]
fn test_match_is_at_the_top_level() {
    let source = r#"import { print } from "std/io"
type P = { "a": Int32 }
val u: P | Null = { "a": 1 }
print(match u
  is P => "arm"
  else => "else")
"#;
    assert_eq!(run(source), ["arm"]);
}
