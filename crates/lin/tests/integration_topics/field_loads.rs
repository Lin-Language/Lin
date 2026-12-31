use super::*;

fn optimised_ir(source: &str) -> String {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_field_loads_{id}.lin"));
    let bin_path = scratch(&format!("field_loads_{id}"));
    fs::write(&src_path, source).unwrap();
    let out = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
        .env_remove("LIN_SANITIZE")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin");
    let _ = fs::remove_file(&src_path);
    assert!(out.status.success(), "compilation failed:\n{}", String::from_utf8_lossy(&out.stderr));
    let ll = fs::read_to_string(bin_path.with_extension("ll")).expect("LLVM IR not emitted");
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(bin_path.with_extension("ll"));
    ll
}

// A store into a list of numbers cannot change a record's field, so a loop reading a list through a
// record keeps the list and its header: the fill below is one `memset`.
#[test]
fn test_a_list_read_through_a_record_is_not_read_again_after_a_store_into_it() {
    let source = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, for, reduce } from "std/iter"
import { arrayAllocateFilled } from "std/array"

type Table = { "marks": UInt8[] }

val clear = (table: Table, count: Int32): Null =>
  range(0, count).for(i => table["marks"][i] = 7u8)

val table: Table = { "marks": arrayAllocateFilled(100000, 0u8) }
clear(table, 90000)
print(toString(table["marks"].reduce(0, (sum: Int32, mark) => sum + mark)))
"#;
    assert!(optimised_ir(source).contains("call void @llvm.memset"), "the list is read again on every turn");
    assert_eq!(run(source), vec!["630000"]);
}

// Writes of the field itself, between stores into the list it holds, through the same name and through
// another one.
#[test]
fn test_a_record_field_replaced_in_a_loop_which_stores_into_its_list_is_read_again() {
    let source = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, for, reduce, map } from "std/iter"

type Cursor = { "into": Int32[], "at": Int32 }

val write = (cursor: Cursor, other: Cursor, second: Int32[], count: Int32): Null =>
  range(0, count).for(i =>
    cursor["into"][cursor["at"]] = i
    cursor["at"] = cursor["at"] + 1
    if i == 4 then
      other["into"] = second
      other["at"] = 0
  )

val first = range(0, 10).map(_ => 0)
val second = range(0, 10).map(_ => 0)
val cursor: Cursor = { "into": first, "at": 0 }
write(cursor, cursor, second, 8)
val show = (list: Int32[]): String => list.reduce("", (text: String, x) => "${text}${x};")
print(show(first))
print(show(second))
print(toString(cursor["at"]))
"#;
    assert_eq!(run(source), vec!["0;1;2;3;4;0;0;0;0;0;", "5;6;7;0;0;0;0;0;0;0;", "3"]);
}

// A record stored inline in its list: a write of its field reaches a read through a name taken before.
#[test]
fn test_a_field_of_a_record_in_a_list_written_between_stores_of_numbers_is_read_again() {
    let source = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map } from "std/iter"

type Cell = { "count": Int32, "limit": Int32 }

val fill = (cells: Cell[], into: Int32[]): Null =>
  val watched = cells[1]
  range(0, 8).for(i =>
    into[i] = watched["count"]
    cells[i % 2]["count"] = cells[i % 2]["count"] + 10
  )

val cells: Cell[] = range(0, 2).map(i => { "count": i, "limit": 8 })
val into = range(0, 8).map(_ => 0)
fill(cells, into)
into.for(x => print(toString(x)))
"#;
    assert_eq!(run(source), vec!["1", "1", "11", "11", "21", "21", "31", "31"]);
}
