//! Runtime-built sealed records (PERFORMANCE.md § Runtime-built records): the ONE place the hidden descriptor arguments of a
//! `lin-runtime` FFI call are decided and appended.
//!
//! A sealed record is a packed struct whose layout only codegen knows (`sealed_field_layout`). For
//! the runtime to hand one back from an `import foreign "lin-runtime"` decl, it needs that layout:
//! the call passes the record's two static descriptors as trailing arguments,
//! `(…declared args, named_desc, heap_desc)`, and the runtime packs its result with
//! `sealed::record_from_fields(fields, named_desc, heap_desc)`.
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
//! | `R \| Null \| Error` | a `TaggedVal*` as for `R \| Error`, or null for `Null`           |
//!
//! Only the reserved `lin-runtime` path qualifies (user FFI keeps its C-type validation), and the
//! decl must be CALLED directly with all its arguments: a value reference, a combinator callback or
//! a partial application would drop the hidden args, so those are lowering errors
//! (`reject_indirect_use`).

use lin_check::types::Type;

use super::FuncBuilder;
use crate::ir::{Instruction, Intrinsic, Temp};

/// The sealed record whose descriptors a `lin-runtime` FFI decl returning `ret` receives, or `None`
/// when it takes no hidden arguments. Exactly the shapes in the table above qualify: `R`, `R[]`,
/// and `R` in a union with `Null` and/or `Error` (`R | Null`, `R | Error`, `R | Null | Error`),
/// where `R` is a sealed record. Any other shape (`R[] | Error`, two records, a record next to a
/// scalar, ...) takes no hidden args, so its runtime side must not expect any.
pub(crate) fn record_return_target(ret: &Type) -> Option<Type> {
    let sealed = |t: &Type| Type::sealed_fields(t).is_some();
    match ret {
        Type::Array(elem) if sealed(elem) => Some((**elem).clone()),
        Type::Union(vs) => {
            let is_error = |t: &Type| matches!(t, Type::Named(n) if n == "Error") || *t == lin_check::resolve::error_type();
            let mut rec: Option<&Type> = None;
            let (mut null, mut err) = (false, false);
            for m in vs {
                if *m == Type::Null && !null {
                    null = true;
                } else if is_error(m) && !err {
                    err = true;
                } else if sealed(m) && rec.is_none() {
                    rec = Some(m);
                } else {
                    return None;
                }
            }
            rec.filter(|_| null || err).cloned()
        }
        t if sealed(t) => Some(t.clone()),
        _ => None,
    }
}

/// Whether the `lin-runtime` decl `name` declared to return `ret` hands back a FLAT scalar array: the
/// symbol is in `lin_common::tags::RUNTIME_FLAT_ARRAY_RETURNS` (audited: the runtime builds it with
/// a flat allocator) and the declared element is an inline scalar.
pub(crate) fn returns_flat_scalar_array(name: &str, ret: &Type) -> bool {
    lin_common::tags::RUNTIME_FLAT_ARRAY_RETURNS.contains(&name)
        && matches!(ret, Type::Array(elem) if super::combinator::is_inline_scalar(elem))
}

/// Check a `lin-runtime` decl against `lin_common::tags::RUNTIME_RECORD_FFI`, the list whose Rust
/// signatures lin-runtime asserts at compile time: a decl that gets hidden args must be listed with
/// its declared arity, and a listed symbol must still return a record. Otherwise the call and the
/// Rust function would disagree on the argument list (garbage descriptors, or none at all).
pub(crate) fn check_runtime_decl(name: &str, declared_args: usize, takes_descs: bool, span: lin_common::Span) {
    let listed = lin_common::tags::RUNTIME_RECORD_FFI.iter().find(|(n, _)| *n == name);
    let problem = match (takes_descs, listed) {
        (true, None) => Some("returns a runtime-built record but is not in lin_common::tags::RUNTIME_RECORD_FFI".to_string()),
        (true, Some((_, n))) if *n != declared_args => {
            Some(format!("declares {declared_args} argument(s) but RUNTIME_RECORD_FFI lists {n}"))
        }
        (false, Some(_)) => Some(
            "is in RUNTIME_RECORD_FFI but its declared return is not a record shape that gets descriptor arguments"
                .to_string(),
        ),
        _ => None,
    };
    if let Some(p) = problem {
        super::push_lowering_error(lin_common::Diagnostic::error(
            span,
            format!("internal: the lin-runtime declaration `{name}` {p} (PERFORMANCE.md § Runtime-built records)"),
        ));
    }
}

/// The symbol a `lin-runtime` decl links to: one declared with a result that has a register form
/// is defined by the runtime as `lin_pair_*`, returning that form.
pub(crate) fn runtime_symbol(name: &str, ret: &Type) -> String {
    let pair = crate::repr::flat_nullable_scalar(ret).is_some() || crate::flat_box::flat_box_scalar(ret).is_some();
    match name.strip_prefix("lin_") {
        Some(rest) if pair => format!("lin_pair_{rest}"),
        _ => name.to_string(),
    }
}

/// A converted decl (one in `runtime_record_ret_slots`) reached other than by a direct, complete
/// call: its hidden descriptor args would be missing, so the runtime would read garbage. Report it
/// as a lowering error (no stdlib code does this; it guards future wrappers).
pub(crate) fn reject_indirect_use(name: &str, how: &str, span: lin_common::Span) {
    super::push_lowering_error(
        lin_common::Diagnostic::error(
            span,
            format!("internal: the lin-runtime function `{name}` returns a runtime-built record and can only be called directly, not {how}"),
        )
        .with_help("call it with all its arguments, e.g. wrap it in a lambda: `x => f(x)`".to_string()),
    );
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
        assert_eq!(
            record_return_target(&Type::Union(vec![r.clone(), Type::Null, err.clone()])),
            Some(r.clone())
        );
        // Outside the ADR shapes: no hidden args.
        let r2 = rec(&[("b", Type::Bool)]);
        assert_eq!(record_return_target(&Type::Union(vec![r.clone(), r2])), None);
        assert_eq!(record_return_target(&Type::Union(vec![r.clone(), Type::Int64])), None);
        assert_eq!(
            record_return_target(&Type::Union(vec![Type::Array(Box::new(r.clone())), err.clone()])),
            None
        );
        assert_eq!(record_return_target(&Type::Array(Box::new(Type::Union(vec![r, Type::Null])))), None);
    }
}
