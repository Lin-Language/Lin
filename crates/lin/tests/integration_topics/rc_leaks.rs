//! Refcount, leak-count, and ASan regression tests.

#[allow(unused_imports)]
use super::*;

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
