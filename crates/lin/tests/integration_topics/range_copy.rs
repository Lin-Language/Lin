use super::*;

/// Build `source`, returning its unoptimised IR when asked for, and what running it prints.
fn built_and_run(source: &str, copies: bool, want_ir: bool) -> (String, std::process::Output) {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src = ws.join(format!("target/lin_test_range_{id}.lin"));
    let bin = ws.join(format!("target/lin_test_range_{id}"));
    std::fs::write(&src, source).unwrap();
    let build = |lowered: bool| {
        let mut command = lin_cmd();
        if lowered {
            command.env("LIN_NO_OPT", "1").env("LIN_EMIT_IR", "1");
        }
        if !copies {
            command.env("LIN_NO_RANGE_COPY", "1");
        }
        let out = command.env("LIN_BUILD_CACHE", "0").args(["build", src.to_str().unwrap(), "-o", bin.to_str().unwrap()]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    let mut ir = String::new();
    if want_ir {
        build(true);
        ir = std::fs::read_to_string(format!("{}.ll", bin.display())).unwrap();
        let _ = std::fs::remove_file(format!("{}.ll", bin.display()));
    }
    build(false);
    let run = std::process::Command::new(&bin).output().unwrap();
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&bin);
    (ir, run)
}

fn stdout(run: &std::process::Output) -> String {
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    String::from_utf8_lossy(&run.stdout).into_owned()
}

/// `output` without the numbers in the names of the programs its fault messages point into.
fn unnamed(output: &str) -> String {
    let mut parts = output.split("lin_test_range_");
    let first = parts.next().unwrap_or_default().to_string();
    parts.fold(first, |all, rest| all + "lin_test_range" + rest.trim_start_matches(|c: char| c.is_ascii_digit()))
}

/// Whether the loop of `function` was copied behind a check of its range.
fn copied(ir: &str, function: &str) -> bool {
    let at = ir.lines().position(|l| l.starts_with("define") && l.contains(&format!("@{function}"))).unwrap_or_else(|| panic!("no {function}:\n{ir}"));
    ir.lines().skip(at).take_while(|l| *l != "}").any(|l| l.contains("range_ok"))
}

// A range which does not fit its list runs the loop as written: it faults at the same index, and the
// writes before the fault stay, here in a shared list read after the fault is caught.
#[test]
fn test_range_copy_fault_keeps_its_index_and_the_earlier_writes() {
    let source = r#"
import { arrayAllocateFilled } from "std/array"
import { async, await, shared, withLock } from "std/async"
import { print } from "std/io"
import { for, range } from "std/iter"

val fill = (table: Int32[], from: Int32, to: Int32): Null =>
  range(from, to).for(i => table[i] = 7)

val offset = (table: Int32[], row: Int32, count: Int32): Null =>
  range(0, count).for(i => table[row + i] = 7)

val copy = (table: Int32[], from: Int32[], count: Int32): Null =>
  range(0, count).for(i => table[i] = from[i])

val attempt = (change: (Int32[]) => Null): Null =>
  val box = shared(arrayAllocateFilled(6, 0))
  val result = await(async(() => box.withLock(change)))
  if result is Error then
    print(result["message"])
  box.withLock(table => print("${table}"))

attempt(table => fill(table, 2, 9))
attempt(table => fill(table, -2, 3))
attempt(table => offset(table, 3, 2000000000))
attempt(table => offset(table, -1, 3))
attempt(table => copy(table, [1, 2, 3], 5))
attempt(table => fill(table, 1, 5))
"#;
    let (ir, run) = built_and_run(source, true, true);
    for function in ["fill", "offset", "copy"] {
        assert!(copied(&ir, function), "{function} is not copied:\n{ir}");
    }
    let (_, plain) = built_and_run(source, false, false);
    let (out, expected) = (stdout(&run), stdout(&plain));
    assert_eq!(unnamed(&out), unnamed(&expected));
    for line in ["index 6 ", "index -2 ", "index -1 ", "index 3 ", "[0, 0, 7, 7, 7, 7]", "[1, 2, 3, 0, 0, 0]", "[0, 7, 7, 7, 7, 0]"] {
        assert!(out.contains(line), "no `{line}` in:\n{out}");
    }
}

// An empty range never faults, whatever its bounds; the check overflows for none of them; and an
// index whose parts wrap but whose value is in the list takes the unchecked copy to the same element.
#[test]
fn test_range_copy_bounds_at_the_ends_of_the_integers() {
    let source = r#"
import { arrayAllocateFilled } from "std/array"
import { print } from "std/io"
import { for, range } from "std/iter"

val fill = (table: Int32[], from: Int32, to: Int32): Null =>
  range(from, to).for(i => table[i] = table[i] + 1)

val shifted = (table: Int32[], add: Int32, take: Int32, count: Int32): Null =>
  range(0, count).for(i => table[i + add - take] = table[i + add - take] + 10)

val table = arrayAllocateFilled(4, 0)
fill(table, 100, 50)
fill(table, -5, -5)
fill(table, 2147483647, -2147483647)
fill(table, 2147483647, 2147483647)
shifted(table, 2147483647, -2147483647, 0)
shifted(table, -2147483647, 2147483647, -5)
shifted(table, 2147483647, 2147483646, 3)
shifted(table, -2147483647, -2147483647, 4)
print("${table}")
"#;
    let (ir, run) = built_and_run(source, true, true);
    assert!(copied(&ir, "fill") && copied(&ir, "shifted"), "{ir}");
    assert_eq!(stdout(&run), "[10, 20, 20, 20]\n");
}

// A write to a frozen list takes the loop as written, which refuses it; reading one does not.
#[test]
fn test_range_copy_refuses_to_write_a_frozen_list() {
    let source = |last: &str| {
        format!(
            r#"
import {{ arrayAllocateFilled }} from "std/array"
import {{ frozen }} from "std/async"
import {{ print }} from "std/io"
import {{ for, range, reduce }} from "std/iter"

val fill = (table: UInt8[], count: Int32): Null =>
  range(0, count).for(i => table[i] = 1u8)

val total = (table: UInt8[], count: Int32): Int32 =>
  range(0, count).reduce(0, (sum, i) => sum + table[i])

val open = arrayAllocateFilled(100, 2u8)
val shut = frozen(arrayAllocateFilled(100, 3u8))
fill(open, 100)
fill(shut, 0)
print("${{total(open, 100)}} ${{total(shut, 100)}}")
{last}
"#
        )
    };
    let (ir, run) = built_and_run(&source("fill(shut, 100)"), true, true);
    assert!(copied(&ir, "fill") && copied(&ir, "total"), "{ir}");
    let (_, plain) = built_and_run(&source("fill(shut, 100)"), false, false);
    assert!(!run.status.success() && !plain.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout), "100 300\n");
    assert_eq!(unnamed(&String::from_utf8_lossy(&run.stderr)), unnamed(&String::from_utf8_lossy(&plain.stderr)));
}

