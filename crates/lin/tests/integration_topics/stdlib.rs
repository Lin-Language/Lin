//! Standard library module behaviour.

#[allow(unused_imports)]
use super::*;

#[test]
fn test_generic_specialised_across_modules_calls_overloaded_sibling() {
    let proj = TempProject::new("generic_overload_sibling", &[
        (
            "lib.lin",
            "import { length } from \"std/array\"\n\
             export val tag = (x: Int32): Int32 => x + 1\n\
             export val tag = (x: String): Int32 => 7\n\
             export val tag = <T>(xs: T[]): Int32 => xs.length\n\
             val hid = (x: Int32): Int32 => x * 2\n\
             val hid = (x: String): String => x\n\
             export val viaTag = <T>(xs: T[], v: String): Int32 => tag(v) + tag(3) + tag(xs) + hid(4)\n",
        ),
        (
            "mid.lin",
            "import { tag } from \"./lib\"\n\
             export val viaImp = <T>(xs: T[]): Int32 => tag(xs) + tag(\"z\") + tag(10)\n",
        ),
    ]);
    let main = format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ viaTag }} from "{}"
import {{ viaImp }} from "{}"
print(toString(viaTag([1, 2], "a")))
print(toString(viaImp(["a", "b", "c"])))
"#,
        proj.path("lib"),
        proj.path("mid")
    );
    assert_eq!(run(&main), vec!["21", "21"]);
}

#[test]
fn test_generic_specialised_across_modules_calls_generic_and_anon_record_overload_members() {
    let proj = TempProject::new("generic_overload_members", &[(
        "lib.lin",
        "val ident = <T>(x: T, n: Int32): T => x\n\
         val ident = (x: String): String => \"${x}!\"\n\
         val rd = (o: { \"a\": Int32 }): Int32 => o[\"a\"]\n\
         val rd = (s: String): Int32 => 100\n\
         export val viaIdent = <T>(xs: T[], v: T): T => ident(v, 1)\n\
         export val viaRd = <T>(xs: T[]): Int32 => rd({ \"a\": 3, \"b\": 9 }) + rd(\"x\")\n",
    )]);
    let main = format!(
        r#"import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ viaIdent, viaRd }} from "{}"
print(toString(viaIdent([1, 2], 41)))
print(viaIdent(["a"], "s"))
print(toString(viaRd(["a"])))
"#,
        proj.path("lib")
    );
    assert_eq!(run(&main), vec!["41", "s", "103"]);
}

/// Serialising an array through `tagged_to_json` (yaml, jq, fs writeJson, template) releases the element box `lin_array_get_tagged` hands out.
#[test]
fn test_array_to_json_serialisation_releases_its_element_boxes() {
    let src = r##"import { print } from "std/io"
import { toString } from "std/string"
import { stringifyAll } from "std/yaml"
import { jq } from "std/jq"
print(stringifyAll([{ "a": 1 }, { "b": 2 }]))
val data = { "users": [{ "name": "Ada" }, { "name": "Bob" }] }
print(toString(jq(data, ".users[] | .name")))
print(stringifyAll([[1.5, 2.5, 3.5]]))
"##;
    if let Some(output) = run_asan_case(src, true, true) {
        assert_eq!(output.join("\n"), "---\na: 1\n---\nb: 2\n\n[\"Ada\", \"Bob\"]\n---\n- 1.5\n- 2.5\n- 3.5\n");
    }
}
