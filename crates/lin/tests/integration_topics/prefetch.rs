//! Cache hints for reads at loaded addresses (`lin_ir::record_prefetch`): a hint must not change what a
//! program does, whatever the loop does to the lists while it runs.

use super::*;

fn emitted_ir(source: &str) -> String {
    let ws = workspace_root();
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let src_path = ws.join(format!("target/lin_test_hints_{id}.lin"));
    let bin_path = scratch(&format!("hints_{id}"));
    fs::write(&src_path, source).unwrap();
    let out = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_EMIT_IR", "1")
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

/// The number of hints computed from loaded indices in the IR of `source`, and its output.
fn indirect_hints(source: &str) -> (usize, Vec<String>) {
    let ir = emitted_ir(source);
    let hints = ir.lines().filter(|l| l.contains("call void @llvm.prefetch") && l.contains("%hint_p")).count();
    (hints, run(source))
}

#[test]
fn test_a_loop_of_loops_reads_ahead_the_elements_its_later_turns_name() {
    // `from` holds indices outside `table`, which the program skips: reading ahead must too.
    let (hints, out) = indirect_hints(
        r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map } from "std/iter"

type Row = { "start": Int32[], "to": Int32[] }

val walk = (from: Int32[], table: Int32[], rows: Row[], level: Int32[]): Int64 =>
  var sum = 0i64
  range(0, 4000).for(i =>
    val at = from[i]
    if at >= 0 && at < 100000 then
      val row = rows[level[i]]
      range(row["start"][at % 4], row["start"][at % 4 + 1]).for(k =>
        sum = sum + row["to"][k]
      )
      sum = sum + table[at]
  )
  return sum

val from = range(0, 4000).map(i => if i % 7 == 0 then -3 else if i % 11 == 0 then 2000000000 else i * 37 % 100000)
val table = range(0, 100000).map(i => i % 13)
val rows: Row[] = range(0, 3).map(r => { "start": [0, 1, 3, 4, 6], "to": [r, 1, 2, 3, 4, 5] })
val level = range(0, 4000).map(i => i % 3)
print(toString(walk(from, table, rows, level)))
"#,
    );
    assert!(hints >= 1, "no hint in a loop of loops");
    assert_eq!(out, vec!["31141"]);
}

#[test]
fn test_a_loop_without_an_inner_loop_reads_nothing_ahead() {
    let (hints, out) = indirect_hints(
        r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map } from "std/iter"

val total = (table: Int32[], at: Int32[]): Int64 =>
  var sum = 0i64
  range(0, 4000).for(i => sum = sum + table[at[i]])
  return sum

val table = range(0, 100000).map(i => i % 13)
val at = range(0, 4000).map(i => i * 37 % 100000)
print(toString(total(table, at)))
"#,
    );
    assert_eq!(hints, 0);
    assert_eq!(out, vec!["24016"]);
}

/// A walk of segments, each boarding the trips its events name: `body` is the turn of the loop over
/// segments, `helpers` the functions it may call.
fn segments(helpers: &str, body: &str) -> String {
    format!(
        r#"
import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ range, for, map, while }} from "std/iter"
import {{ length }} from "std/array"

{helpers}
val walk = (from: Int32[], starts: Int32[], boarded: Int32[], reached: Int32[]): Int64 =>
  var sum = 0i64
  range(0, length(from)).for(s =>
    {body}
  )
  return sum

val from = range(0, 4000).map(i => i * 37 % 20000)
val starts = range(0, 20001).map(i => i * 3)
val boarded = range(0, 60000).map(i => i * 7 % 100000)
val reached = range(0, 100000).map(i => i % 13)
print(toString(walk(from, starts, boarded, reached)))
"#
    )
}

#[test]
fn test_a_loop_and_its_reads_moved_into_a_helper_are_hinted_the_same() {
    let written = segments(
        "",
        r#"val head = from[s]
    range(starts[head], starts[head + 1]).for(t => sum = sum + reached[boarded[t]])"#,
    );
    let moved = segments(
        r#"val follow = (sum: Int64, starts: Int32[], boarded: Int32[], reached: Int32[], head: Int32): Int64 =>
  var total = sum
  range(starts[head], starts[head + 1]).for(t => total = total + reached[boarded[t]])
  return total
"#,
        "sum = follow(sum, starts, boarded, reached, from[s])",
    );
    let (hints, out) = indirect_hints(&written);
    assert!(hints >= 2, "no hints for the loop written out");
    assert_eq!(indirect_hints(&moved), (hints, out));
}