// Short and long rows of one-byte and wider elements, and values carried out of the loop, give what
// the loop as written gives.
#[test]
fn test_range_copy_agrees_with_the_loop_as_written() {
    let source = r#"
import { arrayAllocateFilled } from "std/array"
import { print } from "std/io"
import { for, range, reduce } from "std/iter"
import { toUInt8 } from "std/number"

val low = (table: UInt8[], row: Int32, count: Int32, value: UInt8): Null =>
  range(row, row + count).for(i =>
    table[i] = if table[i] < value then table[i] else value
  )

val total = (table: UInt8[], row: Int32, count: Int32): Int32 =>
  range(0, count).reduce(0, (sum, i) => sum + table[row + i])

val last = (table: UInt8[], row: Int32, count: Int32): Int32 =>
  var seen = -1
  range(row, row + count).for(i => seen = table[i] + i)
  return seen

val table: UInt8[] = arrayAllocateFilled(3000, 200u8)
range(0, 3000).for(i => table[i] = toUInt8(i % 251))
[0, 1, 3, 4, 7, 8, 15, 16, 17, 24, 31, 32, 63, 64, 65, 127, 128, 129, 1000].for(n =>
  low(table, n + 5, n, toUInt8(n % 251))
  print("${n} ${total(table, n + 5, n)} ${total(table, 0, 3000)} ${last(table, 7, n)}")
)
"#;
    let (ir, run) = built_and_run(source, true, true);
    for function in ["low", "total", "last"] {
        assert!(copied(&ir, function), "{function} is not copied:\n{ir}");
    }
    let (_, plain) = built_and_run(source, false, false);
    assert_eq!(stdout(&run), stdout(&plain));
}

