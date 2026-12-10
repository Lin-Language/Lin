//! Refcount, leak-count, and ASan regression tests.

#[allow(unused_imports)]
use super::*;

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