#[test]
fn test_a_loop_few_turns_run_is_not_hinted_wherever_it_is_written() {
    // Two tests stand between a turn and the inner loop.
    let written = segments(
        "",
        r#"val trip = boarded[from[s]]
    if reached[trip] > 6 then
      if trip % 2 == 0 then
        range(starts[trip % 100], starts[trip % 100 + 1]).for(t => sum = sum + boarded[t])"#,
    );
    let moved = segments(
        r#"val board = (sum: Int64, starts: Int32[], boarded: Int32[], trip: Int32): Int64 =>
  var total = sum
  if trip % 2 == 0 then
    range(starts[trip % 100], starts[trip % 100 + 1]).for(t => total = total + boarded[t])
  return total
"#,
        r#"val trip = boarded[from[s]]
    if reached[trip] > 6 then
      sum = board(sum, starts, boarded, trip)"#,
    );
    let (hints, out) = indirect_hints(&written);
    assert_eq!(hints, 0, "hints in a loop most of whose turns are short");
    assert_eq!(indirect_hints(&moved), (hints, out));
}

#[test]
fn test_a_called_loop_which_stops_at_what_it_finds_does_not_make_a_turn_long() {
    // Covering later entries stops at the first one covered, which most calls do at once.
    let source = segments(
        r#"val cover = (reached: Int32[], trip: Int32, value: Int32): Null =>
  range(trip, trip + 4).while(later =>
    if reached[later] <= value then
      return false

    reached[later] = value
    return true
  )

val enqueue = (reached: Int32[], boarded: Int32[], t: Int32): Null =>
  val trip = boarded[t]
  if trip < 90000 then
    cover(reached, trip, t % 13)
"#,
        "enqueue(reached, boarded, from[s])\n    sum = sum + reached[boarded[from[s]]]",
    );
    let (hints, out) = indirect_hints(&source);
    assert_eq!(hints, 0, "hints in loops whose turns are short");
    assert_eq!(out.len(), 1);
}

#[test]
fn test_a_hint_changes_nothing_when_the_list_walked_grows() {
    let (hints, out) = indirect_hints(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, while } from "std/iter"
import { push, pop, length, arrayAllocate, arrayAllocateFilled } from "std/array"
import { frozen } from "std/async"

val walkPushed = (table: Int32[]): Int64 =>
  var queue: Int32[] = [1, 2, 3]
  var head = 0
  var sum = 0i64
  while(() =>
    if head >= length(queue) then
      return false
    val u = queue[head]
    range(0, 3).for(k => sum = sum + table[u] + k)
    if head < 50000 then
      push(queue, (u * 7 + 1) % 100000)
    head = head + 1
    return true
  )
  return sum

val table = range(0, 100000).map(i => i % 13)
print(toString(walkPushed(table)))
"#,
    );
    assert!(hints >= 1, "no hint to test");
    assert_eq!(out, vec!["1050648"]);
}

#[test]
fn test_a_hint_changes_nothing_when_the_list_walked_shrinks() {
    let (hints, out) = indirect_hints(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, while } from "std/iter"
import { push, pop, length, arrayAllocate, arrayAllocateFilled } from "std/array"
import { frozen } from "std/async"

val walkPopped = (table: Int32[]): Int64 =>
  var queue: Int32[] = range(0, 90000).map(i => i * 37 % 100000)
  var head = 0
  var sum = 0i64
  while(() =>
    if head >= length(queue) then
      return false
    val u = queue[head]
    range(0, 2).for(k => sum = sum + table[u])
    pop(queue)
    pop(queue)
    head = head + 1
    return true
  )
  return sum

val table = range(0, 100000).map(i => i % 13)
print(toString(walkPopped(table)))
"#,
    );
    assert!(hints >= 1, "no hint to test");
    assert_eq!(out, vec!["360006"]);
}