// A loop which could change a list, or which indexes it by more than the counter and something
// fixed, keeps its checks on every turn.
#[test]
fn test_range_copy_leaves_loops_which_may_change_a_list() {
    let source = r#"
import { arrayAllocateFilled, length, push } from "std/array"
import { print } from "std/io"
import { for, range } from "std/iter"

val grows = (table: Int32[], other: Int32[], count: Int32): Null =>
  range(0, count).for(i =>
    table[i] = 1
    other.push(i)
  )

val called = (table: Int32[], count: Int32): Null =>
  range(0, count).for(i =>
    table[i] = 1
    print("${i}")
  )

val swapped = (table: Int32[], spare: Int32[], count: Int32): Int32 =>
  var held = table
  range(0, count).for(i =>
    held[i] = i
    held = spare
  )
  return length(held)

val scattered = (table: Int32[], order: Int32[], count: Int32): Null =>
  range(0, count).for(i => table[order[i]] = i)

val doubled = (table: Int32[], count: Int32): Null =>
  range(0, count).for(i => table[i + i] = i)

val table = arrayAllocateFilled(8, 0)
grows(table, [], 4)
called(table, 2)
print("${swapped(table, arrayAllocateFilled(9, 0), 4)}")
scattered(table, [3, 2, 1, 0], 4)
doubled(table, 4)
print("${table}")
"#;
    let (ir, run) = built_and_run(source, true, true);
    for function in ["grows", "called", "swapped", "scattered", "doubled"] {
        assert!(!copied(&ir, function), "{function} is copied:\n{ir}");
    }
    assert_eq!(stdout(&run), "0\n1\n9\n[0, 2, 1, 0, 2, 0, 3, 0]\n");
}

// A field of a record which may be null, read only where the loop has tested it, is not read ahead of
// the loop.
#[test]
fn test_range_copy_reads_no_field_ahead_of_the_test_which_guards_it() {
    let source = r#"
import { arrayAllocateFilled } from "std/array"
import { print } from "std/io"
import { for, range } from "std/iter"

type Holder = { "values": Int32[], "name": String }

val fill = (holder: Holder | Null, count: Int32): Null =>
  range(0, count).for(i =>
    if holder != null then
      holder["values"][i] = i
  )

fill(null, 4)
val holder: Holder = { "values": arrayAllocateFilled(4, 0), "name": "a" }
fill(holder, 4)
print("${holder["values"]}")
"#;
    let (_, run) = built_and_run(source, true, false);
    assert_eq!(stdout(&run), "[0, 1, 2, 3]\n");
}

// Checking a range is no more a use of a list than reading it: a module-level literal which is only
// read and written by element keeps its static storage.
#[test]
fn test_range_copy_leaves_a_static_list_static() {
    let source = r#"
import { print } from "std/io"
import { for, range } from "std/iter"

val table: Int32[] = [1, 2, 3, 4]
range(0, 4).for(i => table[i] = table[i] * 2)
print("${table[3]}")
"#;
    let (ir, run) = built_and_run(source, true, true);
    assert!(ir.contains("range_ok"), "{ir}");
    assert!(ir.contains("__static_arr_") && !ir.contains("call nonnull align 8 dereferenceable(32) ptr @lin_flat_array_alloc_i32"), "{ir}");
    assert_eq!(stdout(&run), "8\n");
}

// The checks read a list, and the field which holds it, ahead of the loop. A function called before
// the module `val` it reads is initialised finds it null, and reads nothing where the loop has no
// turns or never reaches the access.
#[test]
fn test_range_copy_reads_nothing_of_a_val_not_yet_initialised() {
    let source = r#"
import { length } from "std/array"
import { args, print } from "std/io"
import { for, range } from "std/iter"

type Holder = { "values": Int32[], "name": String }

val early = (n: Int32): Null =>
  listed(n)
  held(n)
  passed(n)

val never = (n: Int32): Null =>
  guarded(n, n > 0)
  guardedHeld(n, n > 0)

val none = length(args())
early(none)
never(none + 3)
print("first")

val table: Int32[] = [1, 2, 3]
val holder: Holder = { "values": [1, 2, 3], "name": "a" }

val listed = (n: Int32): Null =>
  range(0, n).for(i => table[i] = i)

val held = (n: Int32): Null =>
  range(0, n).for(i => holder["values"][i] = i)

val fill = (into: Holder, n: Int32): Null =>
  range(0, n).for(i => into["values"][i] = i + 1)

val passed = (n: Int32): Null => fill(holder, n)

val guarded = (n: Int32, open: Boolean): Null =>
  range(0, n).for(i =>
    if !open then
      table[i] = i
  )

val guardedHeld = (n: Int32, open: Boolean): Null =>
  range(0, n).for(i =>
    if !open then
      holder["values"][i] = i
  )

listed(2)
held(2)
never(3)
print("${table} ${holder}")
"#;
    let (ir, run) = built_and_run(source, true, true);
    assert!(ir.contains("range_ok"), "{ir}");
    assert_eq!(stdout(&run), "first\n[0, 1, 3] {\"values\": [0, 1, 3], \"name\": \"a\"}\n");
}
