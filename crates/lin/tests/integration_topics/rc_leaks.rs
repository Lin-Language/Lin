//! Refcount, leak-count, and ASan regression tests.

#[allow(unused_imports)]
use super::*;

/// As `assert_no_per_call_leak`, tolerating the few allocations a worker thread's startup and teardown
/// add or drop between runs; a per-call leak over the 210 extra calls would dwarf the slack.
fn assert_no_per_call_leak_with_slack(prog: impl Fn(u32) -> String, tag: &str) {
    let a = live_allocs_with_leak_runtime(&prog(30), &format!("{tag}_a"));
    let b = live_allocs_with_leak_runtime(&prog(240), &format!("{tag}_b"));
    let (Some(a), Some(b)) = (a, b) else {
        assert!(
            std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_none_or(|v| v != "1"),
            "leak-count runtime not built (scripts/build-leakcount-runtime.sh)"
        );
        return;
    };
    assert!(b <= a + 4, "live allocations grew with call count ({a} -> {b}): per-call leak");
}

#[test]
fn test_emitter_send_of_unsealed_envelope_does_not_leak_per_call() {
    // `send` builds an unsealed `{ kind, value }` envelope; `message` boxes it for the runtime and the
    // 16-byte box shell (borrowing the map) must be freed after the call.
    assert_no_per_call_leak_with_slack(|n| format!(r#"import {{ emitter, send, drain, stop }} from "std/event"
import {{ range, for }} from "std/iter"

val sink = emitter((x: Int32, sum: Int32): Int32 => sum + x, 0, 0)
range(0, {n}).for(i => send(sink, i))
val total: Int32 | Error = drain(sink, 0)
stop(sink)
"#), "emitter_send");
}

#[test]
fn test_emitter_request_of_unsealed_envelope_does_not_leak_per_call() {
    assert_no_per_call_leak_with_slack(|n| format!(r#"import {{ emitter, request, stop }} from "std/event"
import {{ range, for }} from "std/iter"

val sink = emitter((x: Int32, sum: Int32): Int32 => sum + x, 0, 0)
range(0, {n}).for(i =>
  val r: Int32 | Error = request(sink, i)
)
stop(sink)
"#), "emitter_request");
}

fn leak_growth_prog(n: u32, body: &str) -> String {
    format!(
        "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\nimport {{ range, for }} from \"std/iter\"\nrange(0, {n}).for(i =>\n  {body}\n)\n"
    )
}

// Interpolating a flat scalar array converts it to a tagged array first; that temporary was never
// released.
#[test]
fn test_flat_scalar_array_interpolation_does_not_leak() {
    let body = "print(\"${[i, 2, 3]}\")";
    let few = live_allocs_with_leak_runtime(&leak_growth_prog(6, body), "flat_interp_a");
    let many = live_allocs_with_leak_runtime(&leak_growth_prog(600, body), "flat_interp_b");
    if std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_some() {
        assert!(few.is_some() && many.is_some(), "LIN_REQUIRE_LEAKCOUNT_RUNTIME is set but the leak-count runtime is not built");
    }
    if let (Some(few), Some(many)) = (few, many) {
        assert_eq!(few, many, "interpolating a flat scalar array leaked per call");
    }
}

// Immortal caches (the small-int string cache) are excluded from the leak counts, so the live
// count of a program that stringifies a few ints equals that of one that stringifies many.
#[test]
fn test_leak_count_excludes_immortal_int_string_cache() {
    let prog = |n: u32| {
        format!(
            "import {{ print }} from \"std/io\"\nimport {{ toString }} from \"std/string\"\nimport {{ range, for }} from \"std/iter\"\nrange(0, {n}).for(i =>\n  print(toString(i))\n)\n"
        )
    };
    let few = live_allocs_with_leak_runtime(&prog(6), "immortal_cache_a");
    let many = live_allocs_with_leak_runtime(&prog(600), "immortal_cache_b");
    if std::env::var_os("LIN_REQUIRE_LEAKCOUNT_RUNTIME").is_some() {
        assert!(few.is_some() && many.is_some(), "LIN_REQUIRE_LEAKCOUNT_RUNTIME is set but the leak-count runtime is not built");
    }
    if let (Some(few), Some(many)) = (few, many) {
        assert_eq!(few, many);
        assert!(few < 100, "the immortal cache is counted as live: {few}");
    }
}
