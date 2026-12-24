//! One representation classification of a static [`Type`] (simplification programme, stage 1).
//!
//! `classify(ty)` answers "what kind of runtime value is this?" exactly once, from the existing
//! gates in `types.rs` (`sealed_fields`, `sum_type_eligible`, `nullable_sealed_record`,
//! `nullable_sum`, `is_named_nullable_union`). Every composite question the lowerer, the ownership
//! passes and codegen used to answer with its own hand-written `matches!` (is this a boxed
//! `TaggedVal*`? a concrete refcounted pointer? does it need owning?) is now a one-line query on the
//! resulting [`TypeClass`], so the answers cannot drift apart.
//!
//! This is a *classification*, not yet a physical-representation decision: the physical form of a
//! temp can still differ from what its static type says (a packed struct whose static type was
//! widened to `T | Null`, a `Scalar | Null` that the flat-nullable analysis keeps unboxed, ...).
//! Stages 4 and 5 of `docs/design/SIMPLIFICATION.md` store a declared repr per temp and replace those
//! cases with explicit conversions. Until then the queries below reproduce, bit for bit, the answers
//! of the predicates they replaced, including their historical differences, which are now visible as
//! explicitly named query variants instead of silently diverging copies.
//!
//! # Classes
//!
//! | Class | Types | Physical form today |
//! |---|---|---|
//! | `Scalar` | numerics, `Bool`, `IntLit`, `Null`, `Never` | register value |
//! | `Heap(kind)` | `Str`/`StrLit`, arrays, objects, maps, iterators, functions | raw refcounted pointer |
//! | `NullableRecord` | `T \| Null`, `T` a sealed record | raw nullable `*sealed_T` |
//! | `NullableSum` | `S \| Null`, `S` an eligible sum (PERFORMANCE.md § Nullable sums) | raw nullable `*SumNode` |
//! | `Sum` | an eligible sum union | `*SumNode` (but treated as a union by the legacy predicates) |
//! | `NamedNullable` | `Named(n) \| Null`, `n` not a sum alias | raw `*sealed` if `n` is a sealable record, else boxed |
//! | `Boxed(kind)` | every other union, `TypeVar`, `Named`, `Shared`, `Stream`, `Promise`, `Opaque` | `TaggedVal*` |
//!
//! Note `Scalar | Null` (and a pure `IntLit` union) classify as `Boxed(Union)`: that is what the
//! type determines today; the flat `{i1, i64}` form is chosen by a flow analysis (`repr.rs`) and
//! becomes type-determined in stage 7 (D5).

use crate::types::Type;

/// What a `Heap` value points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeapKind {
    Str,
    Array,
    FixedArray,
    /// A sealed record that `Type::sealed_fields` accepts: a packed `lin_sealed_*` struct.
    Record,
    /// Any other object type (open / unsealed / not packable).
    Object,
    Map,
    Iterator,
    Function,
}

/// Which `TaggedVal*`-carrying type this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxedKind {
    Union,
    TypeVar,
    Named,
    Shared,
    Stream,
    Promise,
    Opaque,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeClass {
    Scalar,
    Heap(HeapKind),
    NullableRecord,
    NullableSum,
    Sum,
    NamedNullable,
    Boxed(BoxedKind),
}

/// Classify `ty`. Total: every `Type` has exactly one class.
pub fn classify(ty: &Type) -> TypeClass {
    match ty {
        Type::Union(_) => {
            // Order matters only for documentation: the three special forms are mutually
            // exclusive (a nullable record has one non-null member, a nullable sum two or more,
            // and `Sum` has no `Null` member).
            if Type::nullable_sealed_record(ty).is_some() {
                TypeClass::NullableRecord
            } else if Type::nullable_sum(ty).is_some() {
                TypeClass::NullableSum
            } else if Type::sum_type_eligible(ty) {
                TypeClass::Sum
            } else if is_named_nullable_union(ty) {
                TypeClass::NamedNullable
            } else {
                TypeClass::Boxed(BoxedKind::Union)
            }
        }
        Type::TypeVar(_) => TypeClass::Boxed(BoxedKind::TypeVar),
        Type::Named(_) => TypeClass::Boxed(BoxedKind::Named),
        Type::Shared(_) => TypeClass::Boxed(BoxedKind::Shared),
        Type::Stream(_) => TypeClass::Boxed(BoxedKind::Stream),
        Type::Promise(_) => TypeClass::Boxed(BoxedKind::Promise),
        Type::Opaque(..) => TypeClass::Boxed(BoxedKind::Opaque),
        Type::Str | Type::StrLit(_) => TypeClass::Heap(HeapKind::Str),
        Type::Array(_) => TypeClass::Heap(HeapKind::Array),
        Type::FixedArray(_) => TypeClass::Heap(HeapKind::FixedArray),
        Type::Object { .. } => {
            if Type::sealed_fields(ty).is_some() {
                TypeClass::Heap(HeapKind::Record)
            } else {
                TypeClass::Heap(HeapKind::Object)
            }
        }
        Type::Map { .. } => TypeClass::Heap(HeapKind::Map),
        Type::Iterator(_) => TypeClass::Heap(HeapKind::Iterator),
        Type::Function { .. } => TypeClass::Heap(HeapKind::Function),
        Type::Null
        | Type::Bool
        | Type::Int8
        | Type::Int16
        | Type::Int32
        | Type::Int64
        | Type::UInt8
        | Type::UInt16
        | Type::UInt32
        | Type::UInt64
        | Type::Float32
        | Type::Float64
        | Type::IntLit(_)
        | Type::Never => TypeClass::Scalar,
    }
}