#[test]
fn test_a_hint_changes_nothing_when_the_list_walked_is_replaced() {
    let (hints, out) = indirect_hints(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, while } from "std/iter"
import { push, pop, length, arrayAllocate, arrayAllocateFilled } from "std/array"
import { frozen } from "std/async"

val walkReplaced = (table: Int32[]): Int64 =>
  var queue: Int32[] = range(0, 5000).map(i => i * 31 % 100000)
  var head = 0
  var sum = 0i64
  while(() =>
    if head >= length(queue) then
      return false
    val u = queue[head]
    range(0, 2).for(k => sum = sum + table[u])
    if head % 100 == 99 && head < 3000 then
      queue = range(0, head + 30).map(i => (i * 11 + head) % 100000)
    head = head + 1
    return true
  )
  return sum

val table = range(0, 100000).map(i => i % 13)
print(toString(walkReplaced(table)))
"#,
    );
    assert!(hints >= 1, "no hint to test");
    assert_eq!(out, vec!["1536"]);
}

#[test]
fn test_a_hint_changes_nothing_when_the_target_grows() {
    let (hints, out) = indirect_hints(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, while } from "std/iter"
import { push, pop, length, arrayAllocate, arrayAllocateFilled } from "std/array"
import { frozen } from "std/async"

val targetPushed = (at: Int32[]): Int64 =>
  var table: Int32[] = range(0, 70000).map(i => i % 13)
  var sum = 0i64
  range(0, length(at)).for(i =>
    val a = at[i]
    range(0, 2).for(k => sum = sum + (if a < length(table) then table[a] else 1))
    if i % 3 == 0 then
      push(table, i % 7)
  )
  return sum

val at = range(0, 8000).map(i => i * 977 % 100000)
print(toString(targetPushed(at)))
"#,
    );
    assert!(hints >= 1, "no hint to test");
    assert_eq!(out, vec!["72496"]);
}

#[test]
fn test_a_hint_changes_nothing_when_the_target_shrinks() {
    let (hints, out) = indirect_hints(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, while } from "std/iter"
import { push, pop, length, arrayAllocate, arrayAllocateFilled } from "std/array"
import { frozen } from "std/async"

val targetPopped = (at: Int32[]): Int64 =>
  var table: Int32[] = range(0, 100000).map(i => i % 13)
  var sum = 0i64
  range(0, length(at)).for(i =>
    val a = at[i]
    range(0, 2).for(k => sum = sum + (if a < length(table) then table[a] else 1))
    range(0, 10).for(k =>
      pop(table)
      sum = sum + k
    )
  )
  return sum

val at = range(0, 8000).map(i => i * 977 % 100000)
print(toString(targetPopped(at)))
"#,
    );
    assert!(hints >= 1, "no hint to test");
    assert_eq!(out, vec!["424024"]);
}

#[test]
fn test_a_hint_changes_nothing_when_the_target_is_replaced() {
    let (hints, out) = indirect_hints(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, while } from "std/iter"
import { push, pop, length, arrayAllocate, arrayAllocateFilled } from "std/array"
import { frozen } from "std/async"

val targetReplaced = (at: Int32[]): Int64 =>
  var table: Int32[] = range(0, 100000).map(i => i % 13)
  var sum = 0i64
  range(0, length(at)).for(i =>
    val a = at[i]
    range(0, 2).for(k => sum = sum + (if a < length(table) then table[a] else 1))
    if i % 50 == 49 then
      table = range(0, 70000 + i % 1000).map(j => j % 11)
  )
  return sum

val at = range(0, 8000).map(i => i * 977 % 100000)
print(toString(targetReplaced(at)))
"#,
    );
    assert!(hints >= 1, "no hint to test");
    assert_eq!(out, vec!["61262"]);
}

#[test]
fn test_a_hint_changes_nothing_when_the_record_list_fills_as_the_loop_goes() {
    let (hints, out) = indirect_hints(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, while } from "std/iter"
import { push, pop, length, arrayAllocate, arrayAllocateFilled } from "std/array"
import { frozen } from "std/async"

type Row = { "start": Int32[], "to": Int32[] }

val row = (r: Int32): Row => { "start": [0, 1, 3, 4, 6], "to": range(0, 70000).map(i => (i + r) % 9) }

// Rows are added as the loop goes: the levels read ahead name rows not there yet.
val filling = (level: Int32[], from: Int32[]): Int64 =>
  val rows: Row[] = []
  var sum = 0i64
  range(0, length(level)).for(i =>
    while(() =>
      if length(rows) > level[i] then
        return false
      push(rows, row(length(rows)))
      return true
    )
    val r = rows[level[i]]
    range(r["start"][from[i]], r["start"][from[i] + 1]).for(k => sum = sum + r["to"][k])
  )
  return sum

val level = range(0, 6000).map(i => i * i % 3)
val from = range(0, 6000).map(i => i * 977 % 4)
print(toString(filling(level, from)))
"#,
    );
    assert!(hints >= 1, "no hint to test");
    assert_eq!(out, vec!["28500"]);
}

