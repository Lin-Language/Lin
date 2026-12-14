//! Copy records (`lin_ir::copy`, PERFORMANCE.md § Copy records): immutable all-scalar records and sums held by value.
//!
//! Each program in `tests/copy_records/` is run as built and with `LIN_NO_COPY=1` (every record a heap
//! reference): both must print the expected output. `LIN_COPY_REPORT=1` then says which values the pass
//! holds by value, so a case also fails when the representation silently stops applying.

#[allow(unused_imports)]
use super::*;

/// The `[copy]` report lines of a build of `source` (`<function>: <type> <verdict>`).
fn copy_report(source: &str) -> Vec<String> {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let ws = workspace_root();
    let src_path = ws.join(format!("target/lin_test_copy_{id}.lin"));
    let bin_path = ws.join(format!("target/lin_test_copy_{id}"));
    fs::write(&src_path, source).unwrap();
    let out = lin_cmd()
        .args(["build", src_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
        .env("LIN_COPY_REPORT", "1")
        .current_dir(&ws)
        .output()
        .expect("failed to invoke lin binary");
    let _ = fs::remove_file(&src_path);
    let _ = fs::remove_file(&bin_path);
    assert!(out.status.success(), "build failed:\n{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stderr).lines().filter_map(|l| l.strip_prefix("[copy]   ")).map(str::to_string).collect()
}

/// Run `source` with the pass on and off; `by_value` are `(function, type)` pairs the report must show held
/// by value and `by_reference` pairs it must show kept as a reference.
fn check(source: &str, want: &[&str], by_value: &[(&str, &str)], by_reference: &[(&str, &str)]) {
    assert_eq!(run(source), want, "with records held by value");
    assert_eq!(run_env(source, &[("LIN_NO_COPY", "1")]), want, "with LIN_NO_COPY=1");
    let report = copy_report(source);
    for (func, ty) in by_value {
        let line = format!("{func}: {ty} held by value");
        assert!(report.contains(&line), "expected `{line}` in the report:\n{}", report.join("\n"));
    }
    for (func, ty) in by_reference {
        let prefix = format!("{func}: {ty} stays a reference");
        assert!(report.iter().any(|l| l.starts_with(&prefix)), "expected `{prefix}` in the report:\n{}", report.join("\n"));
    }
}

#[test]
fn test_copy_record_tail_call_arguments_are_snapshots() {
    // A parameter passed on to another slot, two slots swapped, and a parameter read after the literal
    // that replaces it is built: each slot holds its own value across the back edge.
    check(
        include_str!("../copy_records/tail_call_slots.lin"),
        &["5006", "2001", "60"],
        &[("rotate", "P"), ("swap", "P"), ("late", "P")],
        &[],
    );
}

#[test]
fn test_written_record_layout_carried_round_a_tail_call_stays_on_the_heap() {
    // The same loops over a layout the program writes: not held by value, and not built in a stack slot the
    // next iteration overwrites while a parameter still reads it.
    let src = include_str!("../copy_records/written_layout_tail_call.lin");
    assert_eq!(run(src), ["5006", "60", "5"]);
    assert!(copy_report(src).iter().all(|l| !l.contains("held by value")), "a written layout must not be held by value");
}

#[test]
fn test_record_carried_round_a_tail_call_is_on_the_stack_only_where_that_is_sound() {
    // A record too wide to hold by value, rebuilt last thing before the tail call and passed to its own
    // parameter's slot: nothing reads the old value after the literal, so the reused stack slot is sound.
    let wide = include_str!("../copy_records/wide_tail_call.lin");
    assert_eq!(run(wide), ["200008"]);
    if std::env::var_os("LIN_SANITIZE").is_none() {
        assert!(ir_function(&build_ir(wide), "step").contains("sealed_stack = alloca"), "the wide record is built on the stack");
        // A parameter passed on to another slot (`rotate`) or read after the literal (`late`) is not.
        let ir = build_ir(include_str!("../copy_records/written_layout_tail_call.lin"));
        for name in ["rotate", "late"] {
            assert!(!ir_function(&ir, name).contains("sealed_stack = alloca"), "`{name}` must build its record on the heap");
        }
    }
}

/// Live allocations of `source` must not grow with the number of tail-call iterations (`scale` rewrites
/// the fixture's iteration counts), unoptimised so no allocation is folded away, with the pass on and off.
fn assert_tail_call_records_do_not_leak(source: &str, scale: impl Fn(&str, u32) -> String, tag: &str) {
    for (mode, env) in [("copy", &[("LIN_NO_OPT", "1")][..]), ("nocopy", &[("LIN_NO_OPT", "1"), ("LIN_NO_COPY", "1")][..])] {
        let small = leak_counts_with_leak_runtime_env(&scale(source, 1), &format!("{tag}_{mode}_a"), env);
        let big = leak_counts_with_leak_runtime_env(&scale(source, 10), &format!("{tag}_{mode}_b"), env);
        let (Some((small, _)), Some((big, _))) = (small, big) else {
            eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)");
            return;
        };
        assert_eq!(small, big, "{tag} ({mode}): a record carried round a tail call leaked per iteration");
    }
}

fn scale_tail_calls(source: &str, by: u32) -> String {
    source
        .replace("rotate(5i64,", &format!("rotate({}i64,", 5 * by))
        .replace("swap(3i64,", &format!("swap({}i64,", 3 * by))
        .replace("late(4i64,", &format!("late({}i64,", 4 * by))
}

#[test]
fn test_record_carried_round_a_tail_call_on_the_heap_is_released() {
    // A heap all-scalar record a back edge stores into a parameter slot is owned by the loop: it is
    // released when the next iteration replaces it and at the loop's exit.
    if std::env::var_os("LIN_SANITIZE").is_some() {
        return;
    }
    assert_tail_call_records_do_not_leak(include_str!("../copy_records/written_layout_tail_call.lin"), scale_tail_calls, "tail_written");
    assert_tail_call_records_do_not_leak(include_str!("../copy_records/tail_call_slots.lin"), scale_tail_calls, "tail_slots");
}

#[test]
fn test_copy_record_element_read_is_a_snapshot() {
    // An element read out of an array keeps its value when the slot is overwritten or the array grows.
    check(
        include_str!("../copy_records/element_snapshot.lin"),
        &["41", "1003", "1007", "-1", "7", "36"],
        &[("describe", "{ \"op\": \"push\", \"arg\": Int64 } | { \"op\": \"jump\", \"target\": Int32 } | { \"op\": \"halt\" }")],
        &[],
    );
}

#[test]
fn test_copy_record_merge_of_literal_and_element_with_mixed_field_widths() {
    check(include_str!("../copy_records/merge_mixed_widths.lin"), &["4146.0"], &[("weigh", "V"), ("fn#0", "V")], &[]);
}

#[test]
fn test_copy_record_returned_by_value_and_stored_when_kept() {
    check(
        include_str!("../copy_records/returned_by_value.lin"),
        &["2504498", "10", "2", "{\"x\": 901, \"y\": 1801}"],
        &[("deep", "P"), ("deep$copy", "P"), ("step", "P"), ("step$copy", "P"), ("fn#0", "P")],
        &[("first", "P")],
    );
}

#[test]
fn test_copy_record_that_escapes_stays_a_reference() {
    // Stored in a parent record, an array, a closure; compared; printed; sorted by a callback.
    check(
        include_str!("../copy_records/escapes_stay_references.lin"),
        &["3", "5", "{\"x\": 105, \"y\": 195}", "20196", "true", "300", "{\"a\": {\"x\": 101, \"y\": 199}, \"b\": {\"x\": 104, \"y\": 196}, \"w\": 5}"],
        &[("manhattan", "P"), ("shift", "P"), ("len", "{ \"x\": Int32, \"y\": Int32 }")],
        &[("viaClosure", "P")],
    );
}

#[test]
fn test_copy_record_across_async_worker_and_frozen_array() {
    check(include_str!("../copy_records/threads.lin"), &["196", "90", "256", "28"], &[("weight", "P")], &[]);
}

#[test]
fn test_generic_instantiated_at_a_copy_layout_matches_the_concrete_program() {
    check(
        include_str!("../copy_records/generic_same_as_concrete.lin"),
        &["true", "{\"x\": 3, \"y\": 8}", "{\"x\": 3, \"y\": 8}", "4", "32.0"],
        &[("bump", "P")],
        &[],
    );
}

#[test]
fn test_copy_record_width_limit() {
    // Eight words are held by value, nine are not; `LIN_COPY_MAX_FIELDS` moves the limit.
    let src = include_str!("../copy_records/width_limit.lin");
    check(src, &["24025"], &[("sum8", "W8")], &[]);
    assert!(copy_report(src).iter().all(|l| !l.contains("W9")), "a nine-word record is not eligible");
    assert_eq!(run_env(src, &[("LIN_COPY_MAX_FIELDS", "9")]), ["24025"]);
    assert_eq!(run_env(src, &[("LIN_COPY_MAX_FIELDS", "2")]), ["24025"]);
}

#[test]
fn test_copy_record_returned_from_a_call_is_not_allocated() {
    if std::env::var_os("LIN_SANITIZE").is_some() {
        return;
    }
    let prog = |n: u32| include_str!("../../../../benchmarks/micro_copy_return.lin").replace("20000000", &n.to_string());
    let Some((live, total)) = leak_counts_with_leak_runtime_env(&prog(2000), "copy_ret", &[]) else {
        eprintln!("NOT RUN: leak-count runtime missing (scripts/build-leakcount-runtime.sh)");
        return;
    };
    let (live_big, total_big) = leak_counts_with_leak_runtime_env(&prog(20000), "copy_ret_big", &[]).unwrap();
    assert_eq!(live, live_big, "records leaked");
    assert_eq!(total, total_big, "a record returned by value was heap-allocated per iteration");
}
