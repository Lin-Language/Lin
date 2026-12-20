//! The classification of library functions lives in `lin_common::stdlib_effects`, shared with the checker.

use crate::anon_safety::Callee;
pub use lin_common::stdlib_effects::lookup;

/// Classify a call to the library function `name` of module `path`. A function that is not listed may
/// write, which is the safe reading for a looser view of an array or map.
pub fn callee(path: &str, name: &str) -> Callee {
    match lookup(path, name) {
        Some((w, k)) if w.is_empty() && k.is_empty() => Callee::ReadOnly,
        Some((writes, keeps)) => Callee::Library { name: name.to_string(), writes, keeps },
        None => Callee::Unknown,
    }
}