/// `Named(n) | Null` where `n` is not a registered sum alias (#224): a raw `*sealed` if `n` names a
/// sealable record, a boxed union otherwise (the physical form is decided from the *resolved* record,
/// which the cycle-breaking `Named` hides, so the class is just "named-nullable").
pub fn is_named_nullable_union(ty: &Type) -> bool {
    let Type::Union(members) = ty else { return false };
    if Type::sum_type_eligible(ty) {
        return false;
    }
    let mut has_named = false;
    for m in members {
        match m {
            Type::Null => {}
            Type::Named(n) => {
                if Type::is_boxed_alias_name(n) {
                    return false;
                }
                has_named = true;
            }
            _ => return false,
        }
    }
    has_named
}

/// The raw half of [`TypeClass::NamedNullable`]: a `Named(n) | Null` whose `n` resolves to a sealed record through the
/// record-alias registry (`Type::nullable_record_fields`, which `repr` and codegen read) is a raw nullable `*n`, counted
/// like an inline nullable record. The ownership passes (`rc_insert`, `rc_exact`) share this one predicate; an alias that
/// does not resolve (a record that is not sealable, #181) stays a boxed union.
pub fn named_nullable_is_raw(ty: &Type) -> bool {
    is_named_nullable_union(ty) && Type::nullable_record_fields(ty).is_some()
}

impl TypeClass {
    /// The lowerer's / ownership verifier's "is a `TaggedVal*` box" (`lower::is_union_ty`,
    /// `ownership_verify::is_union_owning_ty`). Excludes the two raw nullable-pointer forms. Counts
    /// an eligible `Sum` and `NamedNullable` as unions (historical: their sealed/SumNode handling is
    /// layered on top by separate guards).
    pub fn is_boxed_union(self) -> bool {
        matches!(self, TypeClass::Sum | TypeClass::NamedNullable | TypeClass::Boxed(_))
    }

    /// Codegen's `is_union_type`: like [`is_boxed_union`] but a nullable RECORD still counts as a
    /// union (codegen dispatches the raw-pointer form off the temp's repr, not off the type); only a
    /// nullable SUM is excluded (PERFORMANCE.md § Nullable sums).
    pub fn is_boxed_union_codegen(self) -> bool {
        matches!(self, TypeClass::NullableRecord) || self.is_boxed_union()
    }

    /// `rc_elide`'s "a CloneBox of this type allocates a fresh box": every union-shaped type with no
    /// exclusions (a CloneBox of a nullable record/sum degrades to a plain Retain elsewhere).
    pub fn is_union_shaped(self) -> bool {
        matches!(self, TypeClass::NullableRecord | TypeClass::NullableSum) || self.is_boxed_union()
    }

    /// `ir::is_concrete_rc_ty` (the authority shared by `lower`, `rc_elide`, `ownership_verify`):
    /// refcounted pointers managed by `lin_rc_retain`/typed release, including the raw nullable
    /// forms. Sums and named-nullables are deliberately NOT here (separate ownership tracking).
    pub fn is_concrete_rc(self) -> bool {
        matches!(self, TypeClass::Heap(_) | TypeClass::NullableRecord | TypeClass::NullableSum)
    }

    /// `lower::rc::is_rc_type`: plain heap pointers only. DIVERGES from [`is_concrete_rc`] on
    /// purpose: the lowerer handles nullable-record ownership through `needs_owning` guards that fire
    /// before any `is_rc_type` site (adding it here double-retains nullable-record reads).
    pub fn is_plain_rc(self) -> bool {
        matches!(self, TypeClass::Heap(_))
    }