#[test]
fn test_a_hint_changes_nothing_when_a_records_list_field_is_replaced() {
    let (hints, out) = indirect_hints(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, while } from "std/iter"
import { push, pop, length, arrayAllocate, arrayAllocateFilled } from "std/array"
import { frozen } from "std/async"

type Row = { "start": Int32[], "to": Int32[] }

val row = (r: Int32): Row => { "start": [0, 1, 3, 4, 6], "to": range(0, 70000).map(i => (i + r) % 9) }

// The record's list is replaced, by a shorter one, while later turns are read ahead.
val replaced = (level: Int32[], from: Int32[]): Int64 =>
  val rows: Row[] = range(0, 3).map(r => row(r))
  var sum = 0i64
  range(0, length(level)).for(i =>
    val r = rows[level[i]]
    range(r["start"][from[i]], r["start"][from[i] + 1]).for(k => sum = sum + r["to"][k])
    if i % 40 == 39 then
      rows[level[i]]["to"] = range(0, 8 + i % 5).map(j => j % 7)
      rows[level[i]]["start"] = [0, 2, 3, 5, 6]
  )
  return sum

val level = range(0, 6000).map(i => i * i % 3)
val from = range(0, 6000).map(i => i * 977 % 4)
print(toString(replaced(level, from)))
"#,
    );
    assert!(hints >= 1, "no hint to test");
    assert_eq!(out, vec!["22584"]);
}

#[test]
fn test_a_hint_changes_nothing_when_the_record_list_is_frozen() {
    let (hints, out) = indirect_hints(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, while } from "std/iter"
import { push, pop, length, arrayAllocate, arrayAllocateFilled } from "std/array"
import { frozen } from "std/async"

type Row = { "start": Int32[], "to": Int32[] }

val row = (r: Int32): Row => { "start": [0, 1, 3, 4, 6], "to": range(0, 70000).map(i => (i + r) % 9) }

val walk = (rows: Row[], level: Int32[], from: Int32[]): Int64 =>
  var sum = 0i64
  range(0, length(level)).for(i =>
    val r = rows[level[i]]
    range(r["start"][from[i]], r["start"][from[i] + 1]).for(k => sum = sum + r["to"][k])
  )
  return sum

val level = range(0, 6000).map(i => i * i % 3)
val from = range(0, 6000).map(i => i * 977 % 4)
val rows: Row[] = range(0, 3).map(r => row(r))
print(toString(walk(frozen(rows), level, from)))
"#,
    );
    assert!(hints >= 1, "no hint to test");
    assert_eq!(out, vec!["28500"]);
}

#[test]
fn test_a_hint_changes_nothing_when_int32_indices_are_negative_or_huge() {
    let (hints, out) = indirect_hints(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, while } from "std/iter"
import { toUInt32 } from "std/number"
import { push, pop, length, arrayAllocate, arrayAllocateFilled } from "std/array"
import { frozen } from "std/async"

val signed = (at: Int32[], table: Int32[]): Int64 =>
  var sum = 0i64
  range(0, length(at)).for(i =>
    val a = at[i]
    range(0, 2).for(k =>
      if a >= 0 && a < 50000 then
        sum = sum + table[a * 2 + 1]
      else
        sum = sum + 1
    )
    if a >= 0 && a < 50000 then
      sum = sum + table[a * 2 + 1]
  )
  return sum

val wide32 = (x: Int32): Int64 => x

val table = range(0, 100000).map(i => i % 13)
val at = range(0, 6000).map(i => if i % 5 == 0 then -1 else if i % 7 == 0 then 2147483647 else if i % 11 == 0 then -2147483648 else i * 37 % 50000)
val uat: UInt32[] = range(0, 6000).map(i => if i % 5 == 0 then 4294967295u32 else if i % 7 == 0 then 4294967293u32 else toUInt32(i * 37 % 50000))
val wat: Int64[] = range(0, 6000).map(i => if i % 5 == 0 then -1i64 else if i % 7 == 0 then 9223372036854775807i64 else if i % 11 == 0 then 9223372036854775805i64 else wide32(i * 37 % 50000))
print(toString(signed(at, table)))
"#,
    );
    assert!(hints >= 1, "no hint to test");
    assert_eq!(out, vec!["71768"]);
}

