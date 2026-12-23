//! Stdlib exports that the compiler lowers INLINE (redirecting the call to an intrinsic / fused loop
//! keyed on the import symbol) instead of always emitting a `Named` call to the compiled symbol.
//!
//! ADR-036 `replace` works by swapping the canonical symbol's definition, so it cannot reach a call
//! that lowering redirects: the mock would be silently ignored. `lin-check` rejects `replace` of
//! these names, EXCEPT `STD_ITER_STREAM_ONLY` (redirected for Stream receivers only; mockable on
//! arrays, with a Stream-receiver call of a replaced one a compile error); `lin-ir`'s `stream_combinator_intrinsic_name` is built directly from
//! `STD_ITER_STREAM_REDIRECTS`, and the other redirect functions are covered by the
//! `redirects_are_listed` test in lin-ir, so the two cannot drift apart.

/// `(std/iter export, lazy-stream intrinsic)`: redirected when the receiver is a `Stream`.
pub const STD_ITER_STREAM_REDIRECTS: &[(&str, &str)] = &[
    ("map", "lin_stream_map"),
    ("filter", "lin_stream_filter"),
    ("take", "lin_stream_take"),
    ("drop", "lin_stream_drop"),
    ("takeWhile", "lin_stream_take_while"),
    ("dropWhile", "lin_stream_drop_while"),
    ("flatMap", "lin_stream_flat_map"),
    ("flatten", "lin_stream_flatten"),
    ("concat", "lin_stream_concat"),
    ("sliding", "lin_stream_sliding"),
    ("pairwise", "lin_stream_pairwise"),
    ("intersperse", "lin_stream_intersperse"),
    ("dedup", "lin_stream_dedup"),
    ("zipWith", "lin_stream_zip_with"),
    ("reduce", "lin_stream_reduce"),
    ("find", "lin_stream_find"),
    ("some", "lin_stream_some"),
    ("every", "lin_stream_every"),
    ("while", "lin_stream_while"),
    ("for", "lin_stream_for"),
];

/// Exports in `STD_ITER_STREAM_REDIRECTS` that are redirected ONLY for a definite `Stream` receiver
/// (no array/packed inline path, no combinator fusion); on an array / iterator they are ordinary
/// compiled symbols, so `replace` can mock them (#89). A mock applies to non-stream calls; a
/// Stream-receiver call takes the lazy intrinsic, so `lin-check` rejects a Stream-receiver call of a
/// replaced export. NOT listed: `map`/`filter`/`reduce`/`for`/`while`/`find`/`some`/`every` (inlined
/// or fused for arrays), `flatMap` (combinator fusion) and `concat` (array intrinsic).
pub const STD_ITER_STREAM_ONLY: &[&str] = &[
    "take",
    "drop",
    "takeWhile",
    "dropWhile",
    "flatten",
    "sliding",
    "pairwise",
    "intersperse",
    "dedup",
    "zipWith",
];

/// Other `std/iter` exports lowered inline: `range` (fused into `for`), `length` (packed arrays).
pub const STD_ITER_OTHER_INLINE: &[&str] = &["range", "length"];

/// `std/array` exports redirected to intrinsics for concrete receivers (`array_op_intrinsic_name`,
/// `packed_array_combinator_intrinsic_name`), and `minBy`/`maxBy` (`lower_arg_by`).
pub const STD_ARRAY_INLINE: &[&str] = &["length", "push", "minBy", "maxBy"];

/// The lazy-stream intrinsic for a `std/iter` export, if it has one.
pub fn std_iter_stream_intrinsic(export: &str) -> Option<&'static str> {
    STD_ITER_STREAM_REDIRECTS.iter().find(|(n, _)| *n == export).map(|(_, i)| *i)
}

/// True when lowering may redirect calls to `export` of `module` away from the compiled symbol.
pub fn is_inline_lowered_export(module: &str, export: &str) -> bool {
    match module {
        "std/iter" => (std_iter_stream_intrinsic(export).is_some() && !STD_ITER_STREAM_ONLY.contains(&export)) || STD_ITER_OTHER_INLINE.contains(&export),
        "std/array" => STD_ARRAY_INLINE.contains(&export),
        _ => false,
    }
}
