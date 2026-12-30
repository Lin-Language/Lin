//! The IR pass pipeline run on every lowered module once the whole program is lowered: the entry
//! module and each imported module (stdlib included) go through the same list in the same order.

use crate::ir::{Convention, LinModule};
use std::collections::HashMap;

/// Which of the optional passes run, and what a pass may assume about the module's callers.
/// The ownership core (shell-free resolution, ownership insertion, RC elision, escape analysis,
/// flat-nullable assertion) always runs.
#[derive(Clone, Copy)]
pub struct PassSet {
    pub redundant_read: bool,
    pub box_unbox_elide: bool,
    pub bounds_elide: bool,
    pub substr_map_fuse: bool,
    pub getset_map_fuse: bool,
    /// Off when the program mocks `readJson`, whose mock takes the library symbol.
    pub json_source_fuse: bool,
    /// Every call of every function is in this module's IR. True only for the entry module: an
    /// imported module's exported functions are also called from other modules, so facts derived
    /// from the calls it contains (argument signs) do not hold for them.
    pub callers_visible: bool,
}

impl PassSet {
    pub const ENTRY: PassSet = PassSet {
        redundant_read: true,
        box_unbox_elide: true,
        bounds_elide: true,
        substr_map_fuse: true,
        getset_map_fuse: true,
        json_source_fuse: true,
        callers_visible: true,
    };
    pub const IMPORTED: PassSet = PassSet { callers_visible: false, ..PassSet::ENTRY };
}

/// Run the post-lowering pipeline over `module`. `import_ret_alias` and `import_named_convs` are the
/// whole-program facts (return aliasing and parameter conventions of every module's functions). Stops
/// after ownership insertion when it left an obligation untaken (`Stats::untaken`), which the caller
/// reports as a compile error.
pub fn run(
    module: &mut LinModule,
    import_ret_alias: &HashMap<String, bool>,
    import_named_convs: &HashMap<String, Vec<Convention>>,
    passes: PassSet,
) -> crate::rc_insert::Stats {
    use crate::rc_verify::check_spans;
    check_spans(module, "before the pipeline");
    if passes.json_source_fuse {
        crate::json_source_fuse::run(module);
    }
    crate::elem_field_fuse::run(module);
    crate::split_fields::run(module);
    crate::narrowed_read::run(module);
    crate::map_reuse::run(module, import_ret_alias);
    check_spans(module, "before ownership insertion");
    crate::box_shell::resolve_guarded_shell_frees(module, import_ret_alias, true);
    let stats = crate::rc_insert::run(module, import_ret_alias, true);
    if !stats.untaken.is_empty() {
        return stats;
    }
    check_spans(module, "after ownership insertion");
    crate::rc_elide::elide_rc(module, import_named_convs);
    crate::dps::run(module, import_ret_alias);
    // Stack-allocate non-escaping all-scalar sealed records and suppress their Retain/Release
    // emission; runs after RC elision so it sees and removes the surviving pairs on stack values.
    crate::escape::analyze(module);
    // Stack-allocate non-escaping `var` cells so mem2reg/LICM/bounds_elide are not defeated by an
    // opaque heap pointer in hot loops.
    crate::escape::analyze_cells(module);
    // Replace a repeated Index/FieldGet on the same object+key within a basic block by a Copy of the
    // first result when no intervening mutation or call could have changed the slot.
    if passes.redundant_read {
        crate::redundant_read::run(module);
    }
    // Cancel a scalar boxed into a union slot and immediately unboxed to the same scalar type.
    if passes.box_unbox_elide {
        crate::box_unbox_elide::elide_box_unbox(module);
    }
    crate::unbox_closure_ret::run(module);
    // Mark flat-scalar-array Index instructions `proven_inbounds` when `0 <= key < len` is proven.
    // Runs after the other rewrites so it sees the final IR.
    if passes.bounds_elide {
        crate::bounds_elide::elide_bounds(module, passes.callers_visible);
    }
    if passes.substr_map_fuse {
        crate::substr_map_fuse::run(module);
    }
    crate::parse_range_fuse::run(module);
    crate::split_fields::fuse_parse(module);
    crate::char_fuse::run(module);
    crate::handoff::run(module);
    if passes.getset_map_fuse {
        crate::getset_map_fuse::run(module);
    }
    // After the passes which rewrite indexing, so that the copy is of the loop as it will run.
    if passes.bounds_elide {
        crate::range_copy::run(module);
    }
    // Last, so that no rewrite has to know about the hints.
    crate::record_prefetch::run(module);
    check_spans(module, "after the pipeline");
    // The flat-nullable proof made before ownership still holds after every pass.
    crate::repr::assert_flat_nullable(module);
    stats
}
