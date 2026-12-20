//! A write must never land silently on a copy (#1036, #1037). A named record type holds exactly its
//! declared fields, so a record of another layout handed to it is converted to a copy: a call whose
//! callee writes through such a parameter is a compile error. A value narrowed out of an `AnyVal` or
//! a union with several records that can match is shared by `val v = value` when `v` is written.

#[allow(unused_imports)]
use super::*;

const HDR: &str = r##"import { print } from "std/io"
import { for } from "std/iter"
type User = { "name": String, "age": Int32 }
type Named = { "name": String }
val rename = (n: Named): Null =>
  n["name"] = "Bob"
  return null
val user: User = { "name": "Al", "age": 3 }
"##;

fn refused(body: &str) {
    let err = run_expect_err(&format!("{HDR}{body}"));
    assert!(err.contains("would not reach"), "expected a lost-write error for:\n{body}\ngot: {err}");
}

#[test]
fn test_write_through_a_copied_named_parameter_is_refused() {
    refused("rename(user)\n");
    refused("user.rename()\n");
    refused("val f = rename\nf(user)\n");
    refused("val viaAlias = (n: Named): Null =>\n  val m = n\n  m[\"name\"] = \"Bob\"\n  return null\nviaAlias(user)\n");
    refused("val viaVar = (n: Named): Null =>\n  var m = n\n  m[\"name\"] = \"Bob\"\n  return null\nviaVar(user)\n");
    refused("val outer = (n: Named): Null =>\n  rename(n)\n  return null\nouter(user)\n");
    refused("val mk = (n: Named): (() => Null) =>\n  return () => rename(n)\nmk(user)\n");
    refused("val rd = (x: Int32, n: Named = user): Null =>\n  n[\"name\"] = \"Bob\"\n  return null\nrd(1)\n");
    refused("val us: User[] = [user]\nus.for(rename)\n");
    refused("val us: User[] = [user]\nus.for(u => rename(u))\n");
    refused("val ru = (x: Named | Null): Null =>\n  if x != null then x[\"name\"] = \"Bob\"\n  return null\nru(user)\n");
    refused("val ru = (x: Named | Int32): Null =>\n  match x\n    is Named => x[\"name\"] = \"Bob\"\n    else => null\n  return null\nru(user)\n");
    refused("val inl = (n: { \"name\": String }): Null =>\n  rename(n)\n  return null\ninl(user)\n");
}

#[test]
fn test_write_through_a_copy_made_after_an_is_test_is_refused() {
    refused("type Opt = { \"name\": String | Null }\nval o: Opt = { \"name\": \"Al\" }\nmatch o\n  is Named => rename(o)\n  else => null\n");
    refused("val u2: User | Int32 = user\nmatch u2\n  is Named => rename(u2)\n  else => null\n");
    refused("val ra = (x: AnyVal): Null =>\n  match x\n    is Named => rename(x)\n    else => null\n  return null\nra(user)\n");
    refused("val ra = (x: AnyVal): Null =>\n  match x\n    is Named =>\n      var v = x\n      v[\"name\"] = \"Bob\"\n    else => null\n  return null\nra(user)\n");
    refused("val ra = (x: AnyVal): Null =>\n  match x\n    is Named =>\n      val l = [x]\n      l[0][\"name\"] = \"Bob\"\n    else => null\n  return null\nra(user)\n");
}

#[test]
fn test_write_through_a_copied_nested_record_or_sum_variant_is_refused() {
    refused("type Team = { \"lead\": User, \"size\": Int32 }\ntype NTeam = { \"lead\": Named }\nval rl = (t: NTeam): Null =>\n  t[\"lead\"][\"name\"] = \"Bob\"\n  return null\nval team: Team = { \"lead\": user, \"size\": 1 }\nrl(team)\n");
    let sum = "type Circle = { \"kind\": \"circle\", \"r\": Int32 }\ntype Sq = { \"kind\": \"sq\", \"s\": Int32 }\ntype Shape = Circle | Sq\nval sh: Shape = { \"kind\": \"circle\", \"r\": 1 }\n";
    refused(&format!("{sum}val grow = (c: Circle): Null =>\n  c[\"r\"] = 99\n  return null\nmatch sh\n  is Circle => grow(sh)\n  else => null\n"));
    refused(&format!("{sum}match sh\n  is Circle =>\n    val v = sh\n    v[\"r\"] = 9\n  else => null\n"));
}

#[test]
fn test_calls_that_lose_no_write_are_accepted() {
    let src = format!(
        r##"{HDR}val read = (n: Named): String => n["name"]
print(read(user))
rename({{ "name": "x", "age": 4 }})
val mkU = (): User => {{ "name": "x", "age": 4 }}
rename(mkU())
val exact: Named = {{ "name": "Al" }}
rename(exact)
print(exact["name"])
val inl = (n: {{ "name": String }}): Null =>
  n["name"] = "Cy"
  return null
inl(user)
print(user["name"])
val anyw = (x: AnyVal): Null =>
  match x
    is Named => x["name"] = "Di"
    else => null
  return null
anyw(user)
print(user["name"])
type Team = {{ "lead": User, "size": Int32 }}
type LTeam = {{ "lead": User }}
val rl = (t: LTeam): Null =>
  t["lead"]["name"] = "Ed"
  return null
val team: Team = {{ "lead": user, "size": 1 }}
rl(team)
print(user["name"])
val copy: Named = user
rename(copy)
print("${{copy["name"]}} ${{user["name"]}}")
"##
    );
    assert_eq!(run(&src), &["Al", "Bob", "Cy", "Di", "Ed", "Bob Ed"]);
}

#[test]
fn test_val_alias_of_a_narrowed_boxed_value_shares_it() {
    let src = r##"import { print } from "std/io"
type User = { "name": String | Null }
type Named = { "name": String }
type Wide = { "name": String, "age": Int32 }
val wd: Wide = { "name": "Al", "age": 1 }
val viaAny = (w: AnyVal): Null =>
  match w
    is Named =>
      val v = w
      v["name"] = "Fy"
      print("${v["name"]} ${w["name"]}")
    else => print("else")
  return null
viaAny(wd)
print(wd["name"])
val several = (w: Wide | User): Null =>
  match w
    is Named =>
      val v = w
      v["name"] = "Hu"
      print("${v["name"]} ${w["name"]}")
    else => print("else")
  return null
several(wd)
print(wd["name"])
val lit: User | Int32 = { "name": "Al" }
match lit
  is Named =>
    val v = lit
    v["name"] = "Bob"
    print("${v["name"]} ${lit["name"]}")
  else => print("else")
"##;
    assert_eq!(run(src), &["Fy Fy", "Fy", "Hu Hu", "Hu", "Bob Bob"]);
}
