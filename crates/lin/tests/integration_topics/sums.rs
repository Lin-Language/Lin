//! Sum types, tagged unions, and union narrowing.

#[allow(unused_imports)]
use super::*;

/// True when `ir` allocates a sum node: the raw `lin_obj_alloc` call whose
/// result is named `%sumnode*` (sealed records share the allocator but name theirs `%sealed_obj*`).
pub(crate) fn has_sumnode_alloc(ir: &str) -> bool {
    ir.lines().any(|l| l.trim_start().starts_with("%sumnode") && l.contains("ptr @lin_obj_alloc("))
}