#[test]
fn test_a_hint_changes_nothing_when_uint32_indices_are_near_their_limit() {
    let (hints, out) = indirect_hints(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, while } from "std/iter"
import { toUInt32 } from "std/number"
import { push, pop, length, arrayAllocate, arrayAllocateFilled } from "std/array"
import { frozen } from "std/async"

val unsigned = (at: UInt32[], table: Int32[]): Int64 =>
  var sum = 0i64
  range(0, length(at)).for(i =>
    val a = at[i]
    range(0, 2).for(k => sum = sum + k)
    if a < 90000u32 then
      sum = sum + table[a + 3u32]
  )
  return sum

val wide32 = (x: Int32): Int64 => x

val table = range(0, 100000).map(i => i % 13)
val at = range(0, 6000).map(i => if i % 5 == 0 then -1 else if i % 7 == 0 then 2147483647 else if i % 11 == 0 then -2147483648 else i * 37 % 50000)
val uat: UInt32[] = range(0, 6000).map(i => if i % 5 == 0 then 4294967295u32 else if i % 7 == 0 then 4294967293u32 else toUInt32(i * 37 % 50000))
val wat: Int64[] = range(0, 6000).map(i => if i % 5 == 0 then -1i64 else if i % 7 == 0 then 9223372036854775807i64 else if i % 11 == 0 then 9223372036854775805i64 else wide32(i * 37 % 50000))
print(toString(unsigned(uat, table)))
"#,
    );
    assert!(hints >= 1, "no hint to test");
    assert_eq!(out, vec!["30678"]);
}

#[test]
fn test_a_hint_changes_nothing_when_int64_indices_are_near_their_limits() {
    let (hints, out) = indirect_hints(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, while } from "std/iter"
import { toUInt32 } from "std/number"
import { push, pop, length, arrayAllocate, arrayAllocateFilled } from "std/array"
import { frozen } from "std/async"

val wide = (at: Int64[], table: Int32[]): Int64 =>
  var sum = 0i64
  range(0, length(at)).for(i =>
    val a = at[i]
    range(0, 2).for(k => sum = sum + k)
    if a >= 0i64 && a < 90000i64 then
      sum = sum + table[a + 3i64]
  )
  return sum

val wide32 = (x: Int32): Int64 => x

val table = range(0, 100000).map(i => i % 13)
val at = range(0, 6000).map(i => if i % 5 == 0 then -1 else if i % 7 == 0 then 2147483647 else if i % 11 == 0 then -2147483648 else i * 37 % 50000)
val uat: UInt32[] = range(0, 6000).map(i => if i % 5 == 0 then 4294967295u32 else if i % 7 == 0 then 4294967293u32 else toUInt32(i * 37 % 50000))
val wat: Int64[] = range(0, 6000).map(i => if i % 5 == 0 then -1i64 else if i % 7 == 0 then 9223372036854775807i64 else if i % 11 == 0 then 9223372036854775805i64 else wide32(i * 37 % 50000))
print(toString(wide(wat, table)))
"#,
    );
    assert!(hints >= 1, "no hint to test");
    assert_eq!(out, vec!["28430"]);
}

