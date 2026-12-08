//! Runtime-built sealed records (ADR-139): the ONE place the hidden descriptor arguments of a
//! `lin-runtime` FFI call are decided and appended.
//!
//! A sealed record is a packed struct whose layout only codegen knows (`sealed_field_layout`). For
//! the runtime to hand one back from an `import foreign "lin-runtime"` decl, it needs that layout:
//! the call passes the record's two static descriptors as trailing arguments,
//! `(…declared args, named_desc, heap_desc)`, and the runtime packs its result with
//! `alloc_sealed_struct_from_map(map, named_desc, heap_desc)`.
//!
//! Which decls get them is decided by the DECLARED RETURN TYPE ALONE (`record_return_target`), so
//! the Rust signature and the Lin decl are kept in step by reading the decl. The result then comes
//! back in the representation codegen already uses for that type (the repr pass seeds a call's dst
//! from its return type):
//!
//! | declared return | runtime returns                                                   |
//! |-----------------|-------------------------------------------------------------------|
//! | `R`             | the raw `*sealed` struct                                          |
//! | `R \| Null`     | the raw `*sealed` struct, or null                                 |
//! | `R[]`           | a raw 0xFD pointer-backed sealed array (`lin_sealed_ptr_array_alloc`) |
//! | `R \| Error`    | a `TaggedVal*`: `TAG_RECORD` (`lin_box_record`) or the error map   |
//!
//! Only the reserved `lin-runtime` path qualifies (user FFI keeps its C-type validation), and the
//! decl must be CALLED: referencing one as a value would drop the hidden args, which nothing in the
//! stdlib does.

use lin_check::types::Type;

use super::FuncBuilder;
use crate::ir::{Instruction, Intrinsic, Temp};

/// The sealed record whose descriptors a `lin-runtime` FFI decl returning `ret` receives, or `None`
/// when it takes no hidden arguments. `ret` (or exactly one member of it, when it is a union) must
/// be a sealed record `R` or an array `R[]` of one; `Null` and unsealed members such as `Error`
/// are ignored. Two different records → `None` (the runtime could not tell which layout to use).
pub(crate) fn record_return_target(ret: &Type) -> Option<Type> {
    let members: &[Type] = match ret {
        Type::Union(vs) => vs,
        other => std::slice::from_ref(other),
    };
    let mut found: Option<&Type> = None;
    for m in members {
        let rec = if Type::sealed_fields(m).is_some() {
            m
        } else if let Type::Array(elem) = m {
            if Type::sealed_fields(elem).is_none() {
                continue;
            }
            elem
        } else {
            continue;
        };
        match found {
            Some(prev) if prev != rec => return None,
            _ => found = Some(rec),
        }
    }
    found.cloned()
}

/// Append the hidden `(named_desc, heap_desc)` arguments for `record` to a call's lowered args.
pub(crate) fn push_desc_args(record: &Type, args: &mut Vec<Temp>, builder: &mut FuncBuilder) {
    for heap in [false, true] {
        let dst = builder.alloc_temp(Type::Int64);
        builder.emit(Instruction::CallIntrinsic {
            dst,
            intrinsic: Intrinsic::SealedDesc { record: Box::new(record.clone()), heap },
            args: vec![],
            ret_ty: Type::Int64,
        });
        args.push(dst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;

    fn rec(fields: &[(&str, Type)]) -> Type {
        let mut m = IndexMap::new();
        for (k, t) in fields {
            m.insert(k.to_string(), t.clone());
        }
        Type::sealed_object(m)
    }

    #[test]
    fn target_is_the_one_sealed_record_in_the_return_type() {
        let r = rec(&[("a", Type::Int32), ("s", Type::Str)]);
        let err = lin_check::resolve::error_type();
        assert_eq!(record_return_target(&r), Some(r.clone()));
        assert_eq!(record_return_target(&Type::Union(vec![r.clone(), Type::Null])), Some(r.clone()));
        assert_eq!(record_return_target(&Type::Array(Box::new(r.clone()))), Some(r.clone()));
        assert_eq!(record_return_target(&Type::Union(vec![r.clone(), err.clone()])), Some(r.clone()));
        // No sealed record, or an unsealed object (Error) only: no hidden args.
        assert_eq!(record_return_target(&Type::Union(vec![Type::Int64, err.clone()])), None);
        assert_eq!(record_return_target(&err), None);
        assert_eq!(record_return_target(&Type::Str), None);
        // Two different records: ambiguous, so none.
        let r2 = rec(&[("b", Type::Bool)]);
        assert_eq!(record_return_target(&Type::Union(vec![r, r2])), None);
    }
}