    /// `Codegen::ty_is_concrete_rc`: plain heap pointers plus a nullable sum, but NOT a nullable
    /// record (codegen releases those through the packed-repr dispatch).
    pub fn is_concrete_rc_codegen(self) -> bool {
        matches!(self, TypeClass::Heap(_) | TypeClass::NullableSum)
    }

    /// `lower::rc::needs_owning`: anything a cell/global must hold an independent reference to.
    pub fn needs_owning(self) -> bool {
        self.is_plain_rc()
            || self.is_boxed_union()
            || matches!(self, TypeClass::NullableRecord | TypeClass::NullableSum)
    }

    /// `lower::rc::is_packed_child_ty`: a raw packed pointer a field read hands out BORROWED from
    /// its parent (a sum node, either nullable form, a named-nullable, a packed record).
    pub fn is_packed_child(self) -> bool {
        matches!(
            self,
            TypeClass::Sum
                | TypeClass::NullableSum
                | TypeClass::NullableRecord
                | TypeClass::NamedNullable
                | TypeClass::Heap(HeapKind::Record)
        )
    }

    /// `ownership_verify::needs_owning_conv`: a type with a meaningful borrow/own distinction for
    /// the parameter-convention inference: heap pointers and `Union`-shaped types and `TypeVar`
    /// (which includes `AnyVal`). NOT `Named`/`Shared`/`Stream`/`Promise`/`Opaque`, which the
    /// inference conservatively leaves `Own` (a historical omission, kept visible as its own query).
    pub fn needs_owning_conv(self) -> bool {
        matches!(
            self,
            TypeClass::Heap(_)
                | TypeClass::NullableRecord
                | TypeClass::NullableSum
                | TypeClass::Sum
                | TypeClass::NamedNullable
                | TypeClass::Boxed(BoxedKind::Union | BoxedKind::TypeVar)
        )
    }

    /// `lower::coerce::is_heap_ty`: heap values whose box is a FRESH 16-byte shell around a
    /// separately owned pointer (excludes maps and functions, which box differently).
    pub fn is_shell_boxed_heap(self) -> bool {
        matches!(
            self,
            TypeClass::Heap(
                HeapKind::Str
                    | HeapKind::Array
                    | HeapKind::FixedArray
                    | HeapKind::Record
                    | HeapKind::Object
                    | HeapKind::Iterator
            )
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;

    fn rec(fields: &[(&str, Type)]) -> Type {
        let m: IndexMap<String, Type> = fields.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        Type::sealed_object(m)
    }

    #[test]
    fn scalars_and_heap() {
        assert_eq!(classify(&Type::Int32), TypeClass::Scalar);
        assert_eq!(classify(&Type::Null), TypeClass::Scalar);
        assert_eq!(classify(&Type::Str), TypeClass::Heap(HeapKind::Str));
        assert_eq!(classify(&Type::StrLit("a".into())), TypeClass::Heap(HeapKind::Str));
        assert_eq!(classify(&Type::Array(Box::new(Type::Int32))), TypeClass::Heap(HeapKind::Array));
    }

    #[test]
    fn records_and_nullable_records() {
        let p = rec(&[("x", Type::Int32), ("name", Type::Str)]);
        assert_eq!(classify(&p), TypeClass::Heap(HeapKind::Record));
        let open = Type::object(IndexMap::new());
        assert_eq!(classify(&open), TypeClass::Heap(HeapKind::Object));
        assert_eq!(classify(&Type::Union(vec![p, Type::Null])), TypeClass::NullableRecord);
    }

    #[test]
    fn unions_and_boxed() {
        assert_eq!(classify(&Type::Union(vec![Type::Int32, Type::Null])), TypeClass::Boxed(BoxedKind::Union));
        assert_eq!(classify(&Type::TypeVar(u32::MAX)), TypeClass::Boxed(BoxedKind::TypeVar));
        assert_eq!(classify(&Type::Shared(Box::new(Type::Int32))), TypeClass::Boxed(BoxedKind::Shared));
    }

    #[test]
    fn queries_keep_the_historical_differences() {
        let p = rec(&[("x", Type::Int32), ("name", Type::Str)]);
        let np = classify(&Type::Union(vec![p, Type::Null]));
        // lowerer: not a TaggedVal; codegen: still "union-typed"; the concrete-rc flavours differ.
        assert!(!np.is_boxed_union());
        assert!(np.is_boxed_union_codegen());
        assert!(np.is_concrete_rc());
        assert!(!np.is_plain_rc());
        assert!(!np.is_concrete_rc_codegen());
        assert!(np.needs_owning());
    }
}