#[test]
fn test_a_hint_changes_nothing_when_indices_and_lists_are_only_good_where_the_program_reads_them() {
    let (hints, out) = indirect_hints(
        r#"import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map, while } from "std/iter"
import { push, pop, length, arrayAllocate, arrayAllocateFilled } from "std/array"
import { frozen } from "std/async"

type Row = { "start": Int32[], "to": Int32[] }

// Where `ready` is false, `level` names no row.
val walk = (rows: Row[], level: Int32[], ready: Boolean[]): Int64 =>
  var sum = 0i64
  var late: Int32[] = []
  range(0, length(level)).for(i =>
    range(0, 2).for(k => sum = sum + k)
    if ready[i] then
      val r = rows[level[i]]
      range(r["start"][0], r["start"][1]).for(k => sum = sum + r["to"][k])
    if i == 5000 then
      late = range(0, 100000).map(j => j % 13)
    if i > 5000 then
      sum = sum + late[level[i] + 3]
  )
  return sum

val rows: Row[] = range(0, 3).map(r => { "start": [0, 3], "to": range(0, 70000).map(i => (i + r) % 9) })
val level = range(0, 6000).map(i => if i % 7 == 0 && i < 5000 then 1000000 + i else if i % 11 == 0 && i < 5000 then -5 else i % 3)
val ready = range(0, 6000).map(i => level[i] >= 0 && level[i] < 3)
print(toString(walk(rows, level, ready)))
"#,
    );
    assert!(hints >= 1, "no hint to test");
    assert_eq!(out, vec!["39369"]);
}

// A hint reads the header of a list from outside its loop once, on the way in, only where no turn of
// the loop can move or replace a list's storage.
#[test]
fn test_a_hint_reads_a_header_on_the_way_in_only_where_the_loop_keeps_headers() {
    let program = |grow: &str| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ range, for, map }} from "std/iter"
import {{ push }} from "std/array"

val grow = (into: Int32[], k: Int32): Null => push(into, k)

val walk = (from: Int32[], table: Int32[], out: Int32[], add: (Int32) => Null): Int64 =>
  var sum = 0i64
  range(0, 4000).for(i =>
    range(0, 3).for(k =>
      sum = sum + table[from[i]] + k
      {grow}
    )
  )
  return sum

val from = range(0, 4000).map(i => i * 37 % 100000)
val table = range(0, 100000).map(i => i % 13)
val out: Int32[] = []
print(toString(walk(from, table, out, k => push(table, k))))
"#
        )
    };
    let kept = program("null");
    assert!(emitted_ir(&kept).contains("%hint_once_len"), "no header read on the way in");
    assert_eq!(run(&kept), vec!["84048"]);
    // By the loop itself, through another name, by a function it calls and by a closure.
    for grows in ["push(out, k)", "push(table, k)", "grow(table, k)", "add(k)"] {
        let grown = program(grows);
        let ir = emitted_ir(&grown);
        assert!(ir.contains("%hint_p"), "no hint: {grows}");
        assert!(!ir.contains("%hint_once_len"), "a header of a loop which grows a list was read on the way in: {grows}");
        assert_eq!(run(&grown), vec!["84048"], "{grows}");
    }
}

// `find` holds its item as a nullable value, which `??`, `!= null` and `match` box and read: none of
// that writes a list header.
#[test]
fn test_a_hint_reads_a_header_on_the_way_in_past_a_call_which_handles_a_nullable_number() {
    let program = |body: &str| {
        format!(
            r#"
import {{ print }} from "std/io"
import {{ toString }} from "std/string"
import {{ range, for, map, find }} from "std/iter"
import {{ push }} from "std/array"

val cutAt = (from: Int32[], start: Int32, to: Int32, table: Int32[]): Int32 =>
  {body}

val walk = (from: Int32[], table: Int32[], out: Int32[]): Int64 =>
  var sum = 0i64
  range(0, 4000).for(i =>
    range(0, 3).for(k =>
      sum = sum + table[from[i]] + k + cutAt(from, i, i + 1, out)
    )
  )
  return sum

val from = range(0, 4000).map(i => i * 37 % 100000)
val table = range(0, 100000).map(i => i % 13)
val out: Int32[] = []
print(toString(walk(from, table, out)))
"#
        )
    };
    let kept = [
        "range(start, to).find(e => from[e] >= 0) ?? to",
        "val found = range(start, to).find(e => from[e] >= 0)\n  return if found != null then found else to",
        "val found = range(start, to).find(e => from[e] >= 0)\n  return match found\n    is Null => to\n    else => found",
    ];
    let expected = vec!["24078048"];
    for body in kept {
        let source = program(body);
        assert!(emitted_ir(&source).contains("%hint_once_len"), "no header read on the way in: {body}");
        assert_eq!(run(&source), expected, "{body}");
    }
    // The predicate grows a list.
    let source = program("range(start, to).find(e =>\n    push(table, e)\n    return from[e] >= 0\n  ) ?? to");
    let ir = emitted_ir(&source);
    assert!(ir.contains("%hint_p"), "no hint");
    assert!(!ir.contains("%hint_once_len"), "a header of a loop which grows a list was read on the way in");
    assert_eq!(run(&source), expected);
}

