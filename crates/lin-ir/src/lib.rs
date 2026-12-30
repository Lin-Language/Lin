pub mod bignum_fuse;
pub mod split_fields;
pub mod narrowed_read;
pub mod anon_safety;
pub mod container_safety;
pub mod append_borrow;
pub mod elem_scratch;
pub mod stdlib_effects;
pub mod array_form;
pub mod guard_inline;
pub mod bounds_elide;
pub mod box_shell;
pub mod box_unbox_elide;
pub mod carry;
pub mod closure_spec;
pub mod copy;
pub mod dps;
pub mod elem_field_fuse;
pub mod record_prefetch;
pub mod counted_writes;
pub mod frozen_flow;
pub mod escape;
pub mod flat_box;
pub mod ir;
pub mod lower;
pub mod immut;
pub mod list_headers;
pub mod liveness;
pub mod lit_erase;
pub mod map_copy;
pub mod monomorphize;
mod mono_verify;
pub mod ownership_verify;
pub mod pipeline;
pub mod range_copy;
pub mod rc_elide;
pub mod rc_exact;
pub mod rc_insert;
#[cfg(test)]
mod rc_insert_tests;
pub mod rc_verify;
pub mod redundant_read;
pub mod self_unroll;
pub mod repr;
pub mod sink_pure_val;
pub mod split_literals;
mod to_string;
mod dynamic_generics;
pub mod json_source_fuse;
pub mod sort_columns;
pub mod sort_first;
pub mod char_fuse;
pub mod parse_range_fuse;
pub mod substr_map_fuse;
pub mod sum_unwind;
pub mod dead_union_result;
pub mod list_take;
pub mod unused_result;
pub mod static_array;
pub mod unroll_hint;
pub mod arg_extreme;
pub mod handoff;
pub mod union_roundtrip;
pub mod unbox_closure_ret;
pub mod getset_map_fuse;
pub mod map_reuse;

pub use ir::*;
pub use lower::{
    coerce_report as conv_coerce_report, repr_conversions as conv_repr_conversions, nullable_record_target_is_identity as conv_nullable_record_target_is_identity, ReprConv, contains_sealed as conv_contains_sealed, convert as conv_convert, plan as conv_plan, map_narrowing_is_bare_unbox as conv_map_narrowing_is_bare_unbox, ConvKind,
    ConvPlan, Ownership,
    lower_import_module, lower_import_module_with_imports, lower_entry_module_with_imports, lower_module, lower_module_with_imports, SharedEffects,
    take_lowering_errors,
    mangle_module_key,
};
pub use monomorphize::{
    monomorphize, monomorphize_import_with_imports, monomorphize_with_imports,
};