// A function which keeps headers calls itself: the call is not marked, so what is read again after it
// is not held across it.
#[test]
fn test_a_call_of_a_function_by_itself_is_not_marked_as_keeping_headers() {
    let source = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, find, some } from "std/iter"

val place = (grid: Int32[], from: Int32): Boolean =>
  val cell = range(from, 16).find(i => grid[i] == 0)
  if cell == null then return true
  return range(1, 5).some(digit =>
    if (digit + cell) % 3 == 0 then return false
    grid[cell] = digit
    if grid.place(cell + 1) then return true
    grid[cell] = 0
    return false
  )

val grid: Int32[] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
print(toString(place(grid, 0)))
print(toString(grid[15]))
"#;
    let ir = emitted_ir(source);
    let marked: Vec<&str> = ir.lines().filter(|l| l.contains("@place(") && l.contains("call") && l.contains("!noalias")).collect();
    assert!(marked.is_empty(), "{marked:?}");
    assert_eq!(run(source), vec!["true", "1"]);
}

// The runtime calls which grow a list in one go are not among the instructions which keep headers.
#[test]
fn test_a_hint_reads_headers_every_turn_in_a_loop_which_appends_in_one_go() {
    let source = r#"
import { print } from "std/io"
import { toString } from "std/string"
import { range, for, map } from "std/iter"
import { push, length } from "std/array"
import { concat } from "std/iter"

type Stop = { "name": String }

val all = (into: Int32[], from: Int32[]): Null =>
  from.for(x => into.push(x))

val appended = (from: Int32[], table: Int32[], extra: Int32[]): Int64 =>
  var sum = 0i64
  range(0, 4000).for(i =>
    range(0, 3).for(k =>
      sum = sum + table[from[i]] + k
    )
    all(table, extra)
  )
  return sum

val joined = (from: Int32[], table: Int32[], stops: Stop[]): Int64 =>
  var sum = 0i64
  range(0, 4000).for(i =>
    range(0, 3).for(k =>
      sum = sum + table[from[i]] + k
    )
    sum = sum + concat(stops, stops).length()
  )
  return sum

val from = range(0, 4000).map(i => i * 37 % 100000)
val table = range(0, 100000).map(i => i % 13)
val stops: Stop[] = [{ "name": "a" }]
print(toString(joined(from, table, stops)))
print(toString(appended(from, table, [1, 2])))
print(toString(table.length()))
"#;
    let ir = emitted_ir(source);
    assert!(ir.contains("call i1 @lin_list_append_range("), "nothing is appended in one go");
    assert!(ir.contains("@lin_record_list_concat("), "no record lists are joined in one go");
    assert!(ir.contains("%hint_p"), "no hint");
    assert!(!ir.contains("%hint_once_len"), "a header of a loop which grows a list was read on the way in");
    assert_eq!(run(source), vec!["92048", "84048", "108000"]);
}

// The header is read on the way in even when the loop then has no turn. A module `val` not yet
// initialised is null there, and nothing is read through it.
#[test]
fn test_a_hint_reads_nothing_of_a_list_not_yet_initialised() {
    let source = r#"
import { length } from "std/array"
import { args, print } from "std/io"
import { toString } from "std/string"
import { range, for, map } from "std/iter"

type Row = { "to": Int32[] }

val none = length(args())
print(toString(walk(none)))

val from: Int32[] = range(0, 4000).map(i => i * 37 % 100000)
val table: Int32[] = range(0, 100000).map(i => i % 13)
val rows: Row[] = range(0, 3).map(r => { "to": [r, 1, 2] })
val level: Int32[] = range(0, 4000).map(i => i % 3)

val walk = (turns: Int32): Int64 =>
  var sum = 0i64
  val starts = from
  val values = table
  val levels = level
  val records = rows
  range(0, turns).for(i =>
    val row = records[levels[i]]
    range(0, 3).for(k =>
      sum = sum + row["to"][k]
    )
    sum = sum + values[starts[i]]
  )
  return sum

print(toString(walk(4000)))
"#;
    assert!(emitted_ir(source).contains("%hint_once_len"), "no header read on the way in");
    assert_eq!(run(source), vec!["0", "40015"]);
}
